//! 백그라운드 디코딩과 메모리 관리.
//!
//! 현재·이전·다음 사진을 **화면 크기 미리보기**로만 들고 있고, 미리보기가 늘어나 보일 만큼 확대했을 때만
//! 현재 사진 한 장의 원본 해상도를 올린다. 2,400만 화소 사진은 원본 한 장이 96MB(RGBA)라서
//! 세 장을 원본으로 들고 있으면 300MB 가까이 되지만, 미리보기(1920 기준)는 장당 10MB 안팎이다.
//! 미리보기는 Lanczos3로 줄이므로, 큰 사진을 GPU가 한 번에 줄일 때 생기는 계단·물결 무늬도 없다.

use anyhow::Result;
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
    Loading,
    Ready(Arc<Decoded>),
    Failed(String),
}

pub enum State {
    None,
    Loading,
    Ready(Arc<Decoded>),
    Failed(String),
}

/// 현재 사진의 원본 해상도 상태.
enum Full {
    Wanted,
    Loading,
    Ready(Arc<egui::ColorImage>),
    /// 화면(GPU)으로 넘겼다. 메모리 쪽 사본은 더 들고 있지 않는다.
    Taken,
    Failed,
}

enum Job {
    Preview(PathBuf, u32),
    Full(PathBuf, u32),
}

struct Inner {
    /// 필요한 사진(우선순위 순: 현재, 다음, 이전). 여기 없는 것은 메모리에서 뺀다.
    wanted: Vec<PathBuf>,
    slots: HashMap<PathBuf, Slot>,
    full: Option<(PathBuf, Full)>,
    preview_side: u32,
    max_side: u32,
    ctx: Option<egui::Context>,
    quit: bool,
}

