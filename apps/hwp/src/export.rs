//! 내보내기: PDF(직접 생성), 텍스트, PNG(생성한 PDF를 PDFium으로 그림).

use crate::Loaded;
use anyhow::{anyhow, Result};
use pdfium_render::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn pdf_bytes(l: &Loaded) -> Result<Vec<u8>> {
    let fonts = crate::fonts::get().ok_or_else(|| anyhow!("한글 글꼴을 찾지 못했습니다"))?;
    let title = l.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    crate::pdfout::write_pdf(&l.doc, &l.layout, fonts, &title)
}

pub fn save_pdf(l: &Loaded, out: &Path) -> Result<()> {
    suite_core::fsutil::atomic_write(out, &pdf_bytes(l)?)
}

/// 메모장 등에서 바로 열리도록 BOM 붙인 UTF-8, 줄 끝은 OS에 맞춤
pub fn save_txt(text: &str, out: &Path) -> Result<()> {
    let body = if cfg!(windows) { text.replace('\n', "\r\n") } else { text.to_string() };
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(body.as_bytes());
    suite_core::fsutil::atomic_write(out, &bytes)
}

static PDFIUM: OnceLock<Result<&'static Pdfium, String>> = OnceLock::new();

pub fn engine() -> Result<&'static Pdfium> {
    PDFIUM
        .get_or_init(|| {
            let path = suite_core::engines::PDFIUM
                .locate()
                .ok_or_else(|| "PNG로 저장하려면 PDF 렌더링 엔진(PDFium)이 필요합니다".to_string())?;
            let bindings = Pdfium::bind_to_library(&path).map_err(|e| format!("PDFium을 불러올 수 없습니다: {e}"))?;
            Ok(&*Box::leak(Box::new(Pdfium::new(bindings))))
        })
        .clone()
        .map_err(|e| anyhow!(e))
}

/// 쪽마다 `<이름>-001.png`로 저장. 반환: 만든 파일들
pub fn save_pngs(l: &Loaded, dir: &Path, dpi: u32) -> Result<Vec<PathBuf>> {
    let pdfium = engine()?;
    let bytes = pdf_bytes(l)?;
    let pdf = pdfium.load_pdf_from_byte_vec(bytes, None).map_err(|e| anyhow!("{e}"))?;
    let stem = l.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "page".into());
    let width_px = (l.layout.width * dpi as f32 / 72.0).round() as i32;
    let mut out = vec![];
    for (i, page) in pdf.pages().iter().enumerate() {
        let cfg = PdfRenderConfig::new().set_target_width(width_px.max(16));
        let img = page.render_with_config(&cfg).map_err(|e| anyhow!("{e}"))?.as_image().map_err(|e| anyhow!("{e}"))?;
        let path = suite_core::fsutil::unique_path(&dir.join(format!("{stem}-{:03}.png", i + 1)));
        img.into_rgb8().save(&path)?;
        out.push(path);
    }
    Ok(out)
}
