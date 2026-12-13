//! 백그라운드 디코딩과 메모리 관리.
//!
//! 현재·이전·다음 사진을 **화면 크기 미리보기**로만 들고 있고, 미리보기가 늘어나 보일 만큼 확대했을 때만
//! 현재 사진 한 장의 원본 해상도를 올린다. 2,400만 화소 사진은 원본 한 장이 96MB(RGBA)라서
//! 세 장을 원본으로 들고 있으면 300MB 가까이 되지만, 미리보기(1920 기준)는 장당 10MB 안팎이다.
//! 미리보기는 Lanczos3로 줄이므로, 큰 사진을 GPU가 한 번에 줄일 때 생기는 계단·물결 무늬도 없다.
//!
//! 그림은 파일일 수도, 압축 파일 속 항목일 수도 있다([`Src`]). 압축 속 그림은 그 항목만 메모리로 꺼내 푼다.
//!
//! 보통 그림 말고도 카메라 RAW(카메라 미리보기 → 필요하면 현상), PSD·PSB(합친 그림), AI(PDFium으로 그리기)를
//! 같은 틀로 다룬다: 먼저 화면 크기 그림을 만들고, 확대하면 그 종류의 "원본 크기"를 만든다.

use crate::source::{Kind, Src};
use crate::{ai, raw};
use anyhow::{Context, Result};
use image::DynamicImage;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use suite_ui::egui;

pub struct Decoded {
    /// 화면 표시용. 큰 사진은 화면 크기로 줄인 미리보기다.
    pub image: Arc<egui::ColorImage>,
    pub orig_w: u32,
    pub orig_h: u32,
    pub exif: Vec<(String, String)>,
    pub file_size: u64,
    pub format: String,
    /// 사용자에게 알릴 말(카메라 미리보기만 보임, 대지가 여럿 등)
    pub note: Option<String>,
}

impl Decoded {
    /// 표시용 이미지가 원본의 몇 배 크기인지(1.0이면 원본 그대로).
    pub fn ratio(&self) -> f32 {
        self.image.width() as f32 / self.orig_w.max(1) as f32
    }

    pub fn is_full(&self) -> bool {
        self.image.width() as u32 >= self.orig_w && self.image.height() as u32 >= self.orig_h
    }
}

enum Slot {
    /// 푸는 중(작업 번호). 결과는 이 번호를 가진 작업만 써넣는다
    Loading(u64),
    Ready(Arc<Decoded>),
    Failed(String),
    /// 압축 파일의 암호가 없거나(false) 틀렸다(true)
    NeedPassword(bool),
}

pub enum State {
    None,
    Loading,
    Ready(Arc<Decoded>),
    Failed(String),
    NeedPassword { wrong: bool },
}

/// 현재 사진의 원본 해상도 상태.
enum Full {
    Wanted,
    /// 푸는 중(작업 번호)
    Loading(u64),
    /// 다 풀린 원본과, 원본 대신 다른 것을 준 경우 그 까닭
    Ready(Arc<egui::ColorImage>, Option<String>),
    /// 화면(GPU)으로 넘겼다. 메모리 쪽 사본은 더 들고 있지 않는다.
    Taken,
    Failed,
}

enum Job {
    Preview(Src, u32, u64, Options),
    Full(Src, u32, u64, Options),
}

/// 그림을 푸는 방법에 영향을 주는 설정.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// 카메라 미리보기가 원본보다 작은 RAW는 확대할 때 센서 자료를 현상한다
    pub raw_develop: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { raw_develop: true }
    }
}

struct Inner {
    /// 필요한 사진(우선순위 순: 현재, 다음, 이전). 여기 없는 것은 메모리에서 뺀다.
    wanted: Vec<Src>,
    slots: HashMap<Src, Slot>,
    full: Option<(Src, Full)>,
    preview_side: u32,
    max_side: u32,
    next_job_id: u64,
    ctx: Option<egui::Context>,
    options: Options,
    quit: bool,
}

impl Inner {
    fn next_job(&mut self) -> Option<Job> {
        // 1순위: 지금 보는 사진, 2순위: 확대해 놓고 기다리는 원본, 3순위: 이웃 사진 미리 읽기
        let first_missing = self.wanted.first().filter(|cur| !self.slots.contains_key(*cur)).cloned();
        let next = match first_missing {
            Some(cur) => cur,
            None => {
                if let Some((p, f @ Full::Wanted)) = &mut self.full {
                    self.next_job_id += 1;
                    *f = Full::Loading(self.next_job_id);
                    return Some(Job::Full(p.clone(), self.max_side, self.next_job_id, self.options));
                }
                self.wanted.iter().skip(1).find(|p| !self.slots.contains_key(*p))?.clone()
            }
        };
        self.next_job_id += 1;
        self.slots.insert(next.clone(), Slot::Loading(self.next_job_id));
        Some(Job::Preview(next, self.preview_side, self.next_job_id, self.options))
    }
}

struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
}

pub struct Loader {
    shared: Arc<Shared>,
}

