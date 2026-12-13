//! 글자 인식(OCR).
//! - Windows: 운영체제에 들어 있는 Windows 글자 인식(Windows.Media.Ocr). 설치된 언어 팩(한국어 Windows면 한국어)을 쓴다.
//! - 그 밖: Tesseract 명령(엔진 폴더·PATH). Windows에서도 Windows 인식이 안 되면 Tesseract를 찾아 쓴다.

use anyhow::{bail, Context, Result};
use image::RgbaImage;

#[derive(Clone, Debug, PartialEq)]
pub struct Lang {
    /// 엔진에 넘길 값("ko", "kor+eng" 등)
    pub tag: String,
    pub name: String,
}

/// 쓸 수 있는 언어(첫 항목이 기본)
pub fn languages() -> Vec<Lang> {
    let mut v = vec![];
    #[cfg(windows)]
    v.extend(win::languages());
    if let Some(t) = tesseract() {
        v.extend(tess_languages(&t));
    }
    v
}

/// 이미지에서 글자 읽기. `lang`이 비면 기본 언어.
pub fn recognize(img: &RgbaImage, lang: &str) -> Result<String> {
    #[cfg(windows)]
    {
        if !lang.starts_with("tess:") {
            match win::recognize(img, lang) {
                Ok(t) => return Ok(t),
                Err(e) if tesseract().is_none() => return Err(e),
                Err(_) => {}
            }
        }
    }
    let Some(t) = tesseract() else {
        bail!("글자 인식 엔진이 없습니다. Tesseract를 설치하세요(허브 [공용 엔진] 참고)");
    };
    let lang = lang.strip_prefix("tess:").unwrap_or(lang);
    let lang = if lang.is_empty() { default_tess_lang(&t) } else { lang.to_string() };
    run_tesseract(&t, img, &lang)
}

fn tesseract() -> Option<std::path::PathBuf> {
    suite_core::engines::TESSERACT.locate()
}

fn command(exe: &std::path::Path) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

fn installed_tess(exe: &std::path::Path) -> Vec<String> {
    let Ok(out) = command(exe).arg("--list-langs").output() else { return vec![] };
    // 목록은 버전에 따라 stdout이나 stderr로 나온다
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    text.lines().skip_while(|l| !l.contains("List of available")).skip(1).map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && l != "osd").collect()
}

fn default_tess_lang(exe: &std::path::Path) -> String {
    let have = installed_tess(exe);
    let mut parts: Vec<&str> = ["kor", "eng"].into_iter().filter(|l| have.iter().any(|h| h == l)).collect();
    if parts.is_empty() {
        parts = have.iter().take(1).map(|s| s.as_str()).collect();
    }
    parts.join("+")
}

fn tess_languages(exe: &std::path::Path) -> Vec<Lang> {
    let have = installed_tess(exe);
    let mut v = vec![];
    let def = default_tess_lang(exe);
    if !def.is_empty() {
        v.push(Lang { tag: format!("tess:{def}"), name: format!("Tesseract: {def}") });
    }
    for l in have {
        if l != def {
            v.push(Lang { tag: format!("tess:{l}"), name: format!("Tesseract: {l}") });
        }
    }
    v
}

