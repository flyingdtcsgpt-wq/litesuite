//! 일러스트레이터 파일(.ai).
//!
//! 요즘 AI 파일은 속이 PDF다("PDF 호환 파일 만들기"로 저장한 것, 기본값). 그래서 공용 엔진 PDFium으로 첫 대지를
//! 그린다. 벡터라 원하는 크기로 선명하게 그릴 수 있다. 엔진이 없으면 파일 속 작은 미리보기(XMP)를 보여 준다.
//! PDF 호환 없이 저장했거나 아주 옛 형식(PostScript)인 파일은 그릴 수 없다.

use anyhow::{anyhow, bail, Context, Result};
use image::DynamicImage;
use pdfium_render::prelude::*;
use std::sync::OnceLock;

static PDFIUM: OnceLock<Result<&'static Pdfium, String>> = OnceLock::new();

fn engine() -> Result<&'static Pdfium> {
    PDFIUM
        .get_or_init(|| {
            let path = suite_core::engines::PDFIUM.locate().ok_or_else(|| "PDFium 엔진이 설치되어 있지 않습니다".to_string())?;
            let bindings = Pdfium::bind_to_library(&path).map_err(|e| format!("PDFium을 불러올 수 없습니다: {e}"))?;
            Ok(&*Box::leak(Box::new(Pdfium::new(bindings))))
        })
        .clone()
        .map_err(|e| anyhow!(e))
}

pub struct Drawn {
    pub image: DynamicImage,
    /// "원본 크기"로 삼는 크기(300dpi로 그렸을 때)
    pub width: u32,
    pub height: u32,
    /// 사용자에게 알릴 말(대지가 여럿, 미리보기만 보임 등)
    pub note: Option<String>,
}

/// 벡터 그림의 100%로 삼는 해상도
const DPI: f32 = 300.0;
/// 100% 크기의 긴 변 한계
const MAX_SIDE: u32 = 8192;

pub fn is_pdf(data: &[u8]) -> bool {
    memchr::memmem::find(&data[..data.len().min(1024)], b"%PDF-").is_some()
}

/// 첫 대지를 긴 변 `max_side` 이하로 그린다.
pub fn render(data: &[u8], max_side: u32) -> Result<Drawn> {
    if !is_pdf(data) {
        if data.starts_with(b"%!PS") {
            bail!("PDF 호환 없이 저장된 옛 형식의 AI 파일은 볼 수 없습니다\n일러스트레이터에서 [PDF 호환 파일 만들기]를 켜고 다시 저장해 주세요");
        }
        bail!("AI 파일이 아니거나 손상되었습니다");
    }
    let pdfium = match engine() {
        Ok(p) => p,
        Err(e) => {
            // 엔진이 없어도 파일 속 작은 미리보기는 보여 줄 수 있다
            let image = xmp_thumbnail(data).with_context(|| format!("{e:#}\n허브 → 공용 엔진에서 PDFium을 설치하면 AI 파일을 볼 수 있습니다"))?;
            let (width, height) = (image.width(), image.height());
            let note = "작은 미리보기만 보입니다. 허브 → 공용 엔진에서 PDFium을 설치하면 선명하게 볼 수 있습니다".to_string();
            return Ok(Drawn { image, width, height, note: Some(note) });
        }
    };
    let doc = pdfium.load_pdf_from_byte_slice(data, None).map_err(|e| anyhow!("AI 파일을 열 수 없습니다: {e}"))?;
    let pages = doc.pages().len();
    let page = doc.pages().get(0).map_err(|e| anyhow!("AI 파일에 그릴 내용이 없습니다: {e}"))?;
    let (pw, ph) = (page.width().value.max(1.0), page.height().value.max(1.0));
    let (width, height) = full_size(pw, ph);
    let (w, h) = suite_image::fit_within(width, height, max_side, max_side);
    let cfg = PdfRenderConfig::new().set_target_width(w as i32).set_maximum_height(h as i32);
    let image = page.render_with_config(&cfg).map_err(|e| anyhow!("{e}"))?.as_image().map_err(|e| anyhow!("{e}"))?;
    // 흰 바탕에 그려진 불투명 그림이다. 알파를 떼어 메모리를 줄인다
    let image = DynamicImage::ImageRgb8(image.into_rgb8());
    let note = (pages > 1).then(|| format!("대지 {pages}개 가운데 첫째만 보입니다"));
    Ok(Drawn { image, width, height, note })
}

