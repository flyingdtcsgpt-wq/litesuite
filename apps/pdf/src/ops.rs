//! PDF 페이지 조작(순수 Rust, 엔진 불필요).
//!
//! 병합·분할·추출·삭제·회전·순서 변경은 모두 "원본들에서 어떤 페이지를 어떤 회전으로
//! 어떤 순서로 고를지"([`Pick`] 목록)로 표현되고, [`compose`] 하나가 새 문서를 만든다.

use anyhow::{anyhow, bail, Context, Result};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use crate::annot::{self, Annot, PageGeom};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    /// sources 인덱스
    pub src: usize,
    /// 1부터 시작하는 페이지 번호
    pub page: u32,
    /// 추가 회전(90의 배수, 시계 방향)
    pub rotate: i64,
    /// 이 페이지 자리의 고유 번호. 순서를 바꾸거나 지워도 주석이 따라다닌다.
    pub uid: u32,
}

impl Pick {
    pub fn new(src: usize, page: u32, rotate: i64) -> Pick {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        Pick { src, page, rotate, uid: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) }
    }
}

/// 비밀번호 필요/오류 구분용.
#[derive(Debug)]
pub struct NeedPassword;
impl std::fmt::Display for NeedPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "암호로 보호된 PDF입니다")
    }
}
impl std::error::Error for NeedPassword {}

pub fn load_bytes(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    let r = match password {
        Some(p) => Document::load_mem_with_options(bytes, lopdf::LoadOptions::with_password(p)),
        None => Document::load_mem(bytes),
    };
    match r {
        // 열기 암호가 걸린 파일을 암호 없이 읽으면 오류가 아니라 "아직 잠긴" 문서(0쪽)가 나온다
        Ok(d) if d.is_encrypted() => Err(NeedPassword.into()),
        Ok(d) => Ok(d),
        Err(lopdf::Error::InvalidPassword) | Err(lopdf::Error::Decryption(_)) => Err(NeedPassword.into()),
        Err(e) => Err(anyhow!("PDF를 읽을 수 없습니다: {e}")),
    }
}

pub fn load(path: &Path, password: Option<&str>) -> Result<Document> {
    let bytes = std::fs::read(path).with_context(|| format!("읽기 실패: {}", path.display()))?;
    load_bytes(&bytes, password)
}

pub fn page_count(doc: &Document) -> u32 {
    doc.get_pages().len() as u32
}

/// 페이지 사전에서 상속 가능한 속성(Resources/MediaBox/CropBox/Rotate)을 부모에서 끌어온다.
fn flatten_inherited(doc: &Document, page_id: ObjectId) -> Result<Dictionary> {
    let mut dict = doc.get_dictionary(page_id)?.clone();
    let mut parent = dict.get(b"Parent").and_then(Object::as_reference).ok();
    let mut guard = 0;
    while let Some(pid) = parent {
        guard += 1;
        if guard > 64 {
            break;
        }
        let Ok(pd) = doc.get_dictionary(pid) else { break };
        for key in [&b"Resources"[..], b"MediaBox", b"CropBox", b"Rotate"] {
            if !dict.has(key) {
                if let Ok(v) = pd.get(key) {
                    dict.set(key.to_vec(), v.clone());
                }
            }
        }
        parent = pd.get(b"Parent").and_then(Object::as_reference).ok();
    }
    if !dict.has(b"MediaBox") {
        dict.set("MediaBox", vec![0.into(), 0.into(), 595.into(), 842.into()]);
    }
    Ok(dict)
}

fn num(o: &Object) -> Option<f32> {
    match o {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r as f32),
        _ => None,
    }
}