impl Loader {
    pub fn new() -> Loader {
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner { wanted: vec![], slots: HashMap::new(), full: None, preview_side: 1920, max_side: 8192, next_job_id: 0, ctx: None, options: Options::default(), quit: false }),
            wake: Condvar::new(),
        });
        // 두 장까지만 동시에 푼다: 현재 사진이 먼저 뜨고, 푸는 동안의 순간 메모리도 원본 두 장으로 묶인다
        for _ in 0..suite_core::sys::cpu_count().clamp(1, 2) {
            let shared = shared.clone();
            std::thread::spawn(move || worker(&shared));
        }
        Loader { shared }
    }

    /// 지금 필요한 사진 목록(우선순위 순)을 알린다. 목록에서 빠진 사진은 메모리에서 내린다.
    ///
    /// `preview_side`는 미리보기의 긴 변 한계(화면 크기), `max_side`는 GPU 텍스처 한계다.
    pub fn want(&self, paths: &[&Src], ctx: &egui::Context, preview_side: u32, max_side: u32) {
        let mut g = self.shared.inner.lock().unwrap();
        let inner = &mut *g;
        inner.preview_side = preview_side;
        inner.max_side = max_side;
        if inner.ctx.is_none() {
            inner.ctx = Some(ctx.clone());
        }
        // 사진이 한두 장뿐이면 이전·다음이 현재와 같다
        let mut list: Vec<&Src> = Vec::with_capacity(paths.len());
        for p in paths {
            if !list.contains(p) {
                list.push(p);
            }
        }
        if inner.wanted.iter().eq(list.iter().copied()) {
            return; // 대부분의 프레임: 바뀐 것이 없다
        }
        inner.wanted = list.into_iter().cloned().collect();
        inner.slots.retain(|p, _| inner.wanted.contains(p));
        if inner.full.as_ref().is_some_and(|(p, _)| Some(p) != inner.wanted.first()) {
            inner.full = None;
        }
        self.shared.wake.notify_all();
    }

    /// 푸는 방법을 바꾼다. 바뀌었으면 이미 푼 것을 버리고 다시 푼다.
    pub fn set_options(&self, options: Options) {
        let mut g = self.shared.inner.lock().unwrap();
        if g.options != options {
            g.options = options;
            g.slots.clear();
            g.full = None;
            self.shared.wake.notify_all();
        }
    }

    pub fn options(&self) -> Options {
        self.shared.inner.lock().unwrap().options
    }

    pub fn state(&self, path: &Src) -> State {
        match self.shared.inner.lock().unwrap().slots.get(path) {
            None => State::None,
            Some(Slot::Loading(_)) => State::Loading,
            Some(Slot::Ready(d)) => State::Ready(d.clone()),
            Some(Slot::Failed(e)) => State::Failed(e.clone()),
            Some(Slot::NeedPassword(wrong)) => State::NeedPassword { wrong: *wrong },
        }
    }

    pub fn get(&self, path: &Src) -> Option<Arc<Decoded>> {
        match self.state(path) {
            State::Ready(d) => Some(d),
            _ => None,
        }
    }

    /// 파일이 바뀌었으니 다시 읽게 한다.
    pub fn invalidate(&self, path: &Src) {
        let mut g = self.shared.inner.lock().unwrap();
        g.slots.remove(path);
        if g.full.as_ref().is_some_and(|(p, _)| p == path) {
            g.full = None;
        }
        self.shared.wake.notify_all();
    }

    /// 암호를 새로 넣었으니, 그 압축 파일에서 읽지 못한 그림들을 다시 읽게 한다.
    ///
    /// 옛 암호로 읽던 중인 작업도 버린다: 그 결과("암호가 틀립니다")가 뒤늦게 도착해 새 암호를 덮으면 안 된다.
    pub fn retry_pack(&self, pack_id: u64) {
        let mut g = self.shared.inner.lock().unwrap();
        let ours = |src: &Src| src.pack().is_some_and(|p| p.id == pack_id);
        g.slots.retain(|src, slot| !ours(src) || matches!(slot, Slot::Ready(_)));
        if g.full.as_ref().is_some_and(|(p, f)| ours(p) && matches!(f, Full::Failed | Full::Loading(_))) {
            g.full = None;
        }
        self.shared.wake.notify_all();
    }

    /// 현재 사진의 원본 해상도를 요청한다(한 번만 풀고, 실패하면 다시 시도하지 않는다).
    pub fn request_full(&self, path: &Src) {
        let mut g = self.shared.inner.lock().unwrap();
        if g.full.as_ref().is_some_and(|(p, _)| p == path) {
            return;
        }
        g.full = Some((path.clone(), Full::Wanted));
        self.shared.wake.notify_all();
    }

    /// 원본 해상도를 만드는 중인가(RAW 현상은 몇 초 걸리므로 화면에 알린다).
    pub fn full_pending(&self, path: &Src) -> bool {
        matches!(&self.shared.inner.lock().unwrap().full, Some((p, Full::Wanted | Full::Loading(_))) if p == path)
    }

    /// 다 풀린 원본을 꺼낸다. 꺼낸 뒤에는 로더가 사본을 들고 있지 않으므로, 텍스처로 올리고 나면 메모리가 풀린다.
    /// 원본을 만들지 못해 다른 것(RAW의 카메라 미리보기)을 준 경우에는 그 까닭이 함께 온다.
    pub fn take_full(&self, path: &Src) -> Option<(Arc<egui::ColorImage>, Option<String>)> {
        let mut g = self.shared.inner.lock().unwrap();
        match &mut g.full {
            Some((p, f @ Full::Ready(..))) if p == path => match std::mem::replace(f, Full::Taken) {
                Full::Ready(img, why) => Some((img, why)),
                _ => None,
            },
            _ => None,
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.shared.inner.lock().unwrap().quit = true;
        self.shared.wake.notify_all();
    }
}