/// 대지 크기(pt)를 100% 화소 크기로.
fn full_size(pw: f32, ph: f32) -> (u32, u32) {
    let scale = (DPI / 72.0).min(MAX_SIDE as f32 / pw.max(ph));
    (((pw * scale).round() as u32).max(1), ((ph * scale).round() as u32).max(1))
}

/// 파일 머리의 XMP에 들어 있는 미리보기(JPEG, 긴 변 256 이하).
fn xmp_thumbnail(data: &[u8]) -> Result<DynamicImage> {
    let head = &data[..data.len().min(8 << 20)];
    let start = memchr::memmem::find(head, b"<xmpGImg:image>").context("미리보기가 들어 있지 않습니다")? + 15;
    let len = memchr::memmem::find(&head[start..], b"</xmpGImg:image>").context("미리보기가 들어 있지 않습니다")?;
    let jpeg = base64(&head[start..start + len]);
    image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg).context("미리보기를 읽지 못했습니다")
}

/// base64 풀기. 줄바꿈(`&#xA;` 포함)과 모르는 글자는 건너뛴다.
fn base64(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        i += 1;
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'&' => {
                // XML 문자 참조(&#xA; 등)는 통째로 건너뛴다
                i += src[i..].iter().position(|b| *b == b';').map(|p| p + 1).unwrap_or(0);
                continue;
            }
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_skips_line_breaks_and_xml_references() {
        assert_eq!(base64(b"SGVsbG8sIOyViOuFlQ=="), "Hello, 안녕".as_bytes());
        assert_eq!(base64(b"SGVs&#xA;bG8s\r\n IOyV&#xA;iOuFlQ=="), "Hello, 안녕".as_bytes());
        assert!(base64(b"").is_empty());
    }

    #[test]
    fn artboards_are_drawn_at_300_dpi_up_to_a_limit() {
        // A4(595×842pt) → 300dpi
        assert_eq!(full_size(595.0, 842.0), (2479, 3508));
        // 아주 큰 대지는 긴 변을 한계에 맞춘다
        assert_eq!(full_size(10000.0, 5000.0), (8192, 4096));
        assert_eq!(full_size(16.0, 16.0), (67, 67));
    }

    #[test]
    fn old_and_broken_files_are_explained() {
        let e = render(b"%!PS-Adobe-3.0 EPSF-3.0\n%%Creator: Adobe Illustrator(TM) 8.0\n", 1000).err().unwrap();
        assert!(e.to_string().contains("옛 형식"), "{e}");
        assert!(render(b"garbage", 1000).is_err());
        assert!(is_pdf(b"\xEF\xBB\xBF%PDF-1.5\n"));
    }

    #[test]
    fn thumbnail_inside_the_metadata_is_found() {
        let jpeg = {
            let img = image::RgbImage::from_pixel(32, 24, image::Rgb([10, 200, 90]));
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&img).unwrap();
            out
        };
        const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::new();
        for chunk in jpeg.chunks(3) {
            let n = chunk.iter().fold(0u32, |a, b| (a << 8) | *b as u32) << (8 * (3 - chunk.len()));
            for k in 0..=chunk.len() {
                b64.push(ABC[((n >> (18 - 6 * k)) & 63) as usize] as char);
            }
            if b64.len() % 61 == 60 {
                b64.push_str("&#xA;");
            }
        }
        let file = format!("%PDF-1.5\n<x:xmpmeta><xmpGImg:width>32</xmpGImg:width><xmpGImg:image>{b64}</xmpGImg:image></x:xmpmeta>");
        let img = xmp_thumbnail(file.as_bytes()).unwrap();
        assert_eq!((img.width(), img.height()), (32, 24));
        assert!(xmp_thumbnail(b"%PDF-1.5 nothing here").is_err());
    }
}
