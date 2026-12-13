//! PDF 용량 줄이기.
//!
//! 큰 PDF는 대개 사진·스캔 이미지가 용량의 거의 전부다. 그래서
//!
//! 1. 이미지가 **페이지에 놓인 크기**를 재서, 필요한 해상도(DPI)보다 촘촘한 것만 줄이고
//! 2. JPEG(mozjpeg 방식)으로 다시 압축해 **실제로 작아질 때만** 바꾼다.
//! 3. 그 밖에는 화질과 무관한 정리다: 같은 내용의 스트림을 하나로 합치고, 안 쓰는 객체를 버리고,
//!    스트림을 최고 단계(libdeflate)로 다시 압축하고, 작은 객체들을 객체 스트림으로 묶어 저장한다.
//!
//! 모르는 것은 건드리지 않는다. 다음 이미지는 그대로 둔다(3번의 무손실 정리만 받는다).
//! - CMYK·팔레트·별색 이미지, 1비트 흑백(팩스·JBIG2), JPEG 2000
//! - 색 키 마스크가 걸렸거나 값 범위(Decode)를 바꿔 쓰는 이미지
//! - 어디에 얼마만 하게 그려지는지 확인하지 못한 이미지(무늬·주석 모양 안에서 쓰이는 것 등)
//!
//! 글자와 벡터 그림은 바뀌지 않는다. 책갈피·링크·양식도 그대로 남는다.

use anyhow::{bail, Result};
use image::DynamicImage;
use lopdf::content::Content;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Options {
    /// 이미지 최대 해상도(DPI, 페이지에 놓인 크기 기준). 0이면 해상도는 그대로 둔다.
    pub max_dpi: u32,
    /// JPEG 품질(1~100). 0이면 이미지 화질을 건드리지 않는다(무손실 정리만).
    pub quality: u8,
}

impl Options {
    /// 화면으로만 볼 문서(메일 첨부·메신저)
    pub const SCREEN: Options = Options { max_dpi: 110, quality: 60 };
    /// 화면과 보통 인쇄
    pub const NORMAL: Options = Options { max_dpi: 150, quality: 75 };
    /// 인쇄용
    pub const PRINT: Options = Options { max_dpi: 300, quality: 85 };
    /// 화질 그대로(구조 정리와 무손실 재압축만)
    pub const LOSSLESS: Options = Options { max_dpi: 0, quality: 0 };

    pub fn lossy(&self) -> bool {
        self.quality > 0
    }
}

impl Default for Options {
    fn default() -> Self {
        Options::NORMAL
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub before: u64,
    /// 줄인 뒤 크기. 더 줄일 수 없었으면 `before`와 같다.
    pub after: u64,
    /// 다시 압축해 볼 수 있었던 이미지 수
    pub images: usize,
    /// 그중 실제로 바꾼 수
    pub images_changed: usize,
    /// 내용이 같아 하나로 합친 스트림 수
    pub merged: usize,
    /// 전자서명이 들어 있던 문서(고치면 서명은 무효가 된다)
    pub signed: bool,
    /// 암호로 보호돼 있던 문서(결과는 다른 저장과 마찬가지로 보호가 풀린 파일이다)
    pub unlocked: bool,
}

impl Report {
    pub fn saved_percent(&self) -> u32 {
        if self.before == 0 {
            return 0;
        }
        (100.0 - self.after as f64 * 100.0 / self.before as f64).round().max(0.0) as u32
    }

    pub fn summary(&self) -> String {
        use suite_core::fsutil::human_size;
        let mut s = format!("{} → {} ({}% 줄임)", human_size(self.before), human_size(self.after), self.saved_percent());
        if self.images > 0 {
            s += &format!(" · 이미지 {}개 중 {}개 다시 압축", self.images, self.images_changed);
        }
        if self.merged > 0 {
            s += &format!(" · 중복 {}개 합침", self.merged);
        }
        if self.signed {
            s += " · 전자서명은 무효가 됩니다";
        }
        if self.unlocked {
            s += " · 암호 보호는 풀린 채로 저장됩니다";
        }
        s
    }
}

/// 진행 상황과 취소. 이미지 한 장이 끝날 때마다 `done`이 오른다.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pub cancel: AtomicBool,
}

impl Progress {
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            bail!("취소했습니다");
        }
        Ok(())
    }
}

/// 문서를 줄인다. `before`는 견줄 기준 크기(원본 파일 크기).
///
/// 작아졌으면 새 파일 내용을 돌려준다. 더 줄일 수 없었으면 `None`(그리고 `after == before`).
pub fn shrink(mut doc: Document, before: u64, o: &Options, p: &Progress) -> Result<(Option<Vec<u8>>, Report)> {
    let pages = doc.get_pages().len();
    if doc.is_encrypted() || pages == 0 {
        bail!("읽을 수 있는 쪽이 없습니다(암호가 걸렸거나 손상된 문서)");
    }
    let mut rep = Report { before, after: before, signed: is_signed(&doc), unlocked: doc.was_encrypted(), ..Default::default() };
    doc.prune_objects();

    // 1·2. 이미지
    let jobs = plan(&doc, o);
    rep.images = jobs.len();
    p.total.store(jobs.len(), Ordering::Relaxed);
    let done = run_jobs(&doc, &jobs, o, p);
    p.check()?;
    let mut touched = HashSet::new();
    for new in done {
        touched.insert(new.id);
        apply(&mut doc, new);
    }
    rep.images_changed = touched.len();

    // 3. 무손실 정리
    for (_, page) in doc.get_pages() {
        if let Ok(d) = doc.get_dictionary_mut(page) {
            d.remove(b"Thumb"); // 페이지 미리보기 그림은 뷰어가 직접 그리므로 필요 없다
        }
    }
    rep.merged = dedup_streams(&mut doc);
    recompress_streams(&mut doc, &touched, &p.cancel);
    p.check()?;
    let pdfa1 = is_pdfa1(&doc);
    doc.prune_objects();
    doc.renumber_objects();

    let mut out = Vec::with_capacity((before as usize / 2).min(256 << 20));
    if pdfa1 {
        // PDF/A-1은 PDF 1.4 기준이라 객체 스트림을 쓸 수 없다
        doc.save_to(&mut out)?;
    } else {
        let opts = lopdf::SaveOptions {
            use_object_streams: true,
            use_xref_streams: true,
            object_stream_config: lopdf::ObjectStreamConfig { max_objects_per_stream: 200, compression_level: 9 },
            ..Default::default()
        };
        doc.save_with_options(&mut out, opts)?;
    }
    // 1%도 줄지 않으면 새 파일을 만들 까닭이 없다
    if out.len() as u64 * 100 > before * 99 {
        return Ok((None, rep));
    }
    // 만든 파일이 다시 읽히고 쪽수가 같은지 확인한 다음에만 내놓는다
    let check = Document::load_mem(&out).map_err(|e| anyhow::anyhow!("줄인 결과를 다시 읽을 수 없어 저장하지 않았습니다: {e}"))?;
    if check.get_pages().len() != pages {
        bail!("줄인 결과의 쪽수가 달라 저장하지 않았습니다");
    }
    rep.after = out.len() as u64;
    Ok((Some(out), rep))
}