fn worker(shared: &Shared) {
    loop {
        let (job, ctx) = {
            let mut g = shared.inner.lock().unwrap();
            loop {
                if g.quit {
                    return;
                }
                if let Some(job) = g.next_job() {
                    break (job, g.ctx.clone());
                }
                g = shared.wake.wait(g).unwrap();
            }
        };
        match job {
            Job::Preview(path, side, id, options) => {
                // 다른 그림으로 넘어가 목록에서 빠졌으면(압축에서 꺼내 오길) 더 기다리지 않는다
                let gone = || {
                    let g = shared.inner.lock().unwrap();
                    g.quit || !matches!(g.slots.get(&path), Some(Slot::Loading(cur)) if *cur == id)
                };
                let slot = match decode_preview(&path, side, &gone, options) {
                    Ok(d) => Some(Slot::Ready(Arc::new(d))),
                    Err(e) if suite_archive::is_cancelled(&e) => None,
                    Err(e) => Some(match suite_archive::password_error(&e) {
                        Some(pe) => Slot::NeedPassword(matches!(pe, suite_archive::PasswordError::Wrong)),
                        None => Slot::Failed(format!("{e:#}")),
                    }),
                };
                // 그 사이 목록에서 빠졌거나 새 작업이 맡았으면 버린다(메모리 반환)
                let mut g = shared.inner.lock().unwrap();
                if matches!(g.slots.get(&path), Some(Slot::Loading(cur)) if *cur == id) {
                    match slot {
                        Some(slot) => {
                            g.slots.insert(path, slot);
                        }
                        // 취소됐는데 아직 필요한 그림이면 다시 맡긴다
                        None => {
                            g.slots.remove(&path);
                            shared.wake.notify_all();
                        }
                    }
                }
            }
            Job::Full(path, max_side, id, options) => {
                let mine = |g: &Inner| matches!(&g.full, Some((p, Full::Loading(cur))) if *p == path && *cur == id);
                let gone = || {
                    let g = shared.inner.lock().unwrap();
                    g.quit || !mine(&g)
                };
                let done = match decode_full(&path, max_side, &gone, options) {
                    Ok((img, why)) => Full::Ready(Arc::new(img), why),
                    Err(_) => Full::Failed,
                };
                // 그 사이 다른 그림으로 넘어갔거나 다시 요청됐으면 버린다
                let mut g = shared.inner.lock().unwrap();
                if mine(&g) {
                    g.full = Some((path, done));
                }
            }
        }
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

/// 압축 속 그림의 파일 내용을 꺼낸다. `gone`이 true가 되면 기다리기를 그만둔다.
fn entry_bytes(src: &Src, gone: &dyn Fn() -> bool) -> Result<Arc<Vec<u8>>> {
    match src {
        Src::Entry { pack, index } => pack.reader.read(*index, gone),
        Src::File(_) => anyhow::bail!("압축 속 항목이 아닙니다"),
    }
}

/// 그림 파일의 내용 전체. 큰 파일은 메모리에 올리지 않고 비춰 본다.
enum Bytes {
    Owned(Vec<u8>),
    Shared(Arc<Vec<u8>>),
    Mapped(memmap2::Mmap),
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Bytes::Owned(v) => v,
            Bytes::Shared(v) => v,
            Bytes::Mapped(m) => m,
        }
    }
}

/// 이보다 큰 파일은 통째로 읽지 않는다(레이어가 많은 PSD는 수 GB가 되기도 한다).
const MAP_ABOVE: u64 = 64 << 20;

fn bytes_of(src: &Src, gone: &dyn Fn() -> bool) -> Result<Bytes> {
    match src {
        Src::Entry { .. } => Ok(Bytes::Shared(entry_bytes(src, gone)?)),
        Src::File(path) => {
            let file = std::fs::File::open(path).with_context(|| format!("읽기 실패: {}", path.display()))?;
            if file.metadata().map(|m| m.len()).unwrap_or(0) > MAP_ABOVE {
                // 읽는 동안 다른 프로그램이 파일을 줄이지 않는다고 본다(뷰어는 읽기만 한다)
                if let Ok(map) = unsafe { memmap2::Mmap::map(&file) } {
                    return Ok(Bytes::Mapped(map));
                }
            }
            Ok(Bytes::Owned(std::fs::read(path).with_context(|| format!("읽기 실패: {}", path.display()))?))
        }
    }
}

/// RAW 현상 프로세스에 넘길 파일. 압축 속 RAW는 임시 파일로 꺼내 주고, 다 쓰면 지운다.
struct OnDisk {
    path: PathBuf,
    temp: bool,
}

impl OnDisk {
    fn of(src: &Src, data: &[u8]) -> Result<OnDisk> {
        match src {
            Src::File(path) => Ok(OnDisk { path: path.clone(), temp: false }),
            Src::Entry { .. } => {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!("litesuite-view-{}-{n}.{}", std::process::id(), src.ext()));
                std::fs::write(&path, data).context("임시 파일을 만들지 못했습니다")?;
                Ok(OnDisk { path, temp: true })
            }
        }
    }
}

