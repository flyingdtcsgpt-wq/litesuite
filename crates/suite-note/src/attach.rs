//! 첨부 파일: 그림·녹음은 메모 옆 `첨부/` 폴더에 파일로 두고, 메모에는 링크 한 줄만 적는다.
//!
//! 이름은 `그림-20261213-101500.png`처럼 종류와 만든 때로 짓는다(공백이 없어 링크에 그대로 쓸 수 있다).
//! 메모가 보통 마크다운으로 남으므로 다른 편집기에서도 열리고, 폴더 동기화가 첨부까지 함께 옮긴다.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// 메모 옆 첨부 폴더 이름.
pub const DIR: &str = "첨부";

/// 이 메모의 첨부 폴더(아직 없을 수 있다).
pub fn dir_of(note: &Path) -> PathBuf {
    note.parent().unwrap_or(Path::new(".")).join(DIR)
}

/// 겹치지 않는 새 첨부 파일 경로. 폴더가 없으면 만든다.
pub fn new_path(note: &Path, kind: &str, ext: &str) -> Result<PathBuf> {
    let dir = dir_of(note);
    std::fs::create_dir_all(&dir).with_context(|| format!("첨부 폴더를 만들지 못했습니다: {}", dir.display()))?;
    Ok(new_path_at(&dir, kind, ext, chrono::Local::now().naive_local()))
}

fn new_path_at(dir: &Path, kind: &str, ext: &str, when: chrono::NaiveDateTime) -> PathBuf {
    let stamp = when.format("%Y%m%d-%H%M%S");
    let mut path = dir.join(format!("{kind}-{stamp}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{kind}-{stamp}-{n}.{ext}"));
        n += 1;
    }
    path
}

/// 메모에 적을 주소. 메모 폴더 아래 파일이면 `첨부/이름`처럼 상대 경로, 아니면 전체 경로.
pub fn link_target(note: &Path, file: &Path) -> String {
    let base = note.parent().unwrap_or(Path::new("."));
    let shown = match file.strip_prefix(base) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => file.to_string_lossy().into_owned(),
    };
    if shown.contains([' ', '(', ')']) {
        format!("<{shown}>")
    } else {
        shown
    }
}

/// 메모에 적힌 주소가 가리키는 파일.
pub fn resolve(note: &Path, target: &str) -> PathBuf {
    let p = Path::new(target);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        note.parent().unwrap_or(Path::new(".")).join(p)
    }
}

/// 그림 한 장을 메모에 넣는 글: 그림 줄과, 출처를 알면 그 아래 `출처:` 줄.
pub fn image_markdown(target: &str, alt: &str, source: Option<&str>) -> String {
    let mut out = format!("![{}]({target})\n", alt.replace(['[', ']', '\n'], " "));
    if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
        if src.starts_with("http://") || src.starts_with("https://") {
            out.push_str(&format!("출처: <{}>\n", src.replace(['<', '>', ' ', '\n'], "")));
        } else {
            out.push_str(&format!("출처: {}\n", src.replace('\n', " ")));
        }
    }
    out
}

/// 그림 자료(파일 내용 그대로)를 첨부 폴더에 저장한다. 형식은 이름이 아니라 내용을 보고 정한다.
/// PNG·JPG·GIF·WebP는 받은 그대로 두고, BMP만 PNG로 바꾼다. 그 밖의 형식은 받지 않는다.
pub fn save_image_bytes(note: &Path, kind: &str, bytes: &[u8]) -> Result<PathBuf> {
    use image::ImageFormat as F;
    let ext = match image::guess_format(bytes) {
        Ok(F::Png) => "png",
        Ok(F::Jpeg) => "jpg",
        Ok(F::Gif) => "gif",
        Ok(F::WebP) => "webp",
        Ok(F::Bmp) => {
            // BMP는 압축이 없어 크다(브라우저가 끌어 놓을 때 임시 BMP 파일을 주기도 한다). 화소는 그대로 PNG로 바꿔 둔다
            let img = image::load_from_memory_with_format(bytes, F::Bmp).context("그림을 읽지 못했습니다")?.into_rgba8();
            return save_rgba(note, kind, img.width(), img.height(), img.as_raw());
        }
        _ => bail!("그림 파일이 아니거나 메모에 넣을 수 없는 형식입니다"),
    };
    // 이름만 그림이고 내용이 깨진 것은 넣지 않는다
    image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_dimensions().context("그림을 읽지 못했습니다")?;
    let path = new_path(note, kind, ext)?;
    suite_core::fsutil::atomic_write(&path, bytes)?;
    Ok(path)
}