fn rect_of(dict: &Dictionary, key: &[u8]) -> Option<[f32; 4]> {
    let a = dict.get(key).ok()?.as_array().ok()?;
    if a.len() != 4 {
        return None;
    }
    let v: Vec<f32> = a.iter().filter_map(num).collect();
    (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
}

/// 상속을 풀어 둔 페이지 사전에서 보이는 상자와 전체 회전을 얻는다.
fn geom_of(dict: &Dictionary, extra_rot: i64) -> PageGeom {
    let media = rect_of(dict, b"MediaBox").unwrap_or([0.0, 0.0, 595.0, 842.0]);
    let r = match rect_of(dict, b"CropBox") {
        // CropBox는 MediaBox 안으로 자른다
        Some(c) => [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])],
        None => media,
    };
    let r = if r[2] - r[0] < 1.0 || r[3] - r[1] < 1.0 { media } else { r };
    let base = dict.get(b"Rotate").ok().and_then(num).unwrap_or(0.0) as i64;
    PageGeom { x0: r[0], y0: r[1], x1: r[2], y1: r[3], rot: (base + extra_rot).rem_euclid(360) / 90 * 90 }
}

/// 원본 문서 `page`(1부터)쪽의 모양. 추가 회전 `extra_rot` 포함.
pub fn page_geom(doc: &Document, page: u32, extra_rot: i64) -> Option<PageGeom> {
    let id = *doc.get_pages().get(&page)?;
    Some(geom_of(&flatten_inherited(doc, id).ok()?, extra_rot))
}

/// 고른 페이지들로 새 문서를 만든다.
pub fn compose(sources: &[&Document], picks: &[Pick]) -> Result<Document> {
    compose_annotated(sources, picks, &HashMap::new(), false)
}

/// 주석까지 넣어 새 문서를 만든다. `annots`는 [`Pick::uid`]별 주석.
pub fn compose_annotated(sources: &[&Document], picks: &[Pick], annots: &HashMap<u32, Vec<Annot>>, flatten: bool) -> Result<Document> {
    if picks.is_empty() {
        bail!("남는 페이지가 없습니다");
    }
    let mut out = Document::with_version("1.7");
    let pages_id = out.new_object_id();
    let mut page_dicts: Vec<BTreeMap<u32, Dictionary>> = vec![BTreeMap::new(); sources.len()];

    for (i, src) in sources.iter().enumerate() {
        if !picks.iter().any(|p| p.src == i) {
            continue;
        }
        let mut doc = (*src).clone();
        doc.renumber_objects_with(out.max_id + 1);
        for (no, id) in doc.get_pages() {
            page_dicts[i].insert(no, flatten_inherited(&doc, id)?);
        }
        out.max_id = doc.max_id;
        out.objects.extend(doc.objects);
    }

    let mut kids = vec![];
    for p in picks {
        let mut d = page_dicts
            .get(p.src)
            .and_then(|m| m.get(&p.page))
            .cloned()
            .ok_or_else(|| anyhow!("{}번 페이지가 없습니다", p.page))?;
        let base = d.get(b"Rotate").ok().and_then(num).unwrap_or(0.0) as i64;
        if let Some(list) = annots.get(&p.uid).filter(|l| !l.is_empty()) {
            let g = geom_of(&d, p.rotate);
            annot::apply(&mut out, &mut d, list, &g, flatten)?;
        }
        d.set("Parent", pages_id);
        d.set("Rotate", (base + p.rotate).rem_euclid(360));
        // 주석이 옛 페이지를 가리키면 옛 트리 전체가 남으므로 /P 연결을 끊는다
        if let Ok(Object::Array(annots)) = d.get(b"Annots").cloned() {
            for a in annots {
                if let Ok(id) = a.as_reference() {
                    if let Ok(Object::Dictionary(ad)) = out.get_object_mut(id) {
                        ad.remove(b"P");
                    }
                }
            }
        }
        kids.push(Object::Reference(out.add_object(d)));
    }
    let count = kids.len() as i64;
    out.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }));
    let catalog = out.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    out.trailer.set("Root", catalog);
    out.prune_objects();
    // 같은 서식으로 만든 PDF 여러 개를 이어 붙이면 글꼴·로고·색 프로필이 파일마다 따로 들어온다.
    // 내용이 같은 것은 하나만 남긴다(같은 파일을 세 번 붙인 표본이 4.2MB → 1.4MB).
    if sources.len() > 1 {
        crate::shrink::dedup_streams(&mut out);
    }
    out.renumber_objects();
    out.compress();
    Ok(out)
}

