//! 바깥에서 들어오는 것(끌어 놓기·붙여 넣기)을 그림과 출처로 바꾼다.
//!
//! 브라우저는 그림 한 장을 여러 꼴로 함께 건넨다: 그림 파일 내용, 그림이 있던 문서의 HTML 조각(주소가 들어 있다),
//! 그림 주소, 화소. [`Offer`]는 받은 것을 모아 둔 것이고, [`Offer::plan`]이 그 가운데 무엇을 메모에 넣을지 정한다.
//!
//! Windows에서는 창의 끌어 놓기 대상을 직접 맡는다([`Drops`]). 창 라이브러리(winit)는 파일만 받기 때문에
//! 그대로 두면 브라우저에서 끌어 온 그림은 받지 못하고, 어디서 왔는지도 알 수 없다.

use crate::attach;
use std::path::PathBuf;

#[cfg(windows)]
pub use win::Drops;

/// 화소로 된 그림.
#[derive(Clone, PartialEq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pixels({}×{})", self.width, self.height)
    }
}

/// 끌어 놓았거나 붙여 넣은 것 한 덩어리. 준 쪽이 실어 보낸 꼴마다 하나씩 채워진다.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Offer {
    /// 파일로 온 것(탐색기에서 끌어 온 파일)
    pub files: Vec<PathBuf>,
    /// 브라우저가 같이 준 HTML. Windows에서는 문서 주소가 든 머리말(`SourceURL:`)이 앞에 붙어 있다
    pub html: Option<String>,
    /// 주소 하나(그림 주소나 링크)
    pub url: Option<String>,
    /// 파일 내용 그대로(브라우저가 끌어 놓을 때 주는 가상 파일): (이름, 내용)
    pub blob: Option<(String, Vec<u8>)>,
    pub pixels: Option<Pixels>,
    pub text: Option<String>,
}

/// 받은 것으로 할 일.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// 파일들. 하나뿐이고 출처를 같이 받았으면 `source`에 있다(여럿이면 파일마다 따로 알아본다)
    Files { files: Vec<PathBuf>, source: Option<String> },
    /// 그림 파일 내용
    Bytes { bytes: Vec<u8>, source: Option<String> },
    Pixels { pixels: Pixels, source: Option<String> },
    /// 주소만 받았다: 내려받아야 그림이 된다
    Download { url: String, source: Option<String> },
    /// 그림이 아니다: 글로 넣는다
    Text(String),
    Nothing,
}

fn is_web(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// 메모에 넣을 수 있는 그림 파일 내용인가(앞머리로 가린다).
pub fn is_picture(bytes: &[u8]) -> bool {
    use image::ImageFormat as F;
    matches!(image::guess_format(bytes), Ok(F::Png | F::Jpeg | F::Gif | F::WebP | F::Bmp))
}

/// 주소가 그림 파일을 가리키는 것처럼 보이는가(물음표 앞의 확장자로 가린다).
fn looks_like_picture(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    crate::scan::IMAGE_EXTS.iter().any(|e| path.ends_with(&format!(".{e}")))
}

impl Offer {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.html.is_none() && self.url.is_none() && self.blob.is_none() && self.pixels.is_none() && self.text.is_none()
    }

    /// 받은 것 가운데 무엇을 넣을지 정한다. 원본에 가까운 것부터 고른다:
    /// 그림 파일 내용 → 파일 → (고른 글이면 글) → 주소에 실린 그림 → 화소 → 내려받기 → 글.
    pub fn plan(self) -> Plan {
        let clip = self.html.as_deref().map(attach::html_clip).unwrap_or_default();
        let url = self.url.as_deref().map(str::trim).filter(|u| is_web(u)).map(str::to_string);
        // 출처: 그림이 있던 문서 → 그림 주소 → 끌어 온 주소
        let source = clip.source().map(str::to_string).or_else(|| url.clone());

        if let Some((_, bytes)) = self.blob.filter(|(_, b)| is_picture(b)) {
            return Plan::Bytes { bytes, source };
        }
        if !self.files.is_empty() {
            let source = if self.files.len() == 1 { source } else { None };
            return Plan::Files { files: self.files, source };
        }
        // 글을 골라 끌어 온 것은, 그 안에 그림이 섞여 있어도 글로 넣는다. 주소 하나뿐인 글은 그림 쪽을 먼저 본다
        let text = self.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
        if let Some(t) = text.filter(|t| !is_web(t) || t.contains(char::is_whitespace)) {
            return Plan::Text(t.to_string());
        }
        if let Some(bytes) = clip.image.as_deref().and_then(attach::data_url_bytes).filter(|b| is_picture(b)) {
            return Plan::Bytes { bytes, source };
        }
        if let Some(pixels) = self.pixels {
            return Plan::Pixels { pixels, source };
        }
        if let Some(image) = clip.image.filter(|u| is_web(u)) {
            return Plan::Download { url: image, source };
        }
        if let Some(u) = url.as_deref().filter(|u| looks_like_picture(u)) {
            return Plan::Download { url: u.to_string(), source };
        }
        match text.map(str::to_string).or(url) {
            Some(t) => Plan::Text(t),
            None => Plan::Nothing,
        }
    }
}