/// 화소(RGBA)를 PNG로 첨부 폴더에 저장한다(붙여 넣은 그림, 스케치).
pub fn save_rgba(note: &Path, kind: &str, width: u32, height: u32, rgba: &[u8]) -> Result<PathBuf> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec()).context("그림 크기가 맞지 않습니다")?;
    // 투명한 곳이 없으면 RGB로 줄여 저장한다
    let opaque = img.pixels().all(|p| p.0[3] == 255);
    let mut out = std::io::Cursor::new(Vec::new());
    if opaque {
        image::DynamicImage::ImageRgba8(img).into_rgb8().write_to(&mut out, image::ImageFormat::Png)?;
    } else {
        img.write_to(&mut out, image::ImageFormat::Png)?;
    }
    let path = new_path(note, kind, "png")?;
    suite_core::fsutil::atomic_write(&path, out.get_ref())?;
    Ok(path)
}

/// 그림 파일을 첨부 폴더로 복사한다. 이미 이 메모의 첨부 폴더에 있는 파일이면 그대로 쓴다.
pub fn import_image_file(note: &Path, file: &Path) -> Result<PathBuf> {
    if file.parent().is_some_and(|d| d == dir_of(note)) {
        return Ok(file.to_path_buf());
    }
    let bytes = std::fs::read(file).with_context(|| format!("읽기 실패: {}", file.display()))?;
    save_image_bytes(note, "그림", &bytes)
}

/// 이 메모만 쓰는 첨부 파일들(메모를 휴지통으로 보낼 때 함께 보낸다).
/// 다른 메모에 같은 파일 이름이 한 번이라도 나오면 남겨 둔다.
pub fn exclusive(note: &Path, text: &str, other_notes: &[PathBuf]) -> Vec<PathBuf> {
    let dir = dir_of(note);
    let mut mine: Vec<PathBuf> = crate::scan::local_targets(text).into_iter().map(|t| resolve(note, t)).filter(|p| p.parent() == Some(dir.as_path()) && p.is_file()).collect();
    mine.sort();
    mine.dedup();
    if mine.is_empty() {
        return mine;
    }
    for other in other_notes.iter().filter(|p| p.as_path() != note) {
        let Ok(bytes) = std::fs::read(other) else { continue };
        let body = String::from_utf8_lossy(&bytes);
        mine.retain(|p| !p.file_name().is_some_and(|n| body.contains(n.to_string_lossy().as_ref())));
        if mine.is_empty() {
            break;
        }
    }
    mine
}

/// 어느 메모에도 나오지 않는 첨부 파일들(메모에서 줄을 지운 뒤 남은 그림·녹음).
pub fn orphans(attach_dir: &Path, notes: &[PathBuf]) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(attach_dir) else { return vec![] };
    let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    for note in notes {
        if files.is_empty() {
            break;
        }
        let Ok(bytes) = std::fs::read(note) else { continue };
        let body = String::from_utf8_lossy(&bytes);
        files.retain(|p| !p.file_name().is_some_and(|n| body.contains(n.to_string_lossy().as_ref())));
    }
    files
}

// ───────────────────────── 출처 알아내기 ─────────────────────────

/// 브라우저가 클립보드·끌어 놓기에 실어 주는 HTML 조각(Windows "HTML Format")에서 읽은 것.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HtmlClip {
    /// 복사한 쪽(웹 문서)의 주소
    pub page: Option<String>,
    /// 첫 `<img>`의 주소
    pub image: Option<String>,
}

impl HtmlClip {
    /// 메모에 적을 출처: 문서 주소가 있으면 그것, 없으면 그림 주소. 웹 주소만 출처로 친다
    /// (문서 편집기에서 복사한 그림은 이 PC의 임시 파일 경로를 달고 온다).
    pub fn source(&self) -> Option<&str> {
        self.page.as_deref().or(self.image.as_deref()).filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    }
}