pub fn save(doc: &mut Document, path: &Path) -> Result<()> {
    let tmp = suite_core::fsutil::tmp_sibling(path);
    doc.save(&tmp).with_context(|| format!("저장 실패: {}", path.display()))?;
    suite_core::fsutil::replace_file(&tmp, path)
}

/// "1-3, 5, 8-" 같은 범위 → 페이지 번호 목록(1부터). "-"로 끝나면 마지막까지.
pub fn parse_ranges(spec: &str, total: u32) -> Result<Vec<u32>> {
    let mut out = vec![];
    for part in spec.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => {
                let a = if a.is_empty() { 1 } else { a.parse::<u32>()? };
                let b = if b.is_empty() { total } else { b.parse::<u32>()? };
                (a, b)
            }
            None => {
                let n = part.parse::<u32>().with_context(|| format!("잘못된 범위: {part}"))?;
                (n, n)
            }
        };
        if a == 0 || b == 0 || a > total || b > total {
            bail!("페이지 범위를 벗어났습니다: {part} (전체 {total}쪽)");
        }
        if a <= b { out.extend(a..=b) } else { out.extend((b..=a).rev()) }
    }
    if out.is_empty() {
        bail!("페이지 범위가 비었습니다");
    }
    Ok(out)
}

pub fn all_picks(src: usize, total: u32) -> Vec<Pick> {
    (1..=total).map(|page| Pick::new(src, page, 0)).collect()
}

// ───────────────────── 이미지 → PDF ─────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PageSize {
    /// A4, 이미지 방향에 맞춰 세로/가로
    A4,
    /// 이미지 크기 그대로(96 DPI 기준)
    Image,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ImgOptions {
    pub page: PageSize,
    pub margin_mm: f32,
}

impl Default for ImgOptions {
    fn default() -> Self {
        ImgOptions { page: PageSize::A4, margin_mm: 10.0 }
    }
}

/// JPEG SOF 마커에서 색 성분 수(1=흑백, 3=RGB, 4=CMYK).
fn jpeg_components(bytes: &[u8]) -> Option<u8> {
    let mut i = 2;
    while i + 9 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            return bytes.get(i + 9).copied();
        }
        i += 2 + len;
    }
    None
}

/// 이미지 XObject 만들기. JPEG(정방향, RGB/흑백)은 재압축 없이 그대로 넣는다.
fn image_xobject(doc: &mut Document, path: &Path) -> Result<(ObjectId, u32, u32)> {
    use image::ImageDecoder;
    let bytes = std::fs::read(path)?;
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()?;
    let fmt = reader.format();
    let mut dec = reader.into_decoder().with_context(|| format!("이미지를 읽을 수 없습니다: {}", path.display()))?;
    let orientation = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let (w, h) = dec.dimensions();

    if fmt == Some(image::ImageFormat::Jpeg) && orientation == image::metadata::Orientation::NoTransforms {
        if let Some(n @ (1 | 3)) = jpeg_components(&bytes) {
            let cs = if n == 1 { "DeviceGray" } else { "DeviceRGB" };
            let dict = dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
                "ColorSpace" => cs, "BitsPerComponent" => 8, "Filter" => "DCTDecode",
            };
            return Ok((doc.add_object(Stream::new(dict, bytes.clone()).with_compression(false)), w, h));
        }
    }

    let mut img = image::DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    let (w, h) = (img.width(), img.height());
    let mut dict = dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
        "BitsPerComponent" => 8,
    };
    let data = if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        let alpha: Vec<u8> = rgba.pixels().map(|p| p.0[3]).collect();
        if alpha.iter().any(|&a| a != 255) {
            let mut sm = Stream::new(
                dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8 },
                alpha,
            );
            sm.compress()?;
            dict.set("SMask", doc.add_object(sm));
        }
        dict.set("ColorSpace", "DeviceRGB");
        image::DynamicImage::ImageRgba8(rgba).to_rgb8().into_raw()
    } else if matches!(img.color(), image::ColorType::L8 | image::ColorType::L16) {
        dict.set("ColorSpace", "DeviceGray");
        img.to_luma8().into_raw()
    } else {
        dict.set("ColorSpace", "DeviceRGB");
        img.to_rgb8().into_raw()
    };
    let mut s = Stream::new(dict, data);
    s.compress()?;
    Ok((doc.add_object(s), w, h))
}