// ───────────────────────── 클립보드 ─────────────────────────

/// 클립보드에 있는 HTML. Windows에서는 머리말(`SourceURL:`)까지 그대로다.
fn clipboard_html() -> Option<String> {
    #[cfg(windows)]
    {
        win::clipboard_html()
    }
    #[cfg(not(windows))]
    {
        arboard::Clipboard::new().ok()?.get().html().ok()
    }
}

/// 방금 붙여 넣은 그림의 출처: 브라우저에서 "이미지 복사"를 하면 그림과 함께 그 주소가 든 HTML이 클립보드에 실린다.
pub fn clipboard_source() -> Option<String> {
    attach::html_clip(&clipboard_html()?).source().map(str::to_string)
}

/// 글로 붙여 넣어진 것이 사실은 그림을 복사한 것인지 본다.
///
/// 어떤 브라우저는 "이미지 복사"를 할 때 그림과 함께 그림 주소를 글로도 싣는다. 그러면 붙여 넣을 때 주소 글만 들어온다.
/// 붙여 넣은 글이 주소 하나이고, 클립보드의 HTML이 그림 하나뿐이며, 그림 자료도 같이 있으면 그 그림과 출처를 돌려준다.
pub fn clipboard_picture(pasted: &str) -> Option<(Pixels, Option<String>)> {
    let pasted = pasted.trim();
    if !is_web(pasted) || pasted.contains(char::is_whitespace) {
        return None;
    }
    let html = clipboard_html()?;
    if !attach::sole_image(&html) {
        return None;
    }
    let image = arboard::Clipboard::new().ok()?.get_image().ok()?;
    let pixels = Pixels { width: image.width as u32, height: image.height as u32, rgba: image.bytes.into_owned() };
    let source = attach::html_clip(&html).source().map(str::to_string).or_else(|| Some(pasted.to_string()));
    Some((pixels, source))
}

// ───────────────────────── 내려받기 ─────────────────────────

/// 웹 그림을 내려받는다(주소만 끌어 왔을 때). 오래 걸릴 수 있으니 화면을 그리는 스레드에서 부르지 않는다.
///
/// Windows의 인터넷 기능(urlmon)을 쓴다: 시스템 프록시 설정을 따르고, 실행 파일에 통신 라이브러리를 더하지 않는다.
/// 다른 운영체제에서는 내려받지 않는다.
pub fn fetch(url: &str) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(is_web(url), "웹 주소가 아닙니다");
    #[cfg(windows)]
    {
        win::fetch(url)
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("이 운영체제에서는 웹 그림을 내려받지 않습니다")
    }
}

// ───────────────────────── 받은 자료 풀기(운영체제와 무관한 부분) ─────────────────────────

/// 0이 나올 때까지의 UTF-8 글.
#[cfg_attr(not(windows), allow(dead_code))]
fn utf8_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// 0이 나올 때까지의 UTF-16 글.
#[cfg_attr(not(windows), allow(dead_code))]
fn utf16_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
    String::from_utf16_lossy(&units)
}