// ───────────────────────── 이미지가 놓인 크기 ─────────────────────────

/// 변환 행렬 `[a b c d e f]`: x' = a·x + c·y + e, y' = b·x + d·y + f
type Mat = [f64; 6];
const IDENT: Mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `m`을 먼저, `n`을 나중에 적용하는 행렬.
fn mul(m: &Mat, n: &Mat) -> Mat {
    [
        m[0] * n[0] + m[1] * n[2],
        m[0] * n[1] + m[1] * n[3],
        m[2] * n[0] + m[3] * n[2],
        m[2] * n[1] + m[3] * n[3],
        m[4] * n[0] + m[5] * n[2] + n[4],
        m[4] * n[1] + m[5] * n[3] + n[5],
    ]
}

fn num(o: &Object) -> Option<f64> {
    match o {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

fn mat_of(v: &[Object]) -> Option<Mat> {
    if v.len() != 6 {
        return None;
    }
    let mut m = IDENT;
    for (slot, o) in m.iter_mut().zip(v) {
        *slot = num(o)?;
    }
    Some(m)
}

/// 참조면 가리키는 객체를 돌려준다.
fn resolve<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    doc.dereference(o).map(|(_, o)| o).unwrap_or(o)
}

fn int(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<i64> {
    resolve(doc, d.get(key).ok()?).as_i64().ok()
}

fn stream(doc: &Document, id: ObjectId) -> Option<&Stream> {
    doc.get_object(id).ok()?.as_stream().ok()
}

fn is_image(s: &Stream) -> bool {
    matches!(s.dict.get(b"Subtype").and_then(Object::as_name), Ok(b"Image"))
}

/// 페이지 내용을 따라가며 이미지가 그려지는 크기를 모은다.
struct Scan<'a> {
    doc: &'a Document,
    /// 이미지별로, 그려진 것 중 가장 큰 가로·세로(pt)
    size: HashMap<ObjectId, (f64, f64)>,
    /// 우리가 들여다본 XObject 사전을 들고 있는 객체들. 이미지를 가리키는 곳이 모두 여기 들어 있어야
    /// "그려지는 자리를 다 안다"고 할 수 있다.
    containers: HashSet<ObjectId>,
    /// 내용을 끝까지 해석했는가. 아니면 놓친 자리가 있을 수 있으니 해상도는 줄이지 않는다.
    complete: bool,
    budget: usize,
}

type Res<'a> = Option<(&'a Dictionary, ObjectId)>;

impl<'a> Scan<'a> {
    /// 사전과, 그 사전을 담고 있는 간접 객체의 번호.
    fn dict_at(&self, o: &'a Object, owner: ObjectId) -> Res<'a> {
        match o {
            Object::Dictionary(d) => Some((d, owner)),
            Object::Reference(id) => self.doc.get_dictionary(*id).ok().map(|d| (d, *id)),
            _ => None,
        }
    }

    /// 페이지의 자원 사전(없으면 부모 쪽에서 물려받는다).
    fn page_resources(&self, page: ObjectId) -> Res<'a> {
        let mut id = page;
        for _ in 0..64 {
            let d = self.doc.get_dictionary(id).ok()?;
            if let Ok(r) = d.get(b"Resources") {
                return self.dict_at(r, id);
            }
            id = d.get(b"Parent").and_then(Object::as_reference).ok()?;
        }
        None
    }