pub fn images_to_pdf(images: &[PathBuf], opts: &ImgOptions) -> Result<Document> {
    if images.is_empty() {
        bail!("이미지가 없습니다");
    }
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut kids = vec![];
    for path in images {
        let (img_id, w, h) = image_xobject(&mut doc, path)?;
        let (iw, ih) = (w as f32 * 0.75, h as f32 * 0.75); // 96 DPI → pt
        let (pw, ph, margin) = match opts.page {
            PageSize::Image => (iw, ih, 0.0),
            PageSize::A4 => {
                let (a, b) = (595.28, 841.89);
                let (pw, ph) = if w > h { (b, a) } else { (a, b) };
                (pw, ph, opts.margin_mm * 72.0 / 25.4)
            }
        };
        let s = ((pw - 2.0 * margin) / iw).min((ph - 2.0 * margin) / ih).min(if opts.page == PageSize::Image { 1.0 } else { f32::MAX });
        let (dw, dh) = (iw * s, ih * s);
        let (x, y) = ((pw - dw) / 2.0, (ph - dh) / 2.0);
        let content = format!("q {dw:.3} 0 0 {dh:.3} {x:.3} {y:.3} cm /Im0 Do Q");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page = dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(pw as f64), Object::Real(ph as f64)],
            "Contents" => content_id,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
        };
        kids.push(Object::Reference(doc.add_object(page)));
    }
    let count = kids.len() as i64;
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    Ok(doc)
}

pub fn to_bytes(doc: &mut Document) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    doc.save_to(&mut buf)?;
    Ok(buf)
}

// ───────────────────── 이미지 추출 ─────────────────────