/// 가상 파일 목록(`FILEGROUPDESCRIPTORW`)에서 첫 파일의 이름과 크기(적혀 있으면).
///
/// 개수(4바이트) 뒤에 파일마다 592바이트짜리 설명이 빈틈없이 이어진다. 설명 안에서
/// 플래그는 0, 크기는 64(위 32비트)·68(아래 32비트), 이름(UTF-16 260자)은 72바이트 자리에 있다.
#[cfg_attr(not(windows), allow(dead_code))]
fn first_virtual_file(group: &[u8]) -> Option<(String, Option<u64>)> {
    const FD_FILESIZE: u32 = 0x40;
    let u32_at = |at: usize| group.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if u32_at(0)? == 0 {
        return None;
    }
    let item = 4;
    let name = utf16_text(group.get(item + 72..item + 592)?);
    let size = (u32_at(item)? & FD_FILESIZE != 0).then_some((u32_at(item + 64)? as u64) << 32 | u32_at(item + 68)? as u64);
    Some((name, size))
}

/// 클립보드·끌어 놓기의 비트맵(`CF_DIB`: 파일 머리 없는 BMP)을 화소로 푼다.
#[cfg_attr(not(windows), allow(dead_code))]
fn dib_pixels(dib: &[u8]) -> Option<Pixels> {
    let u32_at = |at: usize| dib.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let header = u32_at(0)? as usize;
    if header < 40 || header > dib.len() {
        return None;
    }
    let bits = u16::from_le_bytes([*dib.get(14)?, *dib.get(15)?]) as usize;
    let compression = u32_at(16)?;
    let used = u32_at(32)? as usize;
    // 화소가 시작하는 곳: 머리 + (옛 머리에 따로 붙는) 색 마스크 + 색상표
    let masks = match (header, compression) {
        (40, 3) => 12,
        (40, 6) => 16,
        _ => 0,
    };
    let colors = if used > 0 {
        used
    } else if bits <= 8 {
        1 << bits
    } else {
        0
    };
    let offset = 14usize.checked_add(header)?.checked_add(masks)?.checked_add(colors.checked_mul(4)?)?;
    if offset > 14 + dib.len() {
        return None;
    }
    // 파일 머리 14바이트를 붙이면 보통 BMP 파일이다
    let mut file = Vec::with_capacity(14 + dib.len());
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&(offset as u32).to_le_bytes());
    file.extend_from_slice(dib);
    let img = image::load_from_memory_with_format(&file, image::ImageFormat::Bmp).ok()?.into_rgba8();
    Some(Pixels { width: img.width(), height: img.height(), rgba: img.into_raw() })
}

// ───────────────────────── Windows: 끌어 놓기 대상, 클립보드, 내려받기 ─────────────────────────