impl Inner {
    fn next_job(&mut self) -> Option<Job> {
        let preview = |slots: &mut HashMap<PathBuf, Slot>, p: &PathBuf, side| {
            slots.insert(p.clone(), Slot::Loading);
            Some(Job::Preview(p.clone(), side))
        };
        // 1순위: 지금 보는 사진
        if let Some(cur) = self.wanted.first() {
            if !self.slots.contains_key(cur) {
                return preview(&mut self.slots, cur, self.preview_side);
            }
        }
        // 2순위: 확대해 놓고 기다리는 원본
        if let Some((p, f @ Full::Wanted)) = &mut self.full {
            *f = Full::Loading;
            return Some(Job::Full(p.clone(), self.max_side));
        }
        // 3순위: 이웃 사진 미리 읽기
        let next = self.wanted.iter().skip(1).find(|p| !self.slots.contains_key(*p))?.clone();
        preview(&mut self.slots, &next, self.preview_side)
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
            inner: Mutex::new(Inner { wanted: vec![], slots: HashMap::new(), full: None, preview_side: 1920, max_side: 8192, ctx: None, quit: false }),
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
    pub fn want(&self, paths: &[&PathBuf], ctx: &egui::Context, preview_side: u32, max_side: u32) {
        let mut g = self.shared.inner.lock().unwrap();
        let inner = &mut *g;
        inner.preview_side = preview_side;
        inner.max_side = max_side;
        if inner.ctx.is_none() {
            inner.ctx = Some(ctx.clone());
        }
        // 사진이 한두 장뿐이면 이전·다음이 현재와 같다
        let mut list: Vec<&PathBuf> = Vec::with_capacity(paths.len());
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

    pub fn state(&self, path: &Path) -> State {
        match self.shared.inner.lock().unwrap().slots.get(path) {
            None => State::None,
            Some(Slot::Loading) => State::Loading,
            Some(Slot::Ready(d)) => State::Ready(d.clone()),
            Some(Slot::Failed(e)) => State::Failed(e.clone()),
        }
    }

    pub fn get(&self, path: &Path) -> Option<Arc<Decoded>> {
        match self.state(path) {
            State::Ready(d) => Some(d),
            _ => None,
        }
    }

    /// 파일이 바뀌었으니 다시 읽게 한다.
    pub fn invalidate(&self, path: &Path) {
        let mut g = self.shared.inner.lock().unwrap();
        g.slots.remove(path);
        if g.full.as_ref().is_some_and(|(p, _)| p == path) {
            g.full = None;
        }
        self.shared.wake.notify_all();
    }

    /// 현재 사진의 원본 해상도를 요청한다(한 번만 풀고, 실패하면 다시 시도하지 않는다).
    pub fn request_full(&self, path: &Path) {
        let mut g = self.shared.inner.lock().unwrap();
        if g.full.as_ref().is_some_and(|(p, _)| p == path) {
            return;
        }
        g.full = Some((path.to_path_buf(), Full::Wanted));
        self.shared.wake.notify_all();
    }

    /// 다 풀린 원본을 꺼낸다. 꺼낸 뒤에는 로더가 사본을 들고 있지 않으므로, 텍스처로 올리고 나면 메모리가 풀린다.
    pub fn take_full(&self, path: &Path) -> Option<Arc<egui::ColorImage>> {
        let mut g = self.shared.inner.lock().unwrap();
        match &mut g.full {
            Some((p, f @ Full::Ready(_))) if p == path => match std::mem::replace(f, Full::Taken) {
                Full::Ready(img) => Some(img),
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
            Job::Preview(path, side) => {
                let slot = match decode_preview(&path, side) {
                    Ok(d) => Slot::Ready(Arc::new(d)),
                    Err(e) => Slot::Failed(format!("{e:#}")),
                };
                // 그 사이 목록에서 빠졌으면 버린다(메모리 반환)
                if let Some(s) = shared.inner.lock().unwrap().slots.get_mut(&path) {
                    *s = slot;
                }
            }
            Job::Full(path, max_side) => {
                let done = match decode_full(&path, max_side) {
                    Ok(img) => Full::Ready(Arc::new(img)),
                    Err(_) => Full::Failed,
                };
                if let Some((p, f)) = &mut shared.inner.lock().unwrap().full {
                    if *p == path {
                        *f = done;
                    }
                }
            }
        }
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

/// 방향을 바로잡고 색을 sRGB로 맞춘 이미지(저장용).
pub fn load_oriented(path: &Path) -> Result<DynamicImage> {
    Ok(suite_image::load(path)?.0)
}

fn decode_preview(path: &Path, side: u32) -> Result<Decoded> {
    let (reader, fmt) = suite_image::open(path)?;
    let (mut img, icc) = suite_image::decode_with_profile(reader)?;
    let (orig_w, orig_h) = (img.width(), img.height());
    // 조금 큰 정도면 그대로 쓴다: 확대할 때 다시 풀 필요가 없고, 1.5배 이내 축소는 GPU로도 깨끗하다
    if orig_w.max(orig_h) > side + side / 2 {
        let (w, h) = suite_image::fit_within(orig_w, orig_h, side, side);
        img = suite_image::resize(img, w, h)?;
    }
    // 색 변환은 줄인 다음에 한다(픽셀 수만큼 빨라진다)
    if let Some(icc) = icc {
        suite_image::convert_to_srgb(&mut img, &icc);
    }
    Ok(Decoded {
        image: Arc::new(to_color_image(img)),
        orig_w,
        orig_h,
        exif: read_exif(path),
        file_size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        format: format!("{fmt:?}").to_uppercase(),
    })
}

fn decode_full(path: &Path, max_side: u32) -> Result<egui::ColorImage> {
    let mut img = load_oriented(path)?;
    let (w, h) = suite_image::fit_within(img.width(), img.height(), max_side, max_side);
    img = suite_image::resize(img, w, h)?;
    Ok(to_color_image(img))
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

fn read_exif(path: &Path) -> Vec<(String, String)> {
    use exif::{In, Tag};
    let Ok(file) = std::fs::File::open(path) else { return vec![] };
    let Ok(ex) = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file)) else { return vec![] };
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
                .map(|f| (label.to_string(), f.display_value().with_unit(&ex).to_string().trim_matches('"').to_string()))
        })
        .collect()
}

/// 회전(시계 방향 90°×n)과 자르기(회전 후 좌표, 원본 픽셀 [x,y,w,h])를 원본 해상도로 적용해 저장.
pub fn save_edited(src: &Path, dst: &Path, quarter_turns: u8, crop: Option<[f32; 4]>) -> Result<()> {
    use anyhow::Context;
    let mut img = load_oriented(src)?;
    img = match quarter_turns % 4 {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img,
    };
    if let Some([x, y, w, h]) = crop {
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

    fn photo(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let p = dir.join(name);
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])).save(&p).unwrap();
        p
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
        let d = decode_preview(&big, 400).unwrap();
        assert_eq!((d.image.width(), d.image.height(), d.orig_w, d.orig_h), (400, 250, 1600, 1000));
        assert!(!d.is_full() && (d.ratio() - 0.25).abs() < 1e-6);
        // 화면보다 조금 큰 정도(1.5배 이내)면 그대로 둔다
        let d = decode_preview(&small, 400).unwrap();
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
        let full = wait(|| loader.take_full(&big));
        assert_eq!((full.width(), full.height()), (1600, 1000));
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
        assert_eq!(wait(|| loader.take_full(&other)).width(), 800);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