/// HTML 조각이 그림 하나뿐인가(글이 섞이지 않았는가). 브라우저의 "이미지 복사"가 이런 꼴이다.
pub fn sole_image(html: &str) -> bool {
    // 머리말(첫 `<` 앞)을 떼고, 조각 표시가 있으면 그 안만 본다
    let body = &html[html.find('<').unwrap_or(html.len())..];
    let (open, close) = ("<!--StartFragment-->", "<!--EndFragment-->");
    let body = match (body.find(open), body.find(close)) {
        (Some(a), Some(b)) if a < b => &body[a + open.len()..b],
        _ => body,
    };
    if body.to_ascii_lowercase().matches("<img").count() != 1 {
        return false;
    }
    // 태그를 뺀 나머지에 글이 없어야 한다
    let mut text = String::new();
    let mut in_tag = false;
    for c in body.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    text.replace("&nbsp;", " ").trim().is_empty()
}

/// "HTML Format"(머리말 `SourceURL:` + HTML) 또는 그냥 HTML 조각을 읽는다.
pub fn html_clip(html: &str) -> HtmlClip {
    let mut clip = HtmlClip::default();
    // 머리말은 `<` 앞까지다
    let head = &html[..html.find('<').unwrap_or(html.len())];
    for line in head.lines() {
        if let Some(url) = line.trim().strip_prefix("SourceURL:") {
            let url = url.trim();
            if url.starts_with("http://") || url.starts_with("https://") {
                clip.page = Some(url.to_string());
            }
        }
    }
    let lower = html.to_ascii_lowercase();
    if let Some(tag) = lower.find("<img") {
        let end = lower[tag..].find('>').map(|e| tag + e).unwrap_or(html.len());
        if let Some(src) = attribute(&html[tag..end], "src") {
            let src = unescape(&src);
            clip.image = Some(absolute(&src, clip.page.as_deref()));
        }
    }
    clip
}

/// 태그 글에서 속성 값을 꺼낸다(따옴표가 있든 없든).
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name).map(|i| i + from) {
        from = i + name.len();
        // 속성 이름의 앞은 공백, 뒤는 `=`이어야 한다(`data-src`, `srcset`을 걸러 낸다)
        if !lower[..i].ends_with(|c: char| c.is_whitespace()) {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(value) = rest.strip_prefix('=') else { continue };
        let value = value.trim_start();
        return Some(match value.chars().next()? {
            q @ ('"' | '\'') => value[1..].split(q).next()?.to_string(),
            _ => value.split(|c: char| c.is_whitespace() || c == '>').next()?.to_string(),
        });
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">")
}

/// 상대 주소를 문서 주소에 맞춰 전체 주소로 만든다(흔한 꼴만).
fn absolute(src: &str, page: Option<&str>) -> String {
    if src.contains("://") || src.starts_with("data:") {
        return src.to_string();
    }
    let Some(page) = page else { return src.to_string() };
    let Some(scheme_end) = page.find("://") else { return src.to_string() };
    if let Some(rest) = src.strip_prefix("//") {
        return format!("{}//{rest}", &page[..scheme_end + 1]);
    }
    let host_end = page[scheme_end + 3..].find('/').map(|i| i + scheme_end + 3).unwrap_or(page.len());
    if src.starts_with('/') {
        return format!("{}{src}", &page[..host_end]);
    }
    // 문서와 같은 폴더 기준
    let path = page.split(['?', '#']).next().unwrap_or(page);
    let dir_end = path.rfind('/').filter(|i| *i >= host_end).map(|i| i + 1);
    match dir_end {
        Some(end) => format!("{}{src}", &path[..end]),
        None => format!("{}/{src}", &page[..host_end]),
    }
}