/// 페이지에 들어 있는 이미지를 꺼낸다. JPEG은 원본 그대로, 8비트 RGB/흑백은 PNG로.
pub fn extract_images(doc: &Document, out_dir: &Path, stem: &str) -> Result<(usize, usize)> {
    std::fs::create_dir_all(out_dir)?;
    let (mut saved, mut skipped) = (0, 0);
    let mut seen = std::collections::HashSet::new();
    for (no, page_id) in doc.get_pages() {
        let Ok(images) = doc.get_page_images(page_id) else { continue };
        for (k, img) in images.into_iter().enumerate() {
            if !seen.insert(img.id) {
                continue;
            }
            let filters = img.filters.clone().unwrap_or_default();
            let base = out_dir.join(format!("{stem}_p{no:03}_{k}"));
            if filters.iter().any(|f| f == "DCTDecode") {
                std::fs::write(suite_core::fsutil::unique_path(&base.with_extension("jpg")), img.content)?;
                saved += 1;
                continue;
            }
            let raw = match doc.get_object(img.id).and_then(Object::as_stream) {
                Ok(s) => s.decompressed_content().unwrap_or_else(|_| s.content.clone()),
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let (w, h) = (img.width as u32, img.height as u32);
            let cs = img.color_space.clone().unwrap_or_default();
            let ok = match (cs.as_str(), img.bits_per_component) {
                ("DeviceRGB", Some(8)) if raw.len() >= (w * h * 3) as usize => image::RgbImage::from_raw(w, h, raw[..(w * h * 3) as usize].to_vec())
                    .map(|i| i.save(suite_core::fsutil::unique_path(&base.with_extension("png"))).is_ok()),
                ("DeviceGray", Some(8)) if raw.len() >= (w * h) as usize => image::GrayImage::from_raw(w, h, raw[..(w * h) as usize].to_vec())
                    .map(|i| i.save(suite_core::fsutil::unique_path(&base.with_extension("png"))).is_ok()),
                _ => None,
            };
            if ok == Some(true) { saved += 1 } else { skipped += 1 }
        }
    }
    Ok((saved, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("litepdf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_imgs(dir: &Path) -> Vec<PathBuf> {
        let a = dir.join("a.png");
        image::RgbaImage::from_pixel(200, 100, image::Rgba([255, 0, 0, 128])).save(&a).unwrap();
        let b = dir.join("b.jpg");
        image::RgbImage::from_pixel(100, 300, image::Rgb([0, 0, 255])).save(&b).unwrap();
        let c = dir.join("c.png");
        image::GrayImage::from_pixel(50, 50, image::Luma([90])).save(&c).unwrap();
        vec![a, b, c]
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_ranges("1-3, 5", 10).unwrap(), vec![1, 2, 3, 5]);
        assert_eq!(parse_ranges("8-", 10).unwrap(), vec![8, 9, 10]);
        assert_eq!(parse_ranges("3-1", 10).unwrap(), vec![3, 2, 1]);
        assert!(parse_ranges("11", 10).is_err());
    }

    /// qpdf로 만든 표본: 열기 암호 "user", 권한 암호 "owner".
    #[test]
    fn locked_files_ask_for_the_password() {
        for (name, bytes) in [
            ("AES-256", &include_bytes!("../tests/fixtures/locked_aes256.pdf")[..]),
            ("RC4-128", &include_bytes!("../tests/fixtures/locked_rc4.pdf")[..]),
        ] {
            // 암호 없이: 0쪽짜리 문서가 아니라 "암호 필요"여야 한다
            let e = load_bytes(bytes, None).unwrap_err();
            assert!(e.downcast_ref::<NeedPassword>().is_some(), "{name}: {e:#}");
            let e = load_bytes(bytes, Some("wrong")).unwrap_err();
            assert!(e.downcast_ref::<NeedPassword>().is_some(), "{name}: {e:#}");
            for pw in ["user", "owner"] {
                let d = load_bytes(bytes, Some(pw)).unwrap_or_else(|e| panic!("{name} {pw}: {e:#}"));
                assert_eq!(page_count(&d), 2, "{name} {pw}");
            }
        }
        // 열기 암호가 없는 문서(인쇄·복사 제한만 있는 것)는 그냥 열린다
        let d = load_bytes(include_bytes!("../tests/fixtures/owner_only.pdf"), None).unwrap();
        assert_eq!(page_count(&d), 2);
        assert!(d.was_encrypted());
    }

    #[test]
    fn images_merge_split_rotate() {
        let dir = tmp("ops");
        let imgs = make_imgs(&dir);
        let mut a = images_to_pdf(&imgs, &ImgOptions::default()).unwrap();
        let a_path = dir.join("a.pdf");
        save(&mut a, &a_path).unwrap();
        let a = load(&a_path, None).unwrap();
        assert_eq!(page_count(&a), 3);

        let mut b = images_to_pdf(&imgs[..1], &ImgOptions { page: PageSize::Image, margin_mm: 0.0 }).unwrap();
        let b = load_bytes(&to_bytes(&mut b).unwrap(), None).unwrap();

        // 병합: a 전체 + b 1쪽(90° 회전) → 4쪽
        let mut picks = all_picks(0, 3);
        picks.push(Pick::new(1, 1, 90));
        let mut m = compose(&[&a, &b], &picks).unwrap();
        let m_path = dir.join("merged.pdf");
        save(&mut m, &m_path).unwrap();
        let m = load(&m_path, None).unwrap();
        assert_eq!(page_count(&m), 4);
        let last = m.get_pages()[&4];
        assert_eq!(m.get_dictionary(last).unwrap().get(b"Rotate").unwrap().as_i64().unwrap(), 90);

        // 순서 변경 + 삭제: 3,1
        let picks: Vec<Pick> = parse_ranges("3,1", 4).unwrap().into_iter().map(|page| Pick::new(0, page, 0)).collect();
        let r = compose(&[&m], &picks).unwrap();
        assert_eq!(page_count(&r), 2);

        // 이미지 추출: JPEG 1개(원본), PNG 2개
        let (saved, skipped) = extract_images(&a, &dir.join("out"), "a").unwrap();
        assert_eq!((saved, skipped), (3, 0));
        assert!(dir.join("out").read_dir().unwrap().any(|e| e.unwrap().path().extension().unwrap() == "jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
