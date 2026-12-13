//! 화면 가져오기. 무거운 캡처 라이브러리 대신 OS 기본 기능만 쓴다.
//! - Windows: GDI BitBlt(모든 모니터를 합친 가상 화면), EnumWindows로 창 목록, SendInput으로 휠
//! - Linux X11: GetImage(루트 창), _NET_CLIENT_LIST_STACKING으로 창 목록, XTest로 휠
//! - Wayland: `grim` 명령, macOS: `screencapture` 명령(창 목록·스크롤 캡처 없음)
//!
//! 좌표는 모두 화면의 실제 화소(물리 픽셀) 기준이다.

use anyhow::{bail, Context, Result};
use image::RgbaImage;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> IRect {
        IRect { x, y, w, h }
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    pub fn intersect(&self, o: &IRect) -> Option<IRect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        (x1 > x0 && y1 > y0).then(|| IRect::new(x0, y0, x1 - x0, y1 - y0))
    }
}

#[derive(Clone, Debug)]
pub struct WinInfo {
    pub rect: IRect,
    pub title: String,
}

/// 한 번 찍은 화면 전체
pub struct Shot {
    /// 이미지 (0,0)의 화면 좌표(여러 모니터면 음수일 수 있음)
    pub origin: (i32, i32),
    pub image: RgbaImage,
    /// 맨 위 창부터. 이 프로그램의 창은 빠져 있다.
    pub windows: Vec<WinInfo>,
}

impl Shot {
    /// 화면 좌표 사각형을 잘라낸다(화면 밖은 버림)
    pub fn crop(&self, r: IRect) -> Option<RgbaImage> {
        let full = IRect::new(self.origin.0, self.origin.1, self.image.width() as i32, self.image.height() as i32);
        let r = r.intersect(&full)?;
        Some(image::imageops::crop_imm(&self.image, (r.x - self.origin.0) as u32, (r.y - self.origin.1) as u32, r.w as u32, r.h as u32).to_image())
    }
}

/// 고해상도 화면에서 좌표가 어긋나지 않도록(창을 만들기 전에 부른다)
pub fn prepare() {
    #[cfg(windows)]
    unsafe {
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4. 이미 정해져 있으면 실패해도 괜찮다.
        windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(-4isize as _);
    }
}

/// 모든 모니터를 합친 화면 + 창 목록
pub fn grab_all() -> Result<Shot> {
    imp::grab_all()
}

/// 화면 일부(스크롤 캡처용, 빠르게)
pub fn grab_rect(r: IRect) -> Result<RgbaImage> {
    imp::grab_rect(r)
}

/// (x, y)에서 휠을 아래로 `notches`칸 굴린다
pub fn scroll_down(x: i32, y: i32, notches: i32) -> Result<()> {
    imp::scroll_down(x, y, notches)
}

/// 스크롤 캡처를 멈추라고 Esc를 눌렀는지(창이 숨어 있을 때)
pub fn escape_pressed() -> bool {
    imp::escape_pressed()
}

pub fn can_scroll() -> bool {
    imp::CAN_SCROLL
}