/// `data:image/png;base64,…` 주소에 든 그림 자료.
pub fn data_url_bytes(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if !meta.starts_with("image/") || !meta.ends_with(";base64") {
        return None;
    }
    base64(data)
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Windows가 내려받은 파일에 붙여 두는 꼬리표(`파일:Zone.Identifier`)에서 출처를 읽는다.
/// 내려받은 문서(`ReferrerUrl`)가 있으면 그것, 없으면 파일 주소(`HostUrl`).
pub fn zone_source(text: &str) -> Option<String> {
    let value = |key: &str| {
        text.lines().find_map(|l| l.trim().strip_prefix(key)).map(|v| v.trim().to_string()).filter(|v| v.starts_with("http://") || v.starts_with("https://"))
    };
    value("ReferrerUrl=").or_else(|| value("HostUrl="))
}

/// 파일에 적힌 출처(Windows에서 브라우저로 내려받은 파일만 가지고 있다).
pub fn file_source(file: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        let mut stream = file.as_os_str().to_os_string();
        stream.push(":Zone.Identifier");
        let bytes = std::fs::read(PathBuf::from(stream)).ok()?;
        zone_source(&String::from_utf8_lossy(&bytes))
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("suite-note-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn attachments_get_unique_names_next_to_the_note() {
        let dir = temp("names");
        let note = dir.join("회의 메모.md");
        let when = chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap().and_hms_opt(10, 15, 0).unwrap();
        let first = new_path_at(&dir_of(&note), "그림", "png", when);
        assert_eq!(first, dir.join("첨부/그림-20261213-101500.png"));
        std::fs::create_dir_all(dir_of(&note)).unwrap();
        std::fs::write(&first, b"x").unwrap();
        assert_eq!(new_path_at(&dir_of(&note), "그림", "png", when), dir.join("첨부/그림-20261213-101500-2.png"));

        assert_eq!(link_target(&note, &first), "첨부/그림-20261213-101500.png");
        assert_eq!(resolve(&note, "첨부/그림-20261213-101500.png"), first);
        assert_eq!(link_target(&note, &dir.join("첨부/내 사진 (1).jpg")), "<첨부/내 사진 (1).jpg>");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pictures_are_saved_with_their_real_format_and_source() {
        let dir = temp("save");
        let note = dir.join("메모.md");
        let saved = save_image_bytes(&note, "그림", &png(8, 6)).unwrap();
        assert_eq!(saved.extension().unwrap(), "png");
        assert_eq!(image::image_dimensions(&saved).unwrap(), (8, 6));
        assert!(save_image_bytes(&note, "그림", b"<html>not a picture</html>").is_err());
        assert!(save_image_bytes(&note, "그림", &png(8, 6)[..40]).is_err(), "잘린 그림은 넣지 않는다");

        // 붙여 넣은 화소: 투명한 곳이 없으면 RGB PNG
        let rgba = [255u8, 0, 0, 255].repeat(4 * 3);
        let pasted = save_rgba(&note, "그림", 4, 3, &rgba).unwrap();
        assert_eq!(image::open(&pasted).unwrap().color(), image::ColorType::Rgb8);
        let mut clear = rgba.clone();
        clear[3] = 0;
        assert_eq!(image::open(save_rgba(&note, "스케치", 4, 3, &clear).unwrap()).unwrap().color(), image::ColorType::Rgba8);

        // BMP는 PNG로 바꿔 둔다(화소는 그대로)
        let mut bmp = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(8, 6, image::Rgb([1, 2, 3])).write_to(&mut bmp, image::ImageFormat::Bmp).unwrap();
        let from_bmp = save_image_bytes(&note, "그림", bmp.get_ref()).unwrap();
        assert_eq!(from_bmp.extension().unwrap(), "png");
        assert_eq!(image::open(&from_bmp).unwrap().to_rgb8().get_pixel(7, 5).0, [1, 2, 3]);

        // 이미 첨부 폴더에 있는 파일은 다시 복사하지 않는다
        assert_eq!(import_image_file(&note, &saved).unwrap(), saved);
        let outside = dir.join("바깥.png");
        std::fs::write(&outside, png(5, 5)).unwrap();
        let copied = import_image_file(&note, &outside).unwrap();
        assert!(copied.starts_with(dir_of(&note)) && copied != outside);

        let target = link_target(&note, &saved);
        assert_eq!(image_markdown(&target, "그림", Some("https://example.com/a b")), format!("![그림]({target})\n출처: <https://example.com/ab>\n"));
        assert_eq!(image_markdown(&target, "고양이 [1]", None), format!("![고양이  1 ]({target})\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachments_used_by_one_note_only_follow_it_to_the_trash() {
        let dir = temp("exclusive");
        let (a, b) = (dir.join("가.md"), dir.join("나.md"));
        let att = dir_of(&a);
        std::fs::create_dir_all(&att).unwrap();
        for name in ["혼자.png", "같이.png", "남음.wav"] {
            std::fs::write(att.join(name), b"x").unwrap();
        }
        let text_a = "![그림](첨부/혼자.png)\n![그림](첨부/같이.png)\n![없는 것](첨부/없음.png)\n[밖](../밖.png)";
        std::fs::write(&a, text_a).unwrap();
        std::fs::write(&b, "![그림](첨부/같이.png)").unwrap();
        assert_eq!(exclusive(&a, text_a, &[a.clone(), b.clone()]), [att.join("혼자.png")]);
        assert_eq!(orphans(&att, &[a, b]), [att.join("남음.wav")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_source_is_read_from_what_the_browser_puts_on_the_clipboard() {
        let cf = "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000300\r\nStartFragment:0000000141\r\nEndFragment:0000000264\r\nSourceURL:https://news.example.com/2026/article.html?id=3\r\n<html><body><!--StartFragment--><a href=\"/x\"><img alt=\"사진\" data-src=\"no\" src=\"/img/photo.jpg?w=800&amp;h=600\"></a><!--EndFragment--></body></html>";
        let clip = html_clip(cf);
        assert_eq!(clip.page.as_deref(), Some("https://news.example.com/2026/article.html?id=3"));
        assert_eq!(clip.image.as_deref(), Some("https://news.example.com/img/photo.jpg?w=800&h=600"));
        assert_eq!(clip.source(), clip.page.as_deref());

        // "그림 복사"는 문서 주소 없이 그림 주소만 준다
        let only = html_clip("<img src='https://cdn.example.com/a.png' alt=x>");
        assert_eq!((only.page.clone(), only.source()), (None, Some("https://cdn.example.com/a.png")));
        assert_eq!(html_clip("<IMG SRC=//cdn.example.com/a.png>").image.as_deref(), Some("//cdn.example.com/a.png"));
        assert_eq!(html_clip("SourceURL:https://a.example/b/c.html\r\n<img src=\"d/e.png\">").image.as_deref(), Some("https://a.example/b/d/e.png"));
        assert_eq!(html_clip("SourceURL:https://a.example\r\n<img src=\"//cdn.example/e.png\">").image.as_deref(), Some("https://cdn.example/e.png"));
        assert_eq!(html_clip("그림 없는 글").source(), None);
        // 문서 편집기에서 복사한 그림: 이 PC의 임시 파일 경로는 출처가 아니다
        assert_eq!(html_clip("<img src=\"file:///C:/Users/me/AppData/Local/Temp/clip_image001.png\">").source(), None);
        assert_eq!(html_clip("<img src=\"cid:image001\">").source(), None);

        // 그림 하나뿐인 조각인지
        assert!(sole_image(cf));
        assert!(sole_image("<meta http-equiv=\"content-type\" content=\"text/html; charset=utf-8\"><img src=\"https://a.example/b.png\" alt=\"설명\">"));
        assert!(!sole_image("<p>글과 <img src=a.png> 그림</p>"), "글이 섞였다");
        assert!(!sole_image("<img src=a.png><img src=b.png>"), "그림이 둘");
        assert!(!sole_image("<table><tr><td>12</td></tr></table>"));
        assert!(!sole_image(""));

        // 그림 자료를 주소에 통째로 실어 보내는 경우
        let data = html_clip("<img src=\"data:image/png;base64,iVBORw0KGgo=\">");
        assert_eq!(data.source(), None);
        assert_eq!(data_url_bytes(data.image.as_deref().unwrap()).unwrap(), [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert!(data_url_bytes("data:text/html;base64,AAAA").is_none());
    }

    #[test]
    fn downloaded_files_remember_where_they_came_from() {
        let zone = "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://example.com/gallery\r\nHostUrl=https://cdn.example.com/a.jpg\r\n";
        assert_eq!(zone_source(zone).as_deref(), Some("https://example.com/gallery"));
        assert_eq!(zone_source("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://cdn.example.com/a.jpg\r\n").as_deref(), Some("https://cdn.example.com/a.jpg"));
        assert_eq!(zone_source("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=about:internet\r\n"), None);
    }
}