impl Drop for OnDisk {
    fn drop(&mut self) {
        if self.temp {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 푼 그림 한 장과 딸린 정보(크기를 줄이거나 색을 바꾸기 전).
struct Picture {
    img: DynamicImage,
    icc: Option<Vec<u8>>,
    exif: Vec<(String, String)>,
    format: String,
    note: Option<String>,
    /// 이 그림의 "원본 크기". `img`가 미리보기면 그보다 크다
    full: (u32, u32),
}

/// 방향을 바로잡고 색을 sRGB로 맞춘 원본 크기 이미지(저장·확대용).
pub fn load_oriented(src: &Src, gone: &dyn Fn() -> bool, options: Options) -> Result<DynamicImage> {
    match src.kind() {
        Kind::Image => match src {
            Src::File(path) => Ok(suite_image::load(path)?.0),
            Src::Entry { .. } => Ok(suite_image::load_bytes(&entry_bytes(src, gone)?)?.0),
        },
        Kind::Psd => {
            let psd = suite_image::psd::decode(&bytes_of(src, gone)?)?;
            let mut img = psd.image;
            if let Some(icc) = psd.icc {
                suite_image::convert_to_srgb(&mut img, &icc);
            }
            Ok(img)
        }
        Kind::Ai => Ok(ai::render(&bytes_of(src, gone)?, u32::MAX)?.image),
        Kind::Raw => Ok(raw_full(src, gone, options, u32::MAX)?.0),
    }
}

fn decode_preview(src: &Src, side: u32, gone: &dyn Fn() -> bool, options: Options) -> Result<Decoded> {
    let (picture, file_size) = match src.kind() {
        Kind::Image => plain_picture(src, gone)?,
        kind => {
            let data = bytes_of(src, gone)?;
            let size = data.len() as u64;
            let picture = match kind {
                Kind::Psd => psd_picture(&data, &src.ext())?,
                Kind::Ai => ai_picture(&data, side)?,
                _ => raw_picture(src, &data, side, gone, options)?,
            };
            (picture, size)
        }
    };
    let Picture { mut img, icc, exif, format, note, full } = picture;
    // 조금 큰 정도면 그대로 쓴다: 확대할 때 다시 풀 필요가 없고, 1.5배 이내 축소는 GPU로도 깨끗하다
    if img.width().max(img.height()) > side + side / 2 {
        let (w, h) = suite_image::fit_within(img.width(), img.height(), side, side);
        img = suite_image::resize(img, w, h)?;
    }
    // 색 변환은 줄인 다음에 한다(픽셀 수만큼 빨라진다)
    if let Some(icc) = icc {
        suite_image::convert_to_srgb(&mut img, &icc);
    }
    Ok(Decoded { image: Arc::new(to_color_image(img)), orig_w: full.0, orig_h: full.1, exif, file_size, format, note })
}

/// JPG·PNG 등 보통 그림.
fn plain_picture(src: &Src, gone: &dyn Fn() -> bool) -> Result<(Picture, u64)> {
    // 압축 속 그림은 그 항목의 내용만 메모리로 꺼내 온다(그림 한 장 크기)
    let bytes = match src {
        Src::File(_) => None,
        Src::Entry { .. } => Some(entry_bytes(src, gone)?),
    };
    let (decoded, fmt, exif, file_size) = match (src, &bytes) {
        (Src::File(path), _) => {
            let (reader, fmt) = suite_image::open(path)?;
            let exif = std::fs::File::open(path).map(|f| read_exif(&mut std::io::BufReader::new(f))).unwrap_or_default();
            (suite_image::decode_with_profile(reader)?, fmt, exif, std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
        }
        (_, Some(bytes)) => {
            let (reader, fmt) = suite_image::open_bytes(bytes)?;
            (suite_image::decode_with_profile(reader)?, fmt, read_exif(&mut std::io::Cursor::new(&bytes[..])), bytes.len() as u64)
        }
        (_, None) => unreachable!(),
    };
    let (img, icc) = decoded;
    let full = (img.width(), img.height());
    Ok((Picture { img, icc, exif, format: format!("{fmt:?}").to_uppercase(), note: None, full }, file_size))
}

fn psd_picture(data: &[u8], ext: &str) -> Result<Picture> {
    let psd = suite_image::psd::decode(data)?;
    let exif = psd.exif.and_then(|raw| exif::Reader::new().read_raw(raw).ok()).map(|ex| exif_rows(&ex)).unwrap_or_default();
    let (full, note) = if psd.thumbnail_only {
        let note = format!("합친 그림 없이 저장된 파일이라 작은 미리보기만 보입니다(문서 크기 {} × {}). 포토샵에서 [호환성 최대화]를 켜고 저장하면 전체가 보입니다", psd.width, psd.height);
        ((psd.image.width(), psd.image.height()), Some(note))
    } else {
        ((psd.width, psd.height), None)
    };
    Ok(Picture { img: psd.image, icc: psd.icc, exif, format: ext.to_uppercase(), note, full })
}

fn ai_picture(data: &[u8], side: u32) -> Result<Picture> {
    let drawn = ai::render(data, side)?;
    Ok(Picture { img: drawn.image, icc: None, exif: vec![], format: "AI (벡터)".to_string(), note: drawn.note, full: (drawn.width, drawn.height) })
}

/// 현상 프로세스의 답을 기다린다. 다른 그림으로 넘어가 그만둔 것은 오류로 올리고, 그 밖의 실패는 None.
fn raw_answer(pending: Result<raw::Pending>, gone: &dyn Fn() -> bool) -> Result<Option<raw::Answer>> {
    match pending.and_then(|p| p.wait(gone)) {
        Ok(a) => Ok(Some(a)),
        Err(e) if suite_archive::is_cancelled(&e) => Err(e),
        Err(_) => Ok(None),
    }
}

/// 카메라 RAW: 카메라 미리보기를 먼저 쓰고, 없으면 현상한다.
fn raw_picture(src: &Src, data: &[u8], side: u32, gone: &dyn Fn() -> bool, options: Options) -> Result<Picture> {
    let ext = src.ext().to_uppercase();
    let disk = OnDisk::of(src, data)?;
    // 크기·방향·촬영 정보는 현상 프로세스에 묻는다. 그동안 여기서는 미리보기를 푼다
    let asked = raw::ask(&disk.path, None);
    let preview = raw::decode_preview(data, Some(side));
    let info = raw_answer(asked, gone)?.map(|a| a.info);
    let Some(pv) = preview else {
        // 미리보기가 없는 RAW: 화면 크기로 현상한다
        let answer = raw::ask(&disk.path, Some(side)).and_then(|p| p.wait(gone))?;
        let img = answer.image.context("RAW를 현상하지 못했습니다")?;
        return Ok(Picture { img: DynamicImage::ImageRgb8(img), icc: None, exif: answer.info.rows.clone(), format: format!("{ext} (RAW 현상)"), note: None, full: answer.info.upright() });
    };
    let mut img = pv.image;
    let turn = raw::preview_orientation(pv.orientation, (img.width(), img.height()), info.as_ref());
    raw::apply_orientation(&mut img, turn);
    // 파일 속 가장 큰 미리보기의 크기. 지금 푼 것은 화면에 맞춘 더 작은 것일 수 있고, 확대하면 큰 것을 푼다
    let size = pv.largest;
    let upright = if turn >= 5 { (size.1, size.0) } else { size };
    let small = info.as_ref().filter(|i| !raw::is_full_size(size, i));
    let (full, note) = match small {
        Some(i) if options.raw_develop => {
            let (w, h) = i.upright();
            ((w, h), Some(format!("카메라 미리보기({} × {})입니다. 더 크게 확대하면 RAW 원본({w} × {h})을 현상해서 보여 줍니다", size.0, size.1)))
        }
        Some(i) => (upright, Some(format!("카메라 미리보기({} × {})입니다. RAW 원본은 {} × {}", size.0, size.1, i.upright().0, i.upright().1))),
        None if info.is_none() => (upright, Some("이 기종의 센서 자료는 해석하지 못해, 파일에 들어 있는 카메라 미리보기를 보여 줍니다".to_string())),
        None => (upright, None),
    };
    let exif = match info {
        Some(i) if !i.rows.is_empty() => i.rows,
        _ if !pv.exif.is_empty() => pv.exif,
        // TIFF 구조인 RAW(ARW·NEF·CR2·DNG 등)는 파일 머리에서 바로 읽힌다
        _ => read_exif(&mut std::io::Cursor::new(data)),
    };
    Ok(Picture { img, icc: pv.icc, exif, format: format!("{ext} (카메라 미리보기)"), note, full })
}

/// RAW의 원본 크기 그림: 카메라 미리보기가 원본 크기면 그것을, 아니면 현상한 것을 준다.
/// 현상하려다 못 하고 미리보기를 준 경우에는 그 까닭을 함께 돌려준다.
fn raw_full(src: &Src, gone: &dyn Fn() -> bool, options: Options, max_side: u32) -> Result<(DynamicImage, Option<String>)> {
    let data = bytes_of(src, gone)?;
    let disk = OnDisk::of(src, &data)?;
    let best = raw::previews(&data).first().copied();
    let info = raw_answer(raw::ask(&disk.path, None), gone)?.map(|a| a.info);
    let from_preview = |info: Option<&raw::Info>| -> Result<DynamicImage> {
        let pv = raw::decode_preview(&data, None).context("RAW 파일에서 그림을 찾지 못했습니다")?;
        let mut img = pv.image;
        let turn = raw::preview_orientation(pv.orientation, (img.width(), img.height()), info);
        raw::apply_orientation(&mut img, turn);
        if let Some(icc) = pv.icc {
            suite_image::convert_to_srgb(&mut img, &icc);
        }
        Ok(img)
    };
    let develop = match (&best, &info) {
        (Some(b), Some(i)) => options.raw_develop && !raw::is_full_size((b.width, b.height), i),
        (Some(_), None) => false,
        (None, _) => true,
    };
    if !develop {
        return Ok((from_preview(info.as_ref())?, None));
    }
    let failed = match raw::ask(&disk.path, Some(max_side)).and_then(|p| p.wait(gone)) {
        Ok(raw::Answer { image: Some(img), .. }) => return Ok((DynamicImage::ImageRgb8(img), None)),
        Err(e) if suite_archive::is_cancelled(&e) => return Err(e),
        Ok(_) => anyhow::anyhow!("RAW를 현상하지 못했습니다"),
        Err(e) => e,
    };
    // 현상하지 못하는 기종·파일이거나 메모리가 모자라면 미리보기라도 준다
    match from_preview(info.as_ref()) {
        Ok(img) => Ok((img, Some(format!("RAW 원본을 현상하지 못해 카메라 미리보기를 보여 줍니다: {failed:#}")))),
        Err(_) => Err(failed),
    }
}

/// 화면에 올릴 원본 해상도 그림. 원본 대신 다른 것을 준 경우에는 그 까닭이 함께 온다.
fn decode_full(src: &Src, max_side: u32, gone: &dyn Fn() -> bool, options: Options) -> Result<(egui::ColorImage, Option<String>)> {
    let (mut img, why) = match src.kind() {
        // 벡터와 RAW는 처음부터 필요한 크기로 만든다
        Kind::Ai => (ai::render(&bytes_of(src, gone)?, max_side)?.image, None),
        Kind::Raw => raw_full(src, gone, options, max_side)?,
        _ => (load_oriented(src, gone, options)?, None),
    };
    let (w, h) = suite_image::fit_within(img.width(), img.height(), max_side, max_side);
    img = suite_image::resize(img, w, h)?;
    Ok((to_color_image(img), why))
}

/// 중간에 RGBA 사본을 만들지 않고 화면용 픽셀로 바로 바꾼다(사진 대부분인 RGB8·회색).
fn to_color_image(img: DynamicImage) -> egui::ColorImage {
    let size = [img.width() as usize, img.height() as usize];
    match img {
        DynamicImage::ImageRgb8(b) => egui::ColorImage::from_rgb(size, b.as_raw()),
        DynamicImage::ImageLuma8(b) => egui::ColorImage::from_gray(size, b.as_raw()),
        other => egui::ColorImage::from_rgba_unmultiplied(size, other.into_rgba8().as_raw()),
    }
}

fn read_exif<R: std::io::BufRead + std::io::Seek>(reader: &mut R) -> Vec<(String, String)> {
    exif::Reader::new().read_from_container(reader).map(|ex| exif_rows(&ex)).unwrap_or_default()
}

/// 정보 창에 보일 EXIF 줄.
pub fn exif_rows(ex: &exif::Exif) -> Vec<(String, String)> {
    use exif::{In, Tag};
    let wanted = [
        (Tag::Make, "제조사"),
        (Tag::Model, "모델"),
        (Tag::LensModel, "렌즈"),
        (Tag::DateTimeOriginal, "촬영 일시"),
        (Tag::ExposureTime, "노출 시간"),
        (Tag::FNumber, "조리개"),
        (Tag::PhotographicSensitivity, "ISO"),
        (Tag::FocalLength, "초점 거리"),
        (Tag::Flash, "플래시"),
        (Tag::Software, "소프트웨어"),
        (Tag::GPSLatitude, "위도"),
        (Tag::GPSLongitude, "경도"),
    ];
    wanted
        .iter()
        .filter_map(|(tag, label)| {
            ex.get_field(*tag, In::PRIMARY)
                .map(|f| (label.to_string(), f.display_value().with_unit(ex).to_string().trim_matches('"').to_string()))
        })
        .collect()
}

/// 회전(시계 방향 90°×n)과 자르기(회전 후 좌표, 원본 픽셀 [x,y,w,h])를 원본 해상도로 적용해 저장.
///
/// `orig`는 화면에 알려 준 원본 크기(회전 전)다. 실제로 읽힌 그림이 그보다 작으면(RAW를 현상하지 못해
/// 카메라 미리보기로 대신한 경우) 자르기 좌표를 그 비율로 옮긴다.
pub fn save_edited(src: &Src, dst: &Path, quarter_turns: u8, crop: Option<[f32; 4]>, orig: (u32, u32), options: Options) -> Result<()> {
    let mut img = load_oriented(src, &|| false, options)?;
    let shrink = if orig.0 > 0 && img.width() != orig.0 { img.width() as f32 / orig.0 as f32 } else { 1.0 };
    img = match quarter_turns % 4 {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img,
    };
    if let Some([x, y, w, h]) = crop {
        let [x, y, w, h] = [x, y, w, h].map(|v| v * shrink);
        let x = x.max(0.0) as u32;
        let y = y.max(0.0) as u32;
        let w = (w as u32).min(img.width().saturating_sub(x)).max(1);
        let h = (h as u32).min(img.height().saturating_sub(y)).max(1);
        img = img.crop_imm(x, y, w, h);
    }
    let tmp = suite_core::fsutil::tmp_sibling(dst);
    let ext = suite_core::fsutil::ext_lower(dst);
    let format = image::ImageFormat::from_extension(&ext).context("저장할 수 없는 확장자")?;
    {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        if format == image::ImageFormat::Jpeg {
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
            img.to_rgb8().write_with_encoder(enc)?;
        } else {
            img.write_to(&mut out, format)?;
        }
    }
    suite_core::fsutil::replace_file(&tmp, dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn photo_path(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])).save(&p).unwrap();
        p
    }

    fn photo(dir: &Path, name: &str, w: u32, h: u32) -> Src {
        Src::File(photo_path(dir, name, w, h))
    }

    fn never() -> bool {
        false
    }

    fn wait<T>(mut f: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "시간 초과");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn big_photos_are_kept_as_screen_sized_previews() {
        let dir = std::env::temp_dir().join(format!("view-loader-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let big = photo(&dir, "big.png", 1600, 1000);
        let small = photo(&dir, "small.png", 600, 400);
        let other = photo(&dir, "other.png", 1600, 1000);

        // 큰 사진은 화면 크기로 줄고, 원래 크기는 기억한다
        let d = decode_preview(&big, 400, &never, Options::default()).unwrap();
        assert_eq!((d.image.width(), d.image.height(), d.orig_w, d.orig_h), (400, 250, 1600, 1000));
        assert!(!d.is_full() && (d.ratio() - 0.25).abs() < 1e-6);
        // 화면보다 조금 큰 정도(1.5배 이내)면 그대로 둔다
        let d = decode_preview(&small, 400, &never, Options::default()).unwrap();
        assert!(d.is_full() && d.image.width() == 600);

        let loader = Loader::new();
        let ctx = egui::Context::default();
        loader.want(&[&big, &small, &other], &ctx, 400, 8192);
        let d = wait(|| loader.get(&big));
        assert_eq!(d.image.width(), 400);
        wait(|| loader.get(&small));
        wait(|| loader.get(&other));

        // 확대하면 현재 사진만 원본으로 풀고, 꺼내 간 뒤에는 로더가 사본을 들고 있지 않는다
        assert!(loader.take_full(&big).is_none());
        loader.request_full(&big);
        let (full, why) = wait(|| loader.take_full(&big));
        assert_eq!((full.width(), full.height(), why), (1600, 1000, None));
        assert_eq!(Arc::strong_count(&full), 1);
        loader.request_full(&big);
        assert!(loader.take_full(&big).is_none(), "한 번 넘긴 원본은 다시 풀지 않는다");

        // 다른 사진으로 넘어가면 목록에 없는 것과 원본 상태를 내린다
        loader.want(&[&other, &small], &ctx, 400, 8192);
        assert!(matches!(loader.state(&big), State::None));
        assert!(loader.get(&other).is_some() && loader.shared.inner.lock().unwrap().full.is_none());

        // GPU 한계보다 크면 원본도 그 크기까지만
        loader.want(&[&other], &ctx, 400, 800);
        loader.request_full(&other);
        assert_eq!(wait(|| loader.take_full(&other)).0.width(), 800);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 압축 파일을 풀지 않고 그 안의 그림을 폴더처럼 본다: 이름순 목록, 미리보기, 확대용 원본, 저장.
    #[test]
    fn pictures_inside_archives_are_shown_without_extracting() {
        use suite_archive::{compress, CompressOptions, Kind, Progress};
        let dir = std::env::temp_dir().join(format!("view-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let book = dir.join("책");
        // 이름순(자연 정렬)으로 p2 < p10, 폴더 "1권" < "2권"
        for (name, w) in [("1권/p10.png", 300u32), ("1권/p2.png", 1600), ("2권/p1.png", 500), ("표지.png", 640)] {
            photo_path(&book, name, w, 200);
        }
        std::fs::write(book.join("읽어보세요.txt"), "그림이 아닌 파일").unwrap();
        std::fs::create_dir_all(book.join("__MACOSX")).unwrap();
        std::fs::write(book.join("__MACOSX/._표지.png"), b"mac resource fork").unwrap();

        for (kind, password) in [(Kind::Zip, None), (Kind::SevenZ, None), (Kind::TarGz, None), (Kind::Tar, None), (Kind::Zip, Some("열쇠"))] {
            let out = dir.join(format!("책-{}.{}", password.is_some(), kind.ext()));
            compress(std::slice::from_ref(&book), &out, &CompressOptions { kind, level: 6, password: password.map(String::from) }, &Progress::new()).unwrap();
            let (pack, list) = crate::source::open_pack(&out, None).unwrap();
            let names: Vec<String> = list.iter().map(|s| s.inner_path().unwrap().to_string()).collect();
            assert_eq!(names, ["책/1권/p2.png", "책/1권/p10.png", "책/2권/p1.png", "책/표지.png"], "{}", kind.label());
            assert_eq!((list[0].name(), list[0].place()), ("p2.png".to_string(), format!("{} › 책/1권", pack.file_name())));
            assert!(list[0].file().is_none() && list[0].real_file() == out);

            let loader = Loader::new();
            let ctx = egui::Context::default();
            loader.want(&[&list[0], &list[1], &list[3]], &ctx, 400, 8192);
            if password.is_some() {
                // 이름은 보이지만 내용이 잠겼다: 암호를 넣으면 다시 읽는다
                wait(|| matches!(loader.state(&list[0]), State::NeedPassword { wrong: false }).then_some(()));
                pack.reader.set_password(Some("틀린 암호".into()));
                loader.retry_pack(pack.id);
                wait(|| matches!(loader.state(&list[0]), State::NeedPassword { wrong: true }).then_some(()));
                pack.reader.set_password(Some("열쇠".into()));
                loader.retry_pack(pack.id);
            }
            let d = wait(|| loader.get(&list[0]));
            assert_eq!((d.image.width(), d.orig_w, d.orig_h, d.format.as_str()), (400, 1600, 200, "PNG"), "{}", kind.label());
            assert_eq!(d.file_size, std::fs::metadata(book.join("1권/p2.png")).unwrap().len());
            assert_eq!(wait(|| loader.get(&list[1])).image.width(), 300);
            let cover = wait(|| loader.get(&list[3]));
            assert_eq!((cover.image.width(), cover.orig_w), (400, 640));
            loader.request_full(&list[0]);
            assert_eq!(wait(|| loader.take_full(&list[0])).0.width(), 1600);

            // 회전·자르기 결과는 다른 이름으로 저장할 수 있다(압축 파일은 건드리지 않는다)
            let before = std::fs::metadata(&out).unwrap().len();
            let saved = dir.join("꺼낸그림.png");
            save_edited(&list[2], &saved, 1, Some([0.0, 0.0, 100.0, 50.0]), (500, 200), Options::default()).unwrap();
            assert_eq!(image::image_dimensions(&saved).unwrap(), (100, 50));
            assert_eq!(std::fs::metadata(&out).unwrap().len(), before);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 실제 카메라·포토샵·일러스트레이터 파일로 확인한다(견본은 크고 남의 사진이라 저장소에 넣지 않는다).
    ///
    /// `LITE_VIEW_SAMPLES=<폴더> LITE_VIEW_EXE=<lite-view 실행 파일> [LITE_VIEW_OUT=<결과 폴더>]
    ///  cargo test -p lite-view --release -- --ignored real_files --nocapture`
    #[test]
    #[ignore]
    fn real_files() {
        let Some(root) = std::env::var_os("LITE_VIEW_SAMPLES").map(PathBuf::from) else { return };
        let out = std::env::var_os("LITE_VIEW_OUT").map(PathBuf::from);
        let save = |image: &egui::ColorImage, name: &str| {
            let Some(out) = &out else { return };
            let rgba = image::RgbaImage::from_raw(image.width() as u32, image.height() as u32, image.as_raw().to_vec()).unwrap();
            DynamicImage::ImageRgba8(rgba).to_rgb8().save(out.join(format!("{name}.jpg"))).unwrap();
        };
        let mut files: Vec<PathBuf> = walkdir(&root).into_iter().filter(|p| crate::source::is_image(p)).collect();
        files.sort();
        let mut saved_one = false;
        for file in files {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let src = Src::File(file);
            let t = Instant::now();
            match decode_preview(&src, 1920, &never, Options::default()) {
                Ok(d) => {
                    let took = t.elapsed().as_millis();
                    println!("{name}: {} · 원본 {}×{} · 화면 {}×{} · {took}ms{}", d.format, d.orig_w, d.orig_h, d.image.width(), d.image.height(), d.note.as_deref().map(|n| format!("\n      ⓘ {n}")).unwrap_or_default());
                    save(&d.image, &format!("{name}.화면"));
                    // 현상이 필요한 RAW 한 장은 돌리고 잘라 저장해 본다(자르기 좌표는 돌린 뒤의 원본 화소)
                    if let (Kind::Raw, false, Some(out), true) = (src.kind(), saved_one, &out, d.note.as_deref().is_some_and(|n| n.contains("현상해서"))) {
                        saved_one = true;
                        let dst = out.join(format!("{name}.저장.jpg"));
                        let crop = [d.orig_h as f32 / 4.0, d.orig_w as f32 / 4.0, d.orig_h as f32 / 2.0, d.orig_w as f32 / 2.0];
                        save_edited(&src, &dst, 1, Some(crop), (d.orig_w, d.orig_h), Options::default()).unwrap();
                        assert_eq!(image::image_dimensions(&dst).unwrap(), (d.orig_h / 2, d.orig_w / 2));
                        println!("      돌리고 잘라 저장: {}×{}", d.orig_h / 2, d.orig_w / 2);
                    }
                    if !d.is_full() {
                        let t = Instant::now();
                        match decode_full(&src, 8192, &never, Options::default()) {
                            Ok((full, why)) => {
                                println!("      확대: {}×{} · {}ms{}", full.width(), full.height(), t.elapsed().as_millis(), why.map(|w| format!(" · {w}")).unwrap_or_default());
                                save(&full, &format!("{name}.확대"));
                            }
                            Err(e) => println!("      확대 실패: {e:#}"),
                        }
                    }
                }
                Err(e) => println!("{name}: 실패 — {e:#}"),
            }
        }
    }

    fn walkdir(dir: &Path) -> Vec<PathBuf> {
        let mut out = vec![];
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walkdir(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    /// 다른 그림으로 넘어가면, 압축에서 꺼내 오길 기다리던 작업은 그만두고 새 그림을 맡는다.
    #[test]
    fn leaving_a_picture_stops_waiting_for_it() {
        use suite_archive::{compress, CompressOptions, Kind, Progress};
        let dir = std::env::temp_dir().join(format!("view-leave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let book = dir.join("책");
        for i in 0..40 {
            photo_path(&book, &format!("{i:03}.png"), 320, 240);
        }
        let out = dir.join("책.tar.gz");
        compress(std::slice::from_ref(&book), &out, &CompressOptions { kind: Kind::TarGz, level: 1, password: None }, &Progress::new()).unwrap();
        let (_pack, list) = crate::source::open_pack(&out, None).unwrap();
        let loader = Loader::new();
        let ctx = egui::Context::default();
        // 키를 누르고 있는 것처럼 빠르게 넘긴 뒤, 마지막에 선 그림이 뜨는지
        for i in (0..list.len()).rev() {
            loader.want(&[&list[i]], &ctx, 400, 8192);
        }
        assert_eq!(wait(|| loader.get(&list[0])).orig_w, 320);
        loader.want(&[&list[39], &list[0]], &ctx, 400, 8192);
        assert_eq!(wait(|| loader.get(&list[39])).orig_w, 320);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