#[cfg(windows)]
mod win {
    use super::{dib_pixels, first_virtual_file, utf16_text, utf8_text, Offer};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use windows::core::{implement, w, Ref, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{HGLOBAL, HWND, POINTL, S_OK};
    use windows::Win32::System::Com::{IDataObject, IStream, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM};
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::{
        IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_DIB, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
    };
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    /// 한 번에 받는 가장 큰 크기(그림 한 장으로는 넉넉하다).
    const MAX_BYTES: usize = 64 * 1024 * 1024;

    /// 이름으로 등록해 쓰는 자료 형식들의 번호.
    struct Formats {
        html: u16,
        url: u16,
        descriptor: u16,
        contents: u16,
    }

    impl Formats {
        fn register() -> Formats {
            let id = |name: PCWSTR| unsafe { RegisterClipboardFormatW(name) } as u16;
            Formats { html: id(w!("HTML Format")), url: id(w!("UniformResourceLocatorW")), descriptor: id(w!("FileGroupDescriptorW")), contents: id(w!("FileContents")) }
        }
    }

    struct Shared {
        queue: Mutex<Vec<Offer>>,
        hovering: AtomicBool,
        /// 화면을 다시 그리게 깨운다
        wake: Box<dyn Fn() + Send + Sync>,
    }

    /// 창에 끌어 놓은 것을 받는 통로.
    pub struct Drops {
        shared: Arc<Shared>,
    }

    impl Drops {
        /// 창의 끌어 놓기 대상을 맡는다. 창을 만든 스레드(화면을 그리는 스레드)에서 불러야 한다.
        /// 실패하면 None — 그때는 끌어 놓기를 받지 못한다.
        pub fn install(window: &impl HasWindowHandle, wake: impl Fn() + Send + Sync + 'static) -> Option<Drops> {
            let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
            let hwnd = HWND(handle.hwnd.get() as *mut c_void);
            let shared = Arc::new(Shared { queue: Mutex::new(vec![]), hovering: AtomicBool::new(false), wake: Box::new(wake) });
            let target: IDropTarget = Target { shared: shared.clone(), formats: Formats::register(), accepting: Cell::new(false) }.into();
            unsafe {
                // 창 라이브러리가 이미 켜 두었지만, 끌어 놓기를 끈 창에서도 되도록 한 번 더 부른다(겹쳐 불러도 된다)
                let _ = OleInitialize(None);
                // 파일만 받는 기본 대상을 떼고 우리 것을 붙인다. 창이 닫힐 때 창 라이브러리가 떼어 준다
                let _ = RevokeDragDrop(hwnd);
                RegisterDragDrop(hwnd, &target).ok()?;
            }
            Some(Drops { shared })
        }

        /// 그사이 끌어 놓인 것들.
        pub fn take(&self) -> Vec<Offer> {
            std::mem::take(&mut *self.shared.queue.lock().unwrap_or_else(|e| e.into_inner()))
        }

        /// 받을 수 있는 것을 창 위로 끌고 있는 중인가.
        pub fn hovering(&self) -> bool {
            self.shared.hovering.load(Ordering::Relaxed)
        }
    }

    #[implement(IDropTarget)]
    struct Target {
        shared: Arc<Shared>,
        formats: Formats,
        /// 지금 끌고 있는 것을 받을 수 있는가(들어올 때 정한다)
        accepting: Cell<bool>,
    }

    impl Target {
        fn accepts(&self, data: &IDataObject) -> bool {
            let f = &self.formats;
            [CF_HDROP.0, f.contents, f.html, f.url, CF_DIB.0, CF_UNICODETEXT.0].into_iter().any(|format| {
                // 어떤 매체로 주는지는 따지지 않는다(받을 때 맞춘다)
                let wanted = format_etc(format, -1, TYMED_HGLOBAL.0 | TYMED_ISTREAM.0);
                unsafe { data.QueryGetData(&wanted) == S_OK }
            })
        }

        /// 끌어 온 쪽이 허락한 것 가운데 "복사"(없으면 "링크")로 답한다.
        fn answer(&self, effect: *mut DROPEFFECT) {
            if effect.is_null() {
                return;
            }
            unsafe {
                let allowed = *effect;
                *effect = if !self.accepting.get() {
                    DROPEFFECT_NONE
                } else if allowed.contains(DROPEFFECT_COPY) {
                    DROPEFFECT_COPY
                } else if allowed.contains(DROPEFFECT_LINK) {
                    DROPEFFECT_LINK
                } else {
                    DROPEFFECT_NONE
                };
            }
        }
    }

    impl IDropTarget_Impl for Target_Impl {
        fn DragEnter(&self, pdataobj: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, _pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows::core::Result<()> {
            let ok = pdataobj.as_ref().is_some_and(|data| self.accepts(data));
            self.accepting.set(ok);
            self.shared.hovering.store(ok, Ordering::Relaxed);
            self.answer(pdweffect);
            (self.shared.wake)();
            Ok(())
        }

        fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, _pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows::core::Result<()> {
            self.answer(pdweffect);
            Ok(())
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            self.accepting.set(false);
            self.shared.hovering.store(false, Ordering::Relaxed);
            (self.shared.wake)();
            Ok(())
        }

        fn Drop(&self, pdataobj: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, _pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows::core::Result<()> {
            if let Some(data) = pdataobj.as_ref() {
                let offer = unsafe { read_offer(data, &self.formats) };
                if !offer.is_empty() {
                    self.shared.queue.lock().unwrap_or_else(|e| e.into_inner()).push(offer);
                }
            }
            self.answer(pdweffect);
            self.accepting.set(false);
            self.shared.hovering.store(false, Ordering::Relaxed);
            (self.shared.wake)();
            Ok(())
        }
    }

    fn format_etc(format: u16, index: i32, tymed: i32) -> FORMATETC {
        FORMATETC { cfFormat: format, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: index, tymed: tymed as u32 }
    }

    unsafe fn get(data: &IDataObject, format: u16, index: i32, tymed: i32) -> Option<STGMEDIUM> {
        data.GetData(&format_etc(format, index, tymed)).ok()
    }

    /// 메모리 덩어리로 주는 자료를 복사해 온다.
    unsafe fn hglobal(data: &IDataObject, format: u16) -> Option<Vec<u8>> {
        let mut medium = get(data, format, -1, TYMED_HGLOBAL.0)?;
        let out = if medium.tymed == TYMED_HGLOBAL.0 as u32 { copy_global(medium.u.hGlobal) } else { None };
        ReleaseStgMedium(&mut medium);
        out
    }

    unsafe fn copy_global(handle: HGLOBAL) -> Option<Vec<u8>> {
        if handle.is_invalid() {
            return None;
        }
        let size = GlobalSize(handle).min(MAX_BYTES);
        let at = GlobalLock(handle) as *const u8;
        if at.is_null() {
            return None;
        }
        let out = std::slice::from_raw_parts(at, size).to_vec();
        // 잠금이 다 풀리면 "실패"로 답하는 함수라 결과는 보지 않는다
        let _ = GlobalUnlock(handle);
        Some(out)
    }

    unsafe fn read_stream(stream: &IStream) -> Option<Vec<u8>> {
        // 이미 읽힌 적이 있는 흐름일 수 있다. 되감기를 못 하는 흐름이면 그대로 읽는다
        let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut got = 0u32;
            if stream.Read(buf.as_mut_ptr() as *mut c_void, buf.len() as u32, Some(&mut got)).is_err() {
                return None;
            }
            if got == 0 {
                return Some(out);
            }
            out.extend_from_slice(&buf[..(got as usize).min(buf.len())]);
            if out.len() > MAX_BYTES {
                return None;
            }
        }
    }

    /// 브라우저가 끌어 놓을 때 주는 가상 파일(첫 번째 것)의 이름과 내용.
    unsafe fn virtual_file(data: &IDataObject, formats: &Formats) -> Option<(String, Vec<u8>)> {
        let (name, size) = first_virtual_file(&hglobal(data, formats.descriptor)?)?;
        if size.is_some_and(|s| s > MAX_BYTES as u64) {
            return None;
        }
        let mut medium = get(data, formats.contents, 0, TYMED_ISTREAM.0 | TYMED_HGLOBAL.0)?;
        let bytes = if medium.tymed == TYMED_ISTREAM.0 as u32 {
            (*medium.u.pstm).as_ref().and_then(|stream| read_stream(stream))
        } else if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            // 메모리 덩어리는 실제 내용보다 조금 클 수 있다
            copy_global(medium.u.hGlobal).map(|mut bytes| {
                if let Some(size) = size {
                    bytes.truncate(size as usize);
                }
                bytes
            })
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        bytes.filter(|b| !b.is_empty()).map(|b| (name, b))
    }

    /// 끌어 놓인 것에서 읽을 수 있는 것을 모두 읽는다.
    unsafe fn read_offer(data: &IDataObject, formats: &Formats) -> Offer {
        let mut offer = Offer::default();
        if let Some(mut medium) = get(data, CF_HDROP.0, -1, TYMED_HGLOBAL.0) {
            if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                let drop = HDROP(medium.u.hGlobal.0);
                for i in 0..DragQueryFileW(drop, u32::MAX, None) {
                    let len = DragQueryFileW(drop, i, None) as usize;
                    let mut name = vec![0u16; len + 1];
                    let got = (DragQueryFileW(drop, i, Some(&mut name)) as usize).min(len);
                    if got > 0 {
                        offer.files.push(PathBuf::from(std::ffi::OsString::from_wide(&name[..got])));
                    }
                }
            }
            ReleaseStgMedium(&mut medium);
        }
        offer.html = hglobal(data, formats.html).map(|b| utf8_text(&b)).filter(|s| !s.is_empty());
        offer.url = hglobal(data, formats.url).map(|b| utf16_text(&b)).filter(|s| !s.is_empty());
        offer.text = hglobal(data, CF_UNICODETEXT.0).map(|b| utf16_text(&b)).filter(|s| !s.is_empty());
        offer.blob = virtual_file(data, formats);
        // 화소는 크다. 그림 파일 내용이나 파일을 받았으면 읽지 않는다
        if offer.blob.is_none() && offer.files.is_empty() {
            offer.pixels = hglobal(data, CF_DIB.0).and_then(|b| dib_pixels(&b));
        }
        offer
    }

    /// 클립보드의 "HTML Format" 원문(머리말 포함).
    pub(super) fn clipboard_html() -> Option<String> {
        unsafe {
            let format = RegisterClipboardFormatW(w!("HTML Format"));
            // 다른 프로그램이 잠깐 쥐고 있을 수 있다
            let mut opened = false;
            for _ in 0..5 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            if !opened {
                return None;
            }
            let out = GetClipboardData(format).ok().and_then(|handle| copy_global(HGLOBAL(handle.0))).map(|b| utf8_text(&b)).filter(|s| !s.is_empty());
            let _ = CloseClipboard();
            out
        }
    }

    /// 주소의 내용을 받아 온다(끝날 때까지 기다린다).
    pub(super) fn fetch(url: &str) -> anyhow::Result<Vec<u8>> {
        use windows::core::IUnknown;
        use windows::Win32::System::Com::Urlmon::URLOpenBlockingStreamW;
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IBindStatusCallback, COINIT_APARTMENTTHREADED};
        unsafe {
            let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let mut stream: Option<IStream> = None;
            let opened = URLOpenBlockingStreamW(None::<&IUnknown>, &HSTRING::from(url), &mut stream, 0, None::<&IBindStatusCallback>);
            let result = match (opened, stream.as_ref()) {
                (Ok(()), Some(stream)) => read_stream(stream).ok_or_else(|| anyhow::anyhow!("받는 중에 끊겼거나 너무 큽니다")),
                (Err(e), _) => Err(anyhow::anyhow!("내려받지 못했습니다: {}", e.message())),
                (Ok(()), None) => Err(anyhow::anyhow!("내려받지 못했습니다")),
            };
            drop(stream);
            if initialized {
                CoUninitialize();
            }
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(3, 2, image::Rgb([10, 200, 30])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    const PAGE_HTML: &str = "Version:0.9\r\nSourceURL:https://news.example.com/a.html\r\n<html><body><!--StartFragment--><img src=\"https://cdn.example.com/p.jpg\"><!--EndFragment--></body></html>";

    #[test]
    fn a_browser_picture_comes_with_the_page_it_was_on() {
        // 크롬: 그림 파일 내용 + HTML + 주소 + 글(주소)
        let offer = Offer {
            blob: Some(("p.png".into(), png())),
            html: Some(PAGE_HTML.into()),
            url: Some("https://cdn.example.com/p.jpg".into()),
            text: Some("https://cdn.example.com/p.jpg".into()),
            ..Default::default()
        };
        assert_eq!(offer.plan(), Plan::Bytes { bytes: png(), source: Some("https://news.example.com/a.html".into()) });

        // 파이어폭스: 임시 파일 + HTML(문서 주소 없음) → 그림 주소가 출처
        let offer = Offer { files: vec![PathBuf::from("C:/Temp/image.bmp")], html: Some("<img src=\"https://cdn.example.com/p.jpg\">".into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Files { files: vec![PathBuf::from("C:/Temp/image.bmp")], source: Some("https://cdn.example.com/p.jpg".into()) });

        // 화소만 온 경우
        let pixels = Pixels { width: 1, height: 1, rgba: vec![1, 2, 3, 255] };
        let offer = Offer { pixels: Some(pixels.clone()), html: Some(PAGE_HTML.into()), text: Some("https://cdn.example.com/p.jpg".into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Pixels { pixels, source: Some("https://news.example.com/a.html".into()) });

        // 주소에 그림을 통째로 실어 준 경우(검색 결과의 작은 그림)
        let data = format!("SourceURL:https://search.example.com/q\r\n<a href=\"/x\"><img src=\"data:image/png;base64,{}\"></a>", base64(&png()));
        let offer = Offer { html: Some(data), url: Some("https://search.example.com/x".into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Bytes { bytes: png(), source: Some("https://search.example.com/q".into()) });
    }

    #[test]
    fn an_address_alone_has_to_be_downloaded_and_text_stays_text() {
        let offer = Offer { html: Some(PAGE_HTML.into()), url: Some("https://cdn.example.com/p.jpg".into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Download { url: "https://cdn.example.com/p.jpg".into(), source: Some("https://news.example.com/a.html".into()) });
        let offer = Offer { url: Some("https://cdn.example.com/photo.JPG?w=800".into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Download { url: "https://cdn.example.com/photo.JPG?w=800".into(), source: Some("https://cdn.example.com/photo.JPG?w=800".into()) });
        // 그림이 아닌 링크는 주소를 글로 넣는다
        let offer = Offer { url: Some("https://example.com/article".into()), text: Some("https://example.com/article".into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Text("https://example.com/article".into()));
        // 고른 글을 끌어 오면, 그 안에 그림이 있어도 글이다
        let offer = Offer { text: Some("  본문 두 줄\n둘째 줄 ".into()), html: Some(PAGE_HTML.into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Text("본문 두 줄\n둘째 줄".into()));
        // 그림이 아닌 가상 파일(메일 첨부 등)은 넣지 않는다
        let offer = Offer { blob: Some(("문서.pdf".into(), b"%PDF-1.7".to_vec())), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Nothing);
        // 여러 파일이면 출처는 파일마다 따로 알아본다
        let files = vec![PathBuf::from("a.png"), PathBuf::from("b.png")];
        let offer = Offer { files: files.clone(), html: Some(PAGE_HTML.into()), ..Default::default() };
        assert_eq!(offer.plan(), Plan::Files { files, source: None });
        assert!(Offer::default().is_empty());
        assert_eq!(Offer::default().plan(), Plan::Nothing);
        assert!(fetch("file:///etc/passwd").is_err(), "웹 주소만 내려받는다");
    }

    fn base64(bytes: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                out.push(if i <= chunk.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        out
    }

    #[test]
    fn raw_data_from_the_system_is_decoded() {
        assert_eq!(utf8_text(b"<img>\0\0garbage"), "<img>");
        let wide: Vec<u8> = "https://a.example/한글".encode_utf16().chain([0, 0x41]).flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(utf16_text(&wide), "https://a.example/한글");

        // 가상 파일 목록: 개수 1, 첫 파일 "사진 1.jpg" 123,456바이트
        let mut group = vec![0u8; 4 + 592];
        group[0] = 1;
        group[4..8].copy_from_slice(&0x40u32.to_le_bytes());
        group[4 + 68..4 + 72].copy_from_slice(&123_456u32.to_le_bytes());
        for (i, u) in "사진 1.jpg".encode_utf16().enumerate() {
            group[4 + 72 + i * 2..][..2].copy_from_slice(&u.to_le_bytes());
        }
        assert_eq!(first_virtual_file(&group), Some(("사진 1.jpg".to_string(), Some(123_456))));
        group[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(first_virtual_file(&group), Some(("사진 1.jpg".to_string(), None)), "크기를 적지 않은 경우");
        assert_eq!(first_virtual_file(&group[..100]), None);
        assert_eq!(first_virtual_file(&[0; 600]), None, "파일이 없다");
    }

    #[test]
    fn clipboard_bitmaps_become_pixels() {
        // BMP 파일에서 파일 머리 14바이트를 떼면 클립보드의 비트맵과 같은 꼴이다
        let mut img = image::RgbImage::new(3, 2);
        img.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        img.put_pixel(2, 1, image::Rgb([0, 0, 255]));
        let mut file = std::io::Cursor::new(Vec::new());
        img.write_to(&mut file, image::ImageFormat::Bmp).unwrap();
        let px = dib_pixels(&file.get_ref()[14..]).unwrap();
        assert_eq!((px.width, px.height), (3, 2));
        assert_eq!(&px.rgba[..4], [255, 0, 0, 255]);
        assert_eq!(&px.rgba[(3 + 2) * 4..][..4], [0, 0, 255, 255]);

        // 32비트(브라우저가 흔히 주는 꼴): 넷째 바이트가 0이어도 불투명한 그림이다
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&[0; 24]);
        dib.extend_from_slice(&[30, 20, 10, 0, 60, 50, 40, 0]);
        let px = dib_pixels(&dib).unwrap();
        assert_eq!((px.width, px.height, px.rgba.as_slice()), (2, 1, [10, 20, 30, 255, 40, 50, 60, 255].as_slice()));

        assert!(dib_pixels(&[0; 10]).is_none());
        assert!(dib_pixels(&[40, 0, 0, 0, 1, 2, 3]).is_none(), "잘린 자료");
        assert!(format!("{px:?}").contains("2×1"));
    }
}