fn bgra_to_rgba(mut data: Vec<u8>, w: u32, h: u32) -> Result<RgbaImage> {
    for px in data.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    RgbaImage::from_raw(w, h, data).context("화면 데이터 크기가 맞지 않습니다")
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, SendInput, INPUT, INPUT_0, MOUSEINPUT};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    pub const CAN_SCROLL: bool = true;

    fn virtual_screen() -> IRect {
        unsafe { IRect::new(GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79)) }
    }

    pub fn grab_rect(r: IRect) -> Result<RgbaImage> {
        if r.w <= 0 || r.h <= 0 {
            bail!("빈 영역");
        }
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            if screen.is_null() {
                bail!("화면 DC를 열 수 없습니다");
            }
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, r.w, r.h);
            let old = SelectObject(mem, bmp as _);
            // SRCCOPY | CAPTUREBLT(겹친 반투명 창까지)
            let ok = BitBlt(mem, 0, 0, r.w, r.h, screen, r.x, r.y, 0x00CC_0020 | 0x4000_0000);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = r.w;
            info.bmiHeader.biHeight = -r.h; // 위에서 아래로
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut buf = vec![0u8; (r.w * r.h * 4) as usize];
            let lines = GetDIBits(mem, bmp, 0, r.h as u32, buf.as_mut_ptr() as *mut c_void, &mut info, 0);
            SelectObject(mem, old);
            DeleteObject(bmp as _);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            if ok == 0 || lines == 0 {
                bail!("화면을 복사하지 못했습니다");
            }
            bgra_to_rgba(buf, r.w as u32, r.h as u32)
        }
    }

    struct Collect {
        me: u32,
        out: Vec<WinInfo>,
    }

    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> i32 {
        let c = &mut *(lp as *mut Collect);
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == c.me {
            return 1;
        }
        // 가상 데스크톱 등으로 숨겨진(cloaked) 창 제외
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(hwnd, 14, &mut cloaked as *mut u32 as *mut c_void, 4);
        if cloaked != 0 {
            return 1;
        }
        let mut rc: RECT = std::mem::zeroed();
        // 그림자 빼고 보이는 테두리(DWMWA_EXTENDED_FRAME_BOUNDS)
        if DwmGetWindowAttribute(hwnd, 9, &mut rc as *mut RECT as *mut c_void, std::mem::size_of::<RECT>() as u32) != 0 {
            GetWindowRect(hwnd, &mut rc);
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w < 20 || h < 20 {
            return 1;
        }
        let mut title = [0u16; 256];
        let n = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
        if title == "Program Manager" {
            return 1;
        }
        c.out.push(WinInfo { rect: IRect::new(rc.left, rc.top, w, h), title });
        1
    }

    fn windows() -> Vec<WinInfo> {
        let mut c = Collect { me: unsafe { GetCurrentProcessId() }, out: vec![] };
        unsafe { EnumWindows(Some(each), &mut c as *mut Collect as LPARAM) };
        c.out
    }

    pub fn grab_all() -> Result<Shot> {
        let v = virtual_screen();
        let image = grab_rect(v)?;
        Ok(Shot { origin: (v.x, v.y), image, windows: windows() })
    }

    pub fn scroll_down(x: i32, y: i32, notches: i32) -> Result<()> {
        unsafe {
            SetCursorPos(x, y);
            let input = INPUT {
                r#type: 0, // INPUT_MOUSE
                Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: (-120 * notches) as u32, dwFlags: 0x0800, time: 0, dwExtraInfo: 0 } },
            };
            if SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) != 1 {
                bail!("휠 입력을 보내지 못했습니다");
            }
        }
        Ok(())
    }

    pub fn escape_pressed() -> bool {
        unsafe { (GetAsyncKeyState(0x1B) as u16 & 0x8000) != 0 }
    }

    #[allow(dead_code)]
    pub fn cursor() -> (i32, i32) {
        let mut p = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut p) };
        (p.x, p.y)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use super::*;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, ImageFormat, MapState, Window};
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    pub const CAN_SCROLL: bool = true;

    fn connect() -> Result<(RustConnection, Window)> {
        let (conn, screen) = x11rb::connect(None).context("X 화면에 연결할 수 없습니다(Wayland라면 grim이 필요합니다)")?;
        let root = conn.setup().roots[screen].root;
        Ok((conn, root))
    }

    fn get_image(conn: &RustConnection, root: Window, r: IRect) -> Result<RgbaImage> {
        let setup = conn.setup();
        let reply = conn.get_image(ImageFormat::Z_PIXMAP, root, r.x as i16, r.y as i16, r.w as u16, r.h as u16, !0)?.reply().context("화면 이미지를 가져오지 못했습니다")?;
        let bpp = setup.pixmap_formats.iter().find(|f| f.depth == reply.depth).map(|f| f.bits_per_pixel).unwrap_or(0);
        if bpp != 32 || setup.image_byte_order != x11rb::protocol::xproto::ImageOrder::LSB_FIRST {
            bail!("지원하지 않는 화면 형식(깊이 {}, {}비트)", reply.depth, bpp);
        }
        bgra_to_rgba(reply.data, r.w as u32, r.h as u32)
    }

    fn atom(conn: &RustConnection, name: &str) -> Option<u32> {
        conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom)
    }

    fn prop32(conn: &RustConnection, w: Window, a: u32, ty: u32) -> Vec<u32> {
        conn.get_property(false, w, a, ty, 0, 4096).ok().and_then(|c| c.reply().ok()).and_then(|r| r.value32().map(|v| v.collect())).unwrap_or_default()
    }

    fn title(conn: &RustConnection, w: Window) -> String {
        if let (Some(net), Some(utf8)) = (atom(conn, "_NET_WM_NAME"), atom(conn, "UTF8_STRING")) {
            if let Some(r) = conn.get_property(false, w, net, utf8, 0, 1024).ok().and_then(|c| c.reply().ok()) {
                if !r.value.is_empty() {
                    return String::from_utf8_lossy(&r.value).into_owned();
                }
            }
        }
        conn.get_property(false, w, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 1024).ok().and_then(|c| c.reply().ok()).map(|r| String::from_utf8_lossy(&r.value).into_owned()).unwrap_or_default()
    }

    fn windows(conn: &RustConnection, root: Window) -> Vec<WinInfo> {
        let me = std::process::id();
        let pid_atom = atom(conn, "_NET_WM_PID");
        let extents = atom(conn, "_NET_FRAME_EXTENTS");
        // 창 관리자가 있으면 쌓인 순서 목록, 없으면 루트의 자식 창들(둘 다 아래→위)
        let mut list = atom(conn, "_NET_CLIENT_LIST_STACKING").map(|a| prop32(conn, root, a, AtomEnum::WINDOW.into())).unwrap_or_default();
        let managed = !list.is_empty();
        if !managed {
            list = conn.query_tree(root).ok().and_then(|c| c.reply().ok()).map(|t| t.children).unwrap_or_default();
        }
        let mut out = vec![];
        for &w in list.iter().rev() {
            if !managed {
                match conn.get_window_attributes(w).ok().and_then(|c| c.reply().ok()) {
                    Some(a) if a.map_state == MapState::VIEWABLE => {}
                    _ => continue,
                }
            }
            if let Some(a) = pid_atom {
                if prop32(conn, w, a, AtomEnum::CARDINAL.into()).first() == Some(&me) {
                    continue;
                }
            }
            let Some(g) = conn.get_geometry(w).ok().and_then(|c| c.reply().ok()) else { continue };
            let Some(t) = conn.translate_coordinates(w, root, 0, 0).ok().and_then(|c| c.reply().ok()) else { continue };
            let (mut x, mut y, mut wd, mut ht) = (t.dst_x as i32, t.dst_y as i32, g.width as i32, g.height as i32);
            if let Some(a) = extents {
                let e = prop32(conn, w, a, AtomEnum::CARDINAL.into());
                if e.len() == 4 {
                    x -= e[0] as i32;
                    y -= e[2] as i32;
                    wd += (e[0] + e[1]) as i32;
                    ht += (e[2] + e[3]) as i32;
                }
            }
            if wd < 20 || ht < 20 {
                continue;
            }
            out.push(WinInfo { rect: IRect::new(x, y, wd, ht), title: title(conn, w) });
        }
        out
    }

    fn wayland_only() -> bool {
        std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var_os("DISPLAY").is_none()
    }

    fn grim() -> Result<RgbaImage> {
        let out = std::process::Command::new("grim").arg("-").output().context("Wayland 화면 캡처에는 grim이 필요합니다")?;
        if !out.status.success() {
            bail!("grim 실패: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(image::load_from_memory(&out.stdout)?.to_rgba8())
    }

    pub fn grab_all() -> Result<Shot> {
        if wayland_only() {
            return Ok(Shot { origin: (0, 0), image: grim()?, windows: vec![] });
        }
        let (conn, root) = connect()?;
        let g = conn.get_geometry(root)?.reply()?;
        let image = get_image(&conn, root, IRect::new(0, 0, g.width as i32, g.height as i32))?;
        Ok(Shot { origin: (0, 0), image, windows: windows(&conn, root) })
    }

    pub fn grab_rect(r: IRect) -> Result<RgbaImage> {
        if wayland_only() {
            let full = grim()?;
            return Ok(image::imageops::crop_imm(&full, r.x.max(0) as u32, r.y.max(0) as u32, r.w as u32, r.h as u32).to_image());
        }
        let (conn, root) = connect()?;
        get_image(&conn, root, r)
    }

    pub fn scroll_down(x: i32, y: i32, notches: i32) -> Result<()> {
        if wayland_only() {
            bail!("Wayland에서는 스크롤 캡처를 할 수 없습니다");
        }
        let (conn, root) = connect()?;
        conn.warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, x as i16, y as i16)?;
        for _ in 0..notches {
            // 버튼 5 = 휠 아래
            conn.xtest_fake_input(4, 5, 0, root, 0, 0, 0)?;
            conn.xtest_fake_input(5, 5, 0, root, 0, 0, 0)?;
        }
        x11rb::wrapper::ConnectionExt::sync(&conn)?;
        Ok(())
    }

    pub fn escape_pressed() -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    pub const CAN_SCROLL: bool = false;

    pub fn grab_all() -> Result<Shot> {
        let tmp = std::env::temp_dir().join(format!("lite-capture-{}.png", std::process::id()));
        let st = std::process::Command::new("screencapture").args(["-x", "-t", "png"]).arg(&tmp).status()?;
        if !st.success() {
            bail!("screencapture 실패(화면 기록 권한을 확인하세요)");
        }
        let image = image::open(&tmp)?.to_rgba8();
        let _ = std::fs::remove_file(&tmp);
        Ok(Shot { origin: (0, 0), image, windows: vec![] })
    }

    pub fn grab_rect(r: IRect) -> Result<RgbaImage> {
        grab_all()?.crop(r).context("영역이 화면 밖입니다")
    }

    pub fn scroll_down(_x: i32, _y: i32, _n: i32) -> Result<()> {
        bail!("macOS에서는 스크롤 캡처를 지원하지 않습니다")
    }

    pub fn escape_pressed() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects() {
        let a = IRect::new(0, 0, 100, 100);
        assert_eq!(a.intersect(&IRect::new(50, 60, 100, 100)), Some(IRect::new(50, 60, 50, 40)));
        assert_eq!(a.intersect(&IRect::new(200, 0, 10, 10)), None);
        assert!(a.contains(99, 0) && !a.contains(100, 0));
        let shot = Shot { origin: (-10, 0), image: RgbaImage::new(30, 20), windows: vec![] };
        assert_eq!(shot.crop(IRect::new(-20, 5, 15, 100)).map(|i| i.dimensions()), Some((5, 15)));
    }
}