    fn walk(&mut self, content: &[u8], res: Res<'a>, base: Mat, stack: &mut Vec<ObjectId>) {
        let xobjects = res.and_then(|(d, owner)| d.get(b"XObject").ok().and_then(|x| self.dict_at(x, owner)));
        if let Some((_, owner)) = xobjects {
            self.containers.insert(owner);
        }
        let mut saved: Vec<Mat> = vec![];
        let mut ctm = base;
        for op in Content::decode_iter(content) {
            let Ok(op) = op else {
                self.complete = false;
                return;
            };
            if self.budget == 0 {
                self.complete = false;
                return;
            }
            self.budget -= 1;
            match op.operator.as_str() {
                "q" => saved.push(ctm),
                "Q" => {
                    if let Some(m) = saved.pop() {
                        ctm = m;
                    }
                }
                "cm" => match mat_of(&op.operands) {
                    Some(m) => ctm = mul(&m, &ctm),
                    None => {
                        self.complete = false;
                        return;
                    }
                },
                "Do" => {
                    let target = op
                        .operands
                        .first()
                        .and_then(|n| n.as_name().ok())
                        .and_then(|n| xobjects?.0.get(n).ok())
                        .and_then(|r| r.as_reference().ok());
                    let Some(id) = target else { continue };
                    let Some(s) = stream(self.doc, id) else { continue };
                    match s.dict.get(b"Subtype").and_then(Object::as_name) {
                        Ok(b"Image") => {
                            let e = self.size.entry(id).or_insert((0.0, 0.0));
                            e.0 = e.0.max(ctm[0].hypot(ctm[1]));
                            e.1 = e.1.max(ctm[2].hypot(ctm[3]));
                        }
                        Ok(b"Form") if stack.len() < 12 && !stack.contains(&id) => {
                            let m = s
                                .dict
                                .get(b"Matrix")
                                .ok()
                                .and_then(|o| resolve(self.doc, o).as_array().ok())
                                .and_then(|a| mat_of(a))
                                .unwrap_or(IDENT);
                            // 자원 사전이 없는 옛 방식의 폼은 부른 쪽 것을 쓴다
                            let sub = s.dict.get(b"Resources").ok().and_then(|r| self.dict_at(r, id)).or(res);
                            let Ok(data) = s.get_plain_content() else {
                                self.complete = false;
                                continue;
                            };
                            stack.push(id);
                            self.walk(&data, sub, mul(&m, &ctm), stack);
                            stack.pop();
                        }
                        Ok(b"Form") => self.complete = false,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

/// 객체마다 "누가 나를 가리키는가".
fn referrers(doc: &Document) -> HashMap<ObjectId, Vec<ObjectId>> {
    fn collect(o: &Object, owner: ObjectId, out: &mut HashMap<ObjectId, Vec<ObjectId>>) {
        match o {
            Object::Reference(id) => out.entry(*id).or_default().push(owner),
            Object::Array(a) => a.iter().for_each(|x| collect(x, owner, out)),
            Object::Dictionary(d) => d.iter().for_each(|(_, x)| collect(x, owner, out)),
            Object::Stream(s) => s.dict.iter().for_each(|(_, x)| collect(x, owner, out)),
            _ => {}
        }
    }
    let mut out = HashMap::new();
    for (id, o) in &doc.objects {
        collect(o, *id, &mut out);
    }
    out
}

/// 그려지는 자리를 빠짐없이 아는 이미지와 그 크기(pt). 두 번째는 그런 이미지에 딸린 투명도 마스크.
struct Usage {
    images: HashMap<ObjectId, (f64, f64)>,
    masks: HashMap<ObjectId, (f64, f64)>,
    complete: bool,
}

fn smask_of(s: &Stream) -> Option<ObjectId> {
    s.dict.get(b"SMask").and_then(Object::as_reference).ok()
}

fn usage(doc: &Document) -> Usage {
    let mut scan = Scan { doc, size: HashMap::new(), containers: HashSet::new(), complete: true, budget: 20_000_000 };
    for (_, page) in doc.get_pages() {
        let res = scan.page_resources(page);
        let content = doc.get_page_content(page);
        scan.walk(&content, res, IDENT, &mut vec![]);
    }
    let refs = referrers(doc);
    let Scan { size, containers, complete, .. } = scan;
    // 우리가 따라가지 않은 곳(무늬·주석 모양·글꼴 등)에서도 쓰이는 이미지는 크기를 다 안다고 할 수 없다
    let images: HashMap<ObjectId, (f64, f64)> =
        size.into_iter().filter(|(id, _)| refs.get(id).is_some_and(|r| r.iter().all(|o| containers.contains(o)))).collect();
    // 투명도 마스크는 주인 이미지와 같은 자리에 같은 크기로 놓인다
    let mut masks: HashMap<ObjectId, (f64, f64)> = HashMap::new();
    for (id, sz) in &images {
        if let Some(m) = stream(doc, *id).and_then(smask_of) {
            let e = masks.entry(m).or_insert((0.0, 0.0));
            *e = (e.0.max(sz.0), e.1.max(sz.1));
        }
    }
    masks.retain(|m, _| !images.contains_key(m) && refs.get(m).is_some_and(|r| r.iter().all(|o| images.contains_key(o))));
    Usage { images, masks, complete }
}

// ───────────────────────── 무엇을 어떻게 바꿀지 ─────────────────────────

struct Job {
    id: ObjectId,
    w: u32,
    h: u32,
    gray: bool,
    /// 원본이 JPEG인가(아니면 무손실 압축)
    dct: bool,
    mask: bool,
    target: (u32, u32),
    old_len: usize,
}

/// 색 공간의 성분 수. 회색 1, RGB 3. 그 밖(CMYK·팔레트·별색·Lab)은 None.
fn components(doc: &Document, cs: &Object) -> Option<usize> {
    match resolve(doc, cs) {
        Object::Name(n) => match n.as_slice() {
            b"DeviceGray" => Some(1),
            b"DeviceRGB" => Some(3),
            _ => None,
        },
        Object::Array(a) => match a.first()?.as_name().ok()? {
            b"CalGray" => Some(1),
            b"CalRGB" => Some(3),
            b"ICCBased" => {
                let profile = resolve(doc, a.get(1)?).as_stream().ok()?;
                let n = int(doc, &profile.dict, b"N")?;
                // 성분이 3개여도 Lab 프로필일 수 있다. 프로필 머리의 색 공간 표시까지 본다.
                let head = profile.get_plain_content().ok()?;
                match (n, head.get(16..20)?) {
                    (1, b"GRAY") => Some(1),
                    (3, b"RGB ") => Some(3),
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// `/Decode`가 없거나 기본값(0→1)인가.
fn default_decode(doc: &Document, d: &Dictionary, n: usize) -> bool {
    let Ok(o) = d.get(b"Decode") else { return true };
    let Ok(a) = resolve(doc, o).as_array() else { return false };
    a.len() == n * 2 && a.iter().enumerate().all(|(i, v)| num(v) == Some((i % 2) as f64))
}

struct JpegInfo {
    comps: u8,
    w: u32,
    h: u32,
    bits: u8,
    /// Adobe 표시의 색 변환 값(0이면 변환 없이 RGB를 그대로 담았다는 뜻)
    adobe_transform: Option<u8>,
    /// 성분 이름이 'R','G','B'인가(역시 변환 없는 RGB)
    rgb_ids: bool,
}

fn jpeg_info(b: &[u8]) -> Option<JpegInfo> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    let mut adobe = None;
    let mut sof: Option<(u8, u32, u32, u8, bool)> = None;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        match m {
            0xFF => {
                i += 1;
                continue;
            }
            0x01 | 0xD0..=0xD8 => {
                i += 2;
                continue;
            }
            0xD9 | 0xDA => break,
            _ => {}
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 || i + 2 + len > b.len() {
            return None;
        }
        let seg = &b[i + 4..i + 2 + len];
        match m {
            0xEE if seg.len() >= 12 && &seg[..5] == b"Adobe" => adobe = Some(seg[11]),
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => {
                if seg.len() < 6 {
                    return None;
                }
                let n = seg[5];
                let ids: Vec<u8> = (0..n as usize).filter_map(|k| seg.get(6 + k * 3).copied()).collect();
                let h = u16::from_be_bytes([seg[1], seg[2]]) as u32;
                let w = u16::from_be_bytes([seg[3], seg[4]]) as u32;
                sof = Some((n, w, h, seg[0], ids == *b"RGB"));
            }
            _ => {}
        }
        i += 2 + len;
    }
    let (comps, w, h, bits, rgb_ids) = sof?;
    Some(JpegInfo { comps, w, h, bits, adobe_transform: adobe, rgb_ids })
}

/// 스트림을 우리가 풀 수 있는가. `Some(true)`는 JPEG, `Some(false)`는 무손실 압축(또는 압축 없음).
fn encoding(s: &Stream) -> Option<bool> {
    if !s.dict.has(b"Filter") {
        return Some(false);
    }
    let f = s.filters().ok()?;
    if f.len() == 1 && f[0] == b"DCTDecode" {
        // 색 변환을 따로 지정한 JPEG은 드물고 해석이 갈리므로 건드리지 않는다
        return (!s.dict.has(b"DecodeParms")).then_some(true);
    }
    let known: [&[u8]; 5] = [b"FlateDecode", b"LZWDecode", b"ASCII85Decode", b"ASCIIHexDecode", b"RunLengthDecode"];
    f.iter().all(|n| known.contains(n)).then_some(false)
}

/// 필요한 해상도에 맞춘 크기. 조금 넘는 정도(1.2배 이내)면 다시 만드는 손해가 더 크므로 그대로 둔다.
fn target_size(w: u32, h: u32, placed: (f64, f64), max_dpi: u32) -> (u32, u32) {
    if max_dpi == 0 || placed.0 < 0.5 || placed.1 < 0.5 {
        return (w, h);
    }
    let need_w = placed.0 / 72.0 * max_dpi as f64;
    let need_h = placed.1 / 72.0 * max_dpi as f64;
    let scale = (need_w / w as f64).max(need_h / h as f64);
    if scale * 1.2 >= 1.0 {
        return (w, h);
    }
    (((w as f64 * scale).ceil() as u32).clamp(1, w), ((h as f64 * scale).ceil() as u32).clamp(1, h))
}

fn plan(doc: &Document, o: &Options) -> Vec<Job> {
    let u = usage(doc);
    let mut jobs = vec![];
    let all = u.images.iter().map(|(id, sz)| (*id, *sz, false)).chain(u.masks.iter().map(|(id, sz)| (*id, *sz, true)));
    for (id, placed, mask) in all {
        let job = (|| {
            let s = stream(doc, id)?;
            let d = &s.dict;
            if !is_image(s) || s.content.len() < 2048 || d.has(b"F") || d.has(b"Alternates") || d.has(b"OPI") || d.has(b"Matte") {
                return None;
            }
            if matches!(d.get(b"ImageMask"), Ok(Object::Boolean(true))) || int(doc, d, b"BitsPerComponent") != Some(8) {
                return None;
            }
            if int(doc, d, b"SMaskInData").unwrap_or(0) != 0 || matches!(d.get(b"Mask").map(|m| resolve(doc, m)), Ok(Object::Array(_))) {
                return None;
            }
            // 미리 곱한 투명도(Matte)는 마스크와 그림의 크기가 꼭 같아야 한다. 둘 다 그대로 둔다.
            if smask_of(s).and_then(|m| stream(doc, m)).is_some_and(|m| m.dict.has(b"Matte")) {
                return None;
            }
            let (w, h) = (int(doc, d, b"Width")?, int(doc, d, b"Height")?);
            if !(1..=30_000).contains(&w) || !(1..=30_000).contains(&h) {
                return None;
            }
            let (w, h) = (w as u32, h as u32);
            let n = components(doc, d.get(b"ColorSpace").ok()?)?;
            if (mask && n != 1) || !default_decode(doc, d, n) {
                return None;
            }
            let dct = encoding(s)?;
            if dct {
                // JPEG을 화질 손실 없이 더 줄일 방법은 없다. 마스크가 JPEG인 드문 경우도 그대로 둔다.
                if mask || !o.lossy() {
                    return None;
                }
                let info = jpeg_info(&s.content)?;
                let plain_ycc = info.comps == 1 || (info.adobe_transform.unwrap_or(1) == 1 && !info.rgb_ids);
                if info.bits != 8 || info.comps as usize != n || (info.w, info.h) != (w, h) || !plain_ycc {
                    return None;
                }
            }
            let target = if o.lossy() && u.complete { target_size(w, h, placed, o.max_dpi) } else { (w, h) };
            Some(Job { id, w, h, gray: n == 1, dct, mask, target, old_len: s.content.len() })
        })();
        jobs.extend(job);
    }
    // 결과가 실행할 때마다 같도록 번호순으로
    jobs.sort_by_key(|j| j.id);
    jobs
}

// ───────────────────────── 이미지 다시 만들기 ─────────────────────────

struct NewImage {
    id: ObjectId,
    data: Vec<u8>,
    w: u32,
    h: u32,
    comps: usize,
    dct: bool,
    predictor: bool,
}

fn zlib(data: &[u8], level: i32) -> Vec<u8> {
    let mut c = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(level).expect("1~12"));
    let mut out = vec![0u8; c.zlib_compress_bound(data.len())];
    let n = c.zlib_compress(data, &mut out).expect("버퍼는 상한만큼 잡았다");
    out.truncate(n);
    out
}

/// libdeflate 단계. 가장 촘촘한 12단계는 9단계보다 2~4배 느리지만 이미지 데이터에서 7~13% 더 작다
/// (사진 24장 16.2→15.1MB, 화면 갈무리 8장 433→376KB로 잰 값). 아주 큰 스트림만 9단계로 한다.
fn level_for(len: usize) -> i32 {
    if len <= 16 << 20 { 12 } else { 9 }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i16, b as i16, c as i16);
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// PNG 방식 줄 필터. 줄마다 다섯 가지를 해 보고 값이 가장 작게 나오는 것을 고른다.
/// 사진·그라데이션은 이렇게 하고 압축하면 훨씬 작다. 결과는 줄마다 필터 번호 1바이트가 앞에 붙는다.
fn png_filter(px: &[u8], w: usize, n: usize) -> Vec<u8> {
    let stride = w * n;
    let rows = px.len() / stride;
    let mut out = Vec::with_capacity(px.len() + rows);
    let zero = vec![0u8; stride];
    let mut cand: [Vec<u8>; 5] = std::array::from_fn(|_| vec![0u8; stride]);
    for y in 0..rows {
        let row = &px[y * stride..(y + 1) * stride];
        let up = if y == 0 { &zero[..] } else { &px[(y - 1) * stride..y * stride] };
        for x in 0..stride {
            let a = if x >= n { row[x - n] } else { 0 };
            let b = up[x];
            let c = if x >= n { up[x - n] } else { 0 };
            cand[0][x] = row[x];
            cand[1][x] = row[x].wrapping_sub(a);
            cand[2][x] = row[x].wrapping_sub(b);
            cand[3][x] = row[x].wrapping_sub(((a as u16 + b as u16) / 2) as u8);
            cand[4][x] = row[x].wrapping_sub(paeth(a, b, c));
        }
        let cost = |f: &Vec<u8>| f.iter().map(|&v| (v as i8).unsigned_abs() as u32).sum::<u32>();
        let best = (0..5).min_by_key(|&f| cost(&cand[f])).unwrap_or(0);
        out.push(best as u8);
        out.extend_from_slice(&cand[best]);
    }
    out
}

/// 무손실 압축 결과와, 줄 필터를 썼는지.
fn best_flate(px: &[u8], w: usize, n: usize) -> (Vec<u8>, bool) {
    let level = level_for(px.len());
    let filtered = zlib(&png_filter(px, w, n), level);
    if px.len() > 32 << 20 {
        return (filtered, true); // 아주 큰 이미지는 한 번만 해 본다
    }
    let plain = zlib(px, level);
    if plain.len() <= filtered.len() { (plain, false) } else { (filtered, true) }
}

fn process(s: &Stream, j: &Job, o: &Options) -> Option<NewImage> {
    let n = if j.gray { 1 } else { 3 };
    let need = j.w as usize * j.h as usize * n;
    let mut px: Vec<u8> = if j.dct {
        let img = image::load_from_memory_with_format(&s.content, image::ImageFormat::Jpeg).ok()?;
        if (img.width(), img.height()) != (j.w, j.h) {
            return None;
        }
        match (img, j.gray) {
            (DynamicImage::ImageLuma8(b), true) => b.into_raw(),
            (DynamicImage::ImageRgb8(b), false) => b.into_raw(),
            _ => return None,
        }
    } else {
        let mut raw = s.get_plain_content().ok()?;
        if raw.len() < need {
            return None; // 깨졌거나 우리가 모르는 배치
        }
        raw.truncate(need);
        raw
    };
    let (tw, th) = j.target;
    if (tw, th) != (j.w, j.h) {
        let img = if j.gray {
            DynamicImage::ImageLuma8(image::GrayImage::from_raw(j.w, j.h, px)?)
        } else {
            DynamicImage::ImageRgb8(image::RgbImage::from_raw(j.w, j.h, px)?)
        };
        px = match suite_image::resize(img, tw, th).ok()? {
            DynamicImage::ImageLuma8(b) => b.into_raw(),
            DynamicImage::ImageRgb8(b) => b.into_raw(),
            _ => return None,
        };
    }
    // 마스크는 가장자리가 번지면 티가 나므로 무손실로만 다시 압축한다
    let jpeg = if o.lossy() && !j.mask { suite_image::encode_jpeg(&px, tw, th, j.gray, o.quality).ok() } else { None };
    let flate = match &jpeg {
        _ if j.dct => None,
        // 빠른 단계로 먼저 가늠해 본다. JPEG이 그 1/3도 안 되면 사진이 분명하므로, 몇 초씩 걸리는
        // 최고 단계 압축은 해 보지 않는다(6단계와 12단계의 차이는 많아야 20% 안팎이다).
        Some(jp) if jp.len() * 3 <= zlib(&png_filter(&px, tw as usize, n), 6).len().min(zlib(&px, 6).len()) => None,
        _ => Some(best_flate(&px, tw as usize, n)),
    };
    let (data, dct, predictor) = match (jpeg, flate) {
        // 원본이 무손실일 때: JPEG이 절반 이하로 줄면 사진·스캔이다. 아니면 글자·도표 화면이니 무손실로 둔다.
        (Some(jp), Some((fl, pred))) => {
            if jp.len() * 2 <= fl.len() { (jp, true, false) } else { (fl, false, pred) }
        }
        (Some(jp), None) => (jp, true, false),
        (None, Some((fl, pred))) => (fl, false, pred),
        (None, None) => return None,
    };
    // 10% 넘게 줄 때만 바꾼다. 이미 잘 압축된 JPEG을 괜히 한 번 더 깎지 않는다.
    (data.len() * 10 < j.old_len * 9).then_some(NewImage { id: j.id, data, w: tw, h: th, comps: n, dct, predictor })
}

/// 이미지 여러 장을 코어 수만큼 동시에 처리한다. 큰 스캔 수십 장을 한꺼번에 풀어 메모리가 바닥나지
/// 않도록 메모리 예산 안에서만 동시에 돌린다(전용 스레드: rayon 작업자 안에서 기다리면 교착될 수 있다).
fn run_jobs(doc: &Document, jobs: &[Job], o: &Options, p: &Progress) -> Vec<NewImage> {
    let gate = suite_core::sys::MemoryGate::for_this_pc();
    let next = AtomicUsize::new(0);
    let out = Mutex::new(vec![]);
    let workers = suite_core::sys::cpu_count().min(jobs.len());
    std::thread::scope(|sc| {
        for _ in 0..workers {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= jobs.len() || p.cancel.load(Ordering::Relaxed) {
                    break;
                }
                let j = &jobs[i];
                let n = if j.gray { 1 } else { 3 };
                let cost = j.w as u64 * j.h as u64 * n * 3 + j.target.0 as u64 * j.target.1 as u64 * n * 4 + (8 << 20);
                let _permit = gate.acquire(cost);
                if p.cancel.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(new) = stream(doc, j.id).and_then(|s| process(s, j, o)) {
                    out.lock().unwrap().push(new);
                }
                p.done.fetch_add(1, Ordering::Relaxed);
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort_by_key(|n| n.id);
    out
}

fn apply(doc: &mut Document, new: NewImage) {
    let Ok(Object::Stream(s)) = doc.get_object_mut(new.id) else { return };
    s.dict.set("Width", new.w as i64);
    s.dict.set("Height", new.h as i64);
    s.dict.remove(b"DecodeParms");
    if new.dct {
        s.dict.set("Filter", "DCTDecode");
    } else {
        s.dict.set("Filter", "FlateDecode");
        if new.predictor {
            s.dict.set("DecodeParms", dictionary! { "Predictor" => 15, "Colors" => new.comps as i64, "BitsPerComponent" => 8, "Columns" => new.w as i64 });
        }
    }
    s.set_content(new.data);
}

// ───────────────────────── 무손실 정리 ─────────────────────────

/// 저장할 때 새로 만들어지거나(객체 스트림·참조표) 압축하지 않는 것이 관례인(문서 정보 XML) 스트림.
fn is_special(s: &Stream) -> bool {
    matches!(s.dict.get(b"Type").and_then(Object::as_name), Ok(b"ObjStm" | b"XRef" | b"Metadata"))
}

/// 사전도 내용도 같은 스트림을 하나로 합친다. 여러 PDF를 이어 붙인 문서에서 글꼴·로고·색 프로필이
/// 파일마다 따로 들어 있는 경우에 효과가 크다. 합친 수를 돌려준다.
pub fn dedup_streams(doc: &mut Document) -> usize {
    use std::hash::{Hash, Hasher};
    let mut total = 0;
    // 자식이 합쳐지면 부모끼리도 같아질 수 있으므로(같은 마스크를 가리키게 된 두 이미지) 몇 번 되풀이한다
    for _ in 0..4 {
        let mut groups: HashMap<u64, Vec<ObjectId>> = HashMap::new();
        for (id, obj) in &doc.objects {
            let Object::Stream(s) = obj else { continue };
            if s.content.len() < 64 || is_special(s) {
                continue;
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            s.content.hash(&mut h);
            s.dict.len().hash(&mut h);
            groups.entry(h.finish()).or_default().push(*id);
        }
        let mut map: HashMap<ObjectId, ObjectId> = HashMap::new();
        for ids in groups.values().filter(|v| v.len() > 1) {
            let mut keep: Vec<ObjectId> = vec![];
            for id in ids {
                let Some(s) = stream(doc, *id) else { continue };
                let same = keep.iter().find(|k| stream(doc, **k).is_some_and(|t| t.dict == s.dict && t.content == s.content));
                match same {
                    Some(k) => {
                        map.insert(*id, *k);
                    }
                    None => keep.push(*id),
                }
            }
        }
        if map.is_empty() {
            break;
        }
        total += map.len();
        doc.traverse_objects(|o| {
            if let Object::Reference(id) = o {
                if let Some(to) = map.get(id) {
                    *id = *to;
                }
            }
        });
        for id in map.keys() {
            doc.objects.remove(id);
        }
    }
    total
}

/// zlib 스트림을 엄격하게 푼다. 조금이라도 이상하면 None(그 스트림은 그대로 둔다).
fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    const LIMIT: u64 = 1 << 30;
    let mut out = Vec::with_capacity(data.len().saturating_mul(3).min(64 << 20));
    flate2::read::ZlibDecoder::new(data).take(LIMIT + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= LIMIT).then_some(out)
}

/// 압축이 안 됐거나 Deflate로 압축된 스트림을 가장 촘촘한 단계로 다시 압축한다(내용은 그대로).
fn recompress_streams(doc: &mut Document, skip: &HashSet<ObjectId>, cancel: &AtomicBool) {
    use rayon::prelude::*;
    let work: Vec<(ObjectId, Vec<u8>, bool)> = doc
        .objects
        .par_iter()
        .filter_map(|(id, obj)| {
            let Object::Stream(s) = obj else { return None };
            if skip.contains(id) || is_special(s) || s.dict.has(b"F") || cancel.load(Ordering::Relaxed) {
                return None;
            }
            if !s.dict.has(b"Filter") {
                if s.content.len() < 64 {
                    return None;
                }
                let z = zlib(&s.content, level_for(s.content.len()));
                return (z.len() + 24 < s.content.len()).then_some((*id, z, true));
            }
            let f = s.filters().ok()?;
            if f.len() != 1 || f[0] != b"FlateDecode" {
                return None;
            }
            // 예측기(DecodeParms)는 압축을 푼 뒤의 바이트에 적용되므로, 그 바이트만 같으면 그대로 맞는다
            let raw = inflate(&s.content)?;
            let z = zlib(&raw, level_for(raw.len()));
            (z.len() < s.content.len()).then_some((*id, z, false))
        })
        .collect();
    for (id, z, add_filter) in work {
        if let Ok(Object::Stream(s)) = doc.get_object_mut(id) {
            if add_filter {
                s.dict.set("Filter", "FlateDecode");
            }
            s.set_content(z);
        }
    }
}

fn is_signed(doc: &Document) -> bool {
    doc.objects.values().any(|o| {
        let Object::Dictionary(d) = o else { return false };
        d.has_type(b"Sig") || (matches!(d.get(b"FT").and_then(Object::as_name), Ok(b"Sig")) && d.has(b"V"))
    })
}

/// 문서 정보(XMP)에 PDF/A-1이라고 적혀 있는가.
fn is_pdfa1(doc: &Document) -> bool {
    let meta = doc.catalog().ok().and_then(|c| c.get(b"Metadata").ok()).and_then(|m| resolve(doc, m).as_stream().ok()).and_then(|s| s.get_plain_content().ok());
    let Some(xml) = meta else { return false };
    let has = |needle: &[u8]| xml.windows(needle.len()).any(|w| w == needle);
    has(b"pdfaid:part>1<") || has(b"pdfaid:part=\"1\"") || has(b"pdfaid:part='1'")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 사진처럼 보이는 그림: 부드러운 색 변화 + 잔 무늬 + 잡음.
    fn photo(w: u32, h: u32) -> image::RgbImage {
        let mut seed = 0x2545F4914F6CDD1Du64;
        image::RgbImage::from_fn(w, h, |x, y| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let noise = (seed & 15) as f32 - 7.5;
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let wave = ((fx * 40.0).sin() + (fy * 31.0).cos()) * 18.0;
            let c = |v: f32| (v + wave + noise).clamp(0.0, 255.0) as u8;
            image::Rgb([c(60.0 + 170.0 * fx), c(200.0 - 120.0 * fy), c(90.0 + 100.0 * fx * fy)])
        })
    }

    /// 화면 갈무리처럼 보이는 그림: 몇 가지 색의 넓은 면과 가는 선.
    fn screenshot(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| {
            if y % 24 == 0 || x % 97 == 0 {
                image::Rgb([40, 40, 48])
            } else if (x / 120 + y / 72) % 3 == 0 {
                image::Rgb([236, 240, 247])
            } else {
                image::Rgb([255, 255, 255])
            }
        })
    }

    fn image_dict(w: u32, h: u32, cs: &str) -> Dictionary {
        dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64, "ColorSpace" => cs, "BitsPerComponent" => 8 }
    }

    fn flate_image(doc: &mut Document, img: &image::RgbImage) -> ObjectId {
        let mut s = Stream::new(image_dict(img.width(), img.height(), "DeviceRGB"), img.as_raw().clone());
        s.compress().unwrap();
        doc.add_object(s)
    }

    fn jpeg_image(doc: &mut Document, img: &image::RgbImage, quality: u8) -> ObjectId {
        let mut buf = vec![];
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality).encode_image(img).unwrap();
        let mut d = image_dict(img.width(), img.height(), "DeviceRGB");
        d.set("Filter", "DCTDecode");
        doc.add_object(Stream::new(d, buf).with_compression(false))
    }

    /// 한 쪽에 내용 하나씩. `pages`는 (내용 스트림, XObject 자원) 목록.
    fn build(doc: &mut Document, pages: Vec<(String, Dictionary)>) {
        let pages_id = doc.new_object_id();
        let mut kids = vec![];
        for (content, xobjects) in pages {
            let c = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            let page = dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => c,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "XObject" => xobjects },
            };
            kids.push(Object::Reference(doc.add_object(page)));
        }
        let count = kids.len() as i64;
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
    }

    fn bytes(doc: &mut Document) -> Vec<u8> {
        let mut b = vec![];
        doc.save_to(&mut b).unwrap();
        b
    }

    fn run(doc: &mut Document, o: &Options) -> (Document, Report) {
        let src = bytes(doc);
        let (out, rep) = shrink(Document::load_mem(&src).unwrap(), src.len() as u64, o, &Progress::default()).unwrap();
        (Document::load_mem(&out.expect("작아져야 한다")).unwrap(), rep)
    }

    /// 쪽 `page`에 그려지는 이미지들(이름순).
    fn page_images(doc: &Document, page: u32) -> Vec<&Stream> {
        let id = doc.get_pages()[&page];
        let res = doc.get_dictionary(id).unwrap().get(b"Resources").unwrap();
        let res = resolve(doc, res).as_dict().unwrap();
        let x = resolve(doc, res.get(b"XObject").unwrap()).as_dict().unwrap();
        let mut names: Vec<_> = x.iter().collect();
        names.sort_by(|a, b| a.0.cmp(b.0));
        names.into_iter().filter_map(|(_, r)| resolve(doc, r).as_stream().ok()).collect()
    }

    fn dims(s: &Stream) -> (i64, i64) {
        (s.dict.get(b"Width").unwrap().as_i64().unwrap(), s.dict.get(b"Height").unwrap().as_i64().unwrap())
    }

    fn filter(s: &Stream) -> String {
        String::from_utf8_lossy(s.filters().unwrap()[0]).into_owned()
    }

    #[test]
    fn oversampled_photos_are_downsampled_and_become_jpeg() {
        let mut doc = Document::with_version("1.4");
        let img = photo(1200, 900);
        let a = flate_image(&mut doc, &img); // 무손실로 들어 있는 사진
        let b = jpeg_image(&mut doc, &img, 95); // 고화질 JPEG
        // 둘 다 4×3인치(288×216pt)에 그린다 → 300DPI
        build(
            &mut doc,
            vec![
                ("q 288 0 0 216 50 400 cm /Im0 Do Q".into(), dictionary! { "Im0" => a }),
                ("q 288 0 0 216 50 400 cm /Im0 Do Q".into(), dictionary! { "Im0" => b }),
            ],
        );
        let (out, rep) = run(&mut doc, &Options::NORMAL);
        assert_eq!((rep.images, rep.images_changed), (2, 2));
        assert!(rep.after * 5 < rep.before, "{} → {}", rep.before, rep.after);
        assert_eq!(out.get_pages().len(), 2);
        for page in 1..=2 {
            let s = page_images(&out, page)[0];
            assert_eq!(dims(s), (600, 450), "150DPI × 4×3인치");
            assert_eq!(filter(s), "DCTDecode");
            let back = image::load_from_memory(&s.content).unwrap();
            assert_eq!((back.width(), back.height()), (600, 450));
        }
        // 인쇄용(300DPI)이면 해상도는 그대로 두고 압축만 다시 한다
        let (out, _) = run(&mut doc, &Options::PRINT);
        assert_eq!(dims(page_images(&out, 1)[0]), (1200, 900));
    }

    #[test]
    fn screenshots_stay_lossless_and_identical() {
        let mut doc = Document::with_version("1.4");
        let img = screenshot(800, 600);
        // 압축 없이 들어 있는 화면 갈무리를 원래 크기(96DPI)대로 그린다
        let id = doc.add_object(Stream::new(image_dict(800, 600, "DeviceRGB"), img.as_raw().clone()));
        build(&mut doc, vec![("q 600 0 0 450 6 300 cm /Im0 Do Q".into(), dictionary! { "Im0" => id })]);
        let (out, rep) = run(&mut doc, &Options::NORMAL);
        assert_eq!(rep.images_changed, 1);
        let s = page_images(&out, 1)[0];
        assert_eq!(filter(s), "FlateDecode", "글자·도표 화면은 JPEG으로 바꾸지 않는다");
        assert_eq!(dims(s), (800, 600));
        assert_eq!(&s.decompressed_content().unwrap(), img.as_raw(), "픽셀이 그대로여야 한다");
    }

    #[test]
    fn png_filter_is_what_pdf_readers_expect() {
        let img = photo(97, 41);
        for (px, n) in [(img.as_raw().clone(), 3usize), (image::DynamicImage::ImageRgb8(img.clone()).to_luma8().into_raw(), 1)] {
            let z = zlib(&png_filter(&px, 97, n), 9);
            let mut d = dictionary! { "Filter" => "FlateDecode" };
            d.set("DecodeParms", dictionary! { "Predictor" => 15, "Colors" => n as i64, "BitsPerComponent" => 8, "Columns" => 97 });
            assert_eq!(Stream::new(d, z).decompressed_content().unwrap(), px);
        }
    }

    #[test]
    fn size_on_page_follows_matrices_and_forms() {
        let mut doc = Document::with_version("1.4");
        let img = photo(1000, 1000);
        let a = jpeg_image(&mut doc, &img, 95);
        // 폼 안에서 100×100으로 그리고, 폼 자체 행렬이 2배, 페이지에서 다시 1.5배 → 300pt
        let form = Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Matrix" => vec![2.into(), 0.into(), 0.into(), 2.into(), 0.into(), 0.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => a } },
            },
            b"q 100 0 0 100 0 0 cm /Im0 Do Q".to_vec(),
        );
        let form = doc.add_object(form);
        // 같은 폼을 작게도 한 번 그린다 → 큰 쪽이 기준
        build(&mut doc, vec![("q 0.2 0 0 0.2 0 0 cm /Fm0 Do Q q 1.5 0 0 1.5 20 20 cm /Fm0 Do Q".into(), dictionary! { "Fm0" => form })]);
        let u = usage(&doc);
        assert!(u.complete);
        let (w, h) = u.images[&a];
        assert!((w - 300.0).abs() < 1e-6 && (h - 300.0).abs() < 1e-6, "{w}×{h}");
        // 300pt = 4.17인치 → 150DPI면 625px
        assert_eq!(target_size(1000, 1000, (w, h), 150), (625, 625));
        // 조금 넘는 정도면 그대로
        assert_eq!(target_size(700, 700, (w, h), 150), (700, 700));
        // 90° 돌려 그려도 길이는 같다
        assert_eq!(mul(&[0.0, 1.0, -1.0, 0.0, 0.0, 0.0], &[3.0, 0.0, 0.0, 3.0, 0.0, 0.0]), [0.0, 3.0, -3.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn images_used_in_places_we_did_not_follow_are_left_alone() {
        let mut doc = Document::with_version("1.4");
        let img = photo(1200, 900);
        let a = jpeg_image(&mut doc, &img, 95);
        let before = stream(&doc, a).unwrap().content.clone();
        // 페이지에는 작게 그리지만, 다른 객체(여기서는 무늬 자원 흉내)도 이 이미지를 가리킨다
        let other = doc.add_object(dictionary! { "Type" => "Pattern", "Resources" => dictionary! { "XObject" => dictionary! { "P0" => a } } });
        build(&mut doc, vec![("q 72 0 0 54 50 400 cm /Im0 Do Q".into(), dictionary! { "Im0" => a })]);
        let root = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        doc.get_dictionary_mut(root).unwrap().set("Keep", other);
        assert!(usage(&doc).images.is_empty());
        let src = bytes(&mut doc);
        let (out, rep) = shrink(Document::load_mem(&src).unwrap(), src.len() as u64, &Options::SCREEN, &Progress::default()).unwrap();
        assert_eq!((rep.images, rep.images_changed), (0, 0));
        if let Some(out) = out {
            let out = Document::load_mem(&out).unwrap();
            assert_eq!(page_images(&out, 1)[0].content, before, "JPEG 바이트가 그대로여야 한다");
        }
    }

    #[test]
    fn lossless_mode_changes_no_pixel() {
        let mut doc = Document::with_version("1.4");
        let img = photo(640, 480);
        let a = doc.add_object(Stream::new(image_dict(640, 480, "DeviceRGB"), img.as_raw().clone()));
        let b = jpeg_image(&mut doc, &img, 90);
        let jpeg_before = stream(&doc, b).unwrap().content.clone();
        build(&mut doc, vec![("q 72 0 0 54 0 0 cm /A Do Q q 72 0 0 54 100 0 cm /B Do Q".into(), dictionary! { "A" => a, "B" => b })]);
        let (out, rep) = run(&mut doc, &Options::LOSSLESS);
        assert_eq!((rep.images, rep.images_changed), (1, 1), "JPEG은 대상이 아니다");
        let imgs = page_images(&out, 1);
        assert_eq!(dims(imgs[0]), (640, 480));
        assert_eq!(&imgs[0].decompressed_content().unwrap(), img.as_raw());
        assert_eq!(imgs[1].content, jpeg_before);
    }

    #[test]
    fn duplicates_merge_and_masks_stay_lossless() {
        let mut doc = Document::with_version("1.4");
        let img = photo(900, 600);
        // 왼쪽 절반은 불투명, 오른쪽은 자글자글한 반투명(압축이 잘 안 되어 다시 만들 값어치가 있는 마스크)
        let mut seed = 99u32;
        let alpha: Vec<u8> = (0..900 * 600)
            .map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if (i % 900) < 450 { 255 } else { 30 + (seed >> 27) as u8 }
            })
            .collect();
        let mut pages = vec![];
        for _ in 0..3 {
            // 같은 사진과 같은 마스크가 쪽마다 따로 들어 있다(여러 PDF를 이어 붙였을 때처럼)
            let mut m = Stream::new(image_dict(900, 600, "DeviceGray"), alpha.clone());
            m.compress().unwrap();
            let m = doc.add_object(m);
            let a = jpeg_image(&mut doc, &img, 95);
            doc.get_object_mut(a).unwrap().as_stream_mut().unwrap().dict.set("SMask", m);
            pages.push(("q 216 0 0 144 50 400 cm /Im0 Do Q".to_string(), dictionary! { "Im0" => a }));
        }
        build(&mut doc, pages);
        let (out, rep) = run(&mut doc, &Options::NORMAL);
        assert_eq!(rep.merged, 4, "마스크 2개 + 사진 2개가 합쳐진다");
        let first = page_images(&out, 1)[0];
        assert_eq!(dims(first), (450, 300));
        let mask = resolve(&out, first.dict.get(b"SMask").unwrap()).as_stream().unwrap();
        assert_eq!(filter(mask), "FlateDecode");
        assert_eq!(dims(mask), (450, 300));
        let px = mask.decompressed_content().unwrap();
        assert_eq!(px.len(), 450 * 300);
        assert_eq!(px[10], 255, "불투명한 곳은 그대로 불투명");
        assert!((30..=62).contains(&px[440]), "{}", px[440]);
        // 세 쪽이 같은 객체를 함께 쓴다
        let id = |page| out.get_dictionary(out.get_pages()[&page]).unwrap().get(b"Resources").unwrap().as_dict().unwrap().get(b"XObject").unwrap().as_dict().unwrap().get(b"Im0").unwrap().as_reference().unwrap();
        assert_eq!(id(1), id(2));
        assert_eq!(id(2), id(3));
    }

    #[test]
    fn unusual_images_are_not_candidates() {
        let mut doc = Document::with_version("1.4");
        let img = photo(600, 400);
        let cmyk = doc.add_object(Stream::new(image_dict(300, 200, "DeviceCMYK"), vec![90u8; 300 * 200 * 4]));
        let keyed = jpeg_image(&mut doc, &img, 95);
        doc.get_object_mut(keyed).unwrap().as_stream_mut().unwrap().dict.set("Mask", vec![Object::Integer(250), 255.into(), 250.into(), 255.into(), 250.into(), 255.into()]);
        let inverted = jpeg_image(&mut doc, &img, 95);
        doc.get_object_mut(inverted).unwrap().as_stream_mut().unwrap().dict.set("Decode", vec![Object::Integer(1), 0.into(), 1.into(), 0.into(), 1.into(), 0.into()]);
        let ok = jpeg_image(&mut doc, &img, 95);
        build(
            &mut doc,
            vec![(
                "q 72 0 0 48 0 0 cm /A Do Q q 72 0 0 48 100 0 cm /B Do Q q 72 0 0 48 200 0 cm /C Do Q q 72 0 0 48 300 0 cm /D Do Q".into(),
                dictionary! { "A" => cmyk, "B" => keyed, "C" => inverted, "D" => ok },
            )],
        );
        let jobs = plan(&doc, &Options::NORMAL);
        assert_eq!(jobs.iter().map(|j| j.id).collect::<Vec<_>>(), vec![ok]);
        assert_eq!(jobs[0].target, (150, 100));
    }

    #[test]
    fn jpeg_header_details() {
        let mut buf = vec![];
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 80).encode_image(&photo(33, 21)).unwrap();
        let i = jpeg_info(&buf).unwrap();
        assert_eq!((i.comps, i.w, i.h, i.bits, i.adobe_transform, i.rgb_ids), (3, 33, 21, 8, None, false));
        // Adobe 표시(변환 0 = RGB 그대로)를 SOI 바로 뒤에 끼워 넣으면 알아본다
        let mut adobe = buf[..2].to_vec();
        adobe.extend([0xFF, 0xEE, 0x00, 0x0E]);
        adobe.extend(b"Adobe");
        adobe.extend([0, 100, 0, 0, 0, 0, 0]);
        adobe.extend(&buf[2..]);
        assert_eq!(jpeg_info(&adobe).unwrap().adobe_transform, Some(0));
        assert!(jpeg_info(b"not a jpeg").is_none());
    }

    #[test]
    fn cancel_and_nothing_to_gain() {
        let mut doc = Document::with_version("1.4");
        build(&mut doc, vec![("0 0 m 100 100 l S".into(), dictionary! {})]);
        let src = bytes(&mut doc);
        // 이미 더 줄일 것이 없는 아주 작은 문서
        let (out, rep) = shrink(Document::load_mem(&src).unwrap(), 10, &Options::NORMAL, &Progress::default()).unwrap();
        assert!(out.is_none());
        assert_eq!(rep.after, rep.before);
        let p = Progress::default();
        p.cancel.store(true, Ordering::Relaxed);
        assert!(shrink(Document::load_mem(&src).unwrap(), src.len() as u64, &Options::NORMAL, &p).is_err());
    }
}
