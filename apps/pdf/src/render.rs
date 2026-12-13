//! PDFium 공용 엔진 연결. 엔진은 허브가 `<root>/engines/pdfium/`에 설치한다.

use anyhow::{anyhow, Result};
use pdfium_render::prelude::*;
use std::sync::OnceLock;

static PDFIUM: OnceLock<Result<&'static Pdfium, String>> = OnceLock::new();

/// 엔진을 한 번만 불러온다(프로세스 수명 동안 유지).
pub fn engine() -> Result<&'static Pdfium> {
    PDFIUM
        .get_or_init(|| {
            let path = suite_core::engines::PDFIUM
                .locate()
                .ok_or_else(|| "PDF 렌더링 엔진(PDFium)이 설치되어 있지 않습니다".to_string())?;
            let bindings = Pdfium::bind_to_library(&path).map_err(|e| format!("PDFium을 불러올 수 없습니다: {e}"))?;
            Ok(&*Box::leak(Box::new(Pdfium::new(bindings))))
        })
        .clone()
        .map_err(|e| anyhow!(e))
}

/// 페이지를 너비 `width_px`로 렌더링. `rotate`는 추가 회전(도, 시계 방향).
pub fn render_page(doc: &PdfDocument<'static>, index: u32, width_px: u32, rotate: i64) -> Result<image::RgbaImage> {
    let page = doc.pages().get(index as i32).map_err(|e| anyhow!("{e}"))?;
    let swap = rotate.rem_euclid(180) == 90;
    let (pw, ph) = (page.width().value, page.height().value);
    // 회전 후 너비가 width_px가 되도록 렌더 크기 결정
    let render_w = if swap { (width_px as f32 * pw / ph.max(1.0)) as i32 } else { width_px as i32 };
    let cfg = PdfRenderConfig::new().set_target_width(render_w.max(16)).render_form_data(true);
    let img = page.render_with_config(&cfg).map_err(|e| anyhow!("{e}"))?.as_image().map_err(|e| anyhow!("{e}"))?;
    let img = match rotate.rem_euclid(360) {
        90 => img.rotate90(),
        180 => img.rotate180(),
        270 => img.rotate270(),
        _ => img,
    };
    Ok(img.into_rgba8())
}

/// 페이지 크기(pt, 추가 회전 반영).
pub fn page_size(doc: &PdfDocument<'static>, index: u32, rotate: i64) -> Option<(f32, f32)> {
    let page = doc.pages().get(index as i32).ok()?;
    let (w, h) = (page.width().value, page.height().value);
    Some(if rotate.rem_euclid(180) == 90 { (h, w) } else { (w, h) })
}

pub fn open_bytes(bytes: Vec<u8>, password: Option<&str>) -> Result<PdfDocument<'static>> {
    engine()?.load_pdf_from_byte_vec(bytes, password).map_err(|e| anyhow!("{e}"))
}

/// 페이지의 글자와 상자(사용자 공간 pt). 형광펜이 글자 줄에 맞게 붙도록 쓴다.
pub fn page_chars(doc: &PdfDocument<'static>, index: u32) -> Vec<crate::annot::CharBox> {
    let Ok(page) = doc.pages().get(index as i32) else { return vec![] };
    let Ok(text) = page.text() else { return vec![] };
    text.chars()
        .iter()
        .filter_map(|c| {
            let ch = c.unicode_char()?;
            let b = c.loose_bounds().ok()?;
            Some(crate::annot::CharBox { ch, b: [b.left().value, b.bottom().value, b.right().value, b.top().value] })
        })
        .collect()
}