fn run_tesseract(exe: &std::path::Path, img: &RgbaImage, lang: &str) -> Result<String> {
    let tmp = std::env::temp_dir().join(format!("lite-capture-ocr-{}.png", std::process::id()));
    // 작은 글자는 키우면 훨씬 잘 읽는다
    let scaled;
    let img = if img.height() < 600 {
        let f = (2.0f32).min(2000.0 / img.width().max(1) as f32).max(1.0);
        scaled = image::imageops::resize(img, (img.width() as f32 * f) as u32, (img.height() as f32 * f) as u32, image::imageops::FilterType::CatmullRom);
        &scaled
    } else {
        img
    };
    image::DynamicImage::ImageRgba8(img.clone()).to_rgb8().save(&tmp).context("임시 이미지 저장")?;
    let mut c = command(exe);
    c.arg(&tmp).arg("stdout").arg("--psm").arg("6");
    if !lang.is_empty() {
        c.arg("-l").arg(lang);
    }
    let out = c.output().context("tesseract 실행")?;
    let _ = std::fs::remove_file(&tmp);
    if !out.status.success() {
        bail!("tesseract 실패: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(tidy(&String::from_utf8_lossy(&out.stdout)))
}

/// 줄 끝 공백·빈 줄 정리, 한글 사이에 낀 불필요한 공백은 그대로 둔다(띄어쓰기일 수 있음)
fn tidy(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(|l| l.trim_end()).collect();
    let mut out: Vec<&str> = vec![];
    for l in lines {
        if l.is_empty() && out.last().is_none_or(|p| p.is_empty()) {
            continue;
        }
        out.push(l);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;

    pub fn languages() -> Vec<Lang> {
        let Ok(list) = OcrEngine::AvailableRecognizerLanguages() else { return vec![] };
        let n = list.Size().unwrap_or(0);
        (0..n)
            .filter_map(|i| list.GetAt(i).ok())
            .filter_map(|l| Some(Lang { tag: l.LanguageTag().ok()?.to_string(), name: format!("Windows: {}", l.DisplayName().ok()?) }))
            .collect()
    }

    pub fn recognize(img: &RgbaImage, lang: &str) -> Result<String> {
        let engine = if lang.is_empty() {
            OcrEngine::TryCreateFromUserProfileLanguages()
        } else {
            OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(lang))?)
        }
        .context("Windows 글자 인식을 쓸 수 없습니다(설정 ▸ 시간 및 언어 ▸ 언어에서 언어 팩의 '광학 문자 인식'을 설치하세요)")?;
        let max = OcrEngine::MaxImageDimension().unwrap_or(10000).max(100);
        // 너무 크면 줄이고, 작은 글자는 키운다
        let (w, h) = img.dimensions();
        let mut f = (max as f32 / w.max(h) as f32).min(1.0);
        if h < 600 && w * 2 <= max && h * 2 <= max {
            f = 2.0;
        }
        let owned;
        let img = if (f - 1.0).abs() > 1e-3 {
            owned = image::imageops::resize(img, ((w as f32 * f) as u32).max(1), ((h as f32 * f) as u32).max(1), image::imageops::FilterType::CatmullRom);
            &owned
        } else {
            img
        };
        let mut bgra = img.as_raw().clone();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let writer = DataWriter::new()?;
        writer.WriteBytes(&bgra)?;
        let buf = writer.DetachBuffer()?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(&buf, BitmapPixelFormat::Bgra8, img.width() as i32, img.height() as i32)?;
        let result = engine.RecognizeAsync(&bmp)?.join()?;
        let lines = result.Lines()?;
        let mut out = vec![];
        for i in 0..lines.Size()? {
            out.push(lines.GetAt(i)?.Text()?.to_string());
        }
        Ok(tidy(&out.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidy_lines() {
        assert_eq!(tidy("가나  \n\n\n다라\n\n"), "가나\n\n다라");
    }

    /// Tesseract가 있으면 실제로 읽어 본다(글꼴로 그린 글자)
    #[test]
    fn reads_rendered_text() {
        if tesseract().is_none() || crate::render::font().is_none() {
            return;
        }
        let base = RgbaImage::from_pixel(520, 90, image::Rgba([255, 255, 255, 255]));
        let img = crate::render::bake(&base, &[crate::render::Shape::Text { pos: [12.0, 20.0], text: "Hello OCR 2026".into(), color: [0, 0, 0, 255], size: 40.0 }]);
        let t = recognize(&img, "").unwrap();
        assert!(t.contains("OCR") && t.contains("2026"), "{t}");
    }
}
