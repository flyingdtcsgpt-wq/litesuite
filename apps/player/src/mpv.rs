//! libmpv를 실행 중에 불러 쓰는 얇은 연결(링크 의존 없음 → 엔진이 없어도 창은 뜬다).
//! 화면은 mpv 렌더 API(OpenGL)로 우리 FBO 텍스처에 그리고, egui가 그 텍스처를 보여 준다.

#![allow(non_camel_case_types)]

use anyhow::{anyhow, bail, Result};
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;

type mpv_handle = c_void;
type mpv_render_context = c_void;

pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_INT64: c_int = 4;
pub const FORMAT_DOUBLE: c_int = 5;

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_START_FILE: c_int = 6;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;

const RENDER_PARAM_INVALID: c_int = 0;
const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const RENDER_PARAM_OPENGL_FBO: c_int = 3;
const RENDER_PARAM_FLIP_Y: c_int = 4;
const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
const RENDER_UPDATE_FRAME: u64 = 1;

#[repr(C)]
pub struct mpv_event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
struct mpv_event_end_file {
    reason: c_int,
    error: c_int,
}

#[repr(C)]
struct mpv_render_param {
    type_: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct mpv_opengl_init_params {
    get_proc_address: Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct mpv_opengl_fbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

struct Api {
    _lib: Library,
    create: unsafe extern "C" fn() -> *mut mpv_handle,
    initialize: unsafe extern "C" fn(*mut mpv_handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut mpv_handle),
    set_option_string: unsafe extern "C" fn(*mut mpv_handle, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(*mut mpv_handle, *mut *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(*mut mpv_handle, *const c_char, *const c_char) -> c_int,
    set_property: unsafe extern "C" fn(*mut mpv_handle, *const c_char, c_int, *mut c_void) -> c_int,
    get_property: unsafe extern "C" fn(*mut mpv_handle, *const c_char, c_int, *mut c_void) -> c_int,
    free: unsafe extern "C" fn(*mut c_void),
    wait_event: unsafe extern "C" fn(*mut mpv_handle, f64) -> *mut mpv_event,
    set_wakeup_callback: unsafe extern "C" fn(*mut mpv_handle, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    render_create: unsafe extern "C" fn(*mut *mut mpv_render_context, *mut mpv_handle, *mut mpv_render_param) -> c_int,
    render_set_update_callback: unsafe extern "C" fn(*mut mpv_render_context, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
    render_update: unsafe extern "C" fn(*mut mpv_render_context) -> u64,
    render_render: unsafe extern "C" fn(*mut mpv_render_context, *mut mpv_render_param) -> c_int,
    render_report_swap: unsafe extern "C" fn(*mut mpv_render_context),
    render_free: unsafe extern "C" fn(*mut mpv_render_context),
}

impl Api {
    fn load(path: &Path) -> Result<Api> {
        unsafe {
            let lib = Library::new(path).map_err(|e| anyhow!("libmpv를 불러오지 못했습니다({}): {e}", path.display()))?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| anyhow!("libmpv에 {}이(가) 없습니다: {e}", $name))?
                };
            }
            Ok(Api {
                create: sym!("mpv_create"),
                initialize: sym!("mpv_initialize"),
                terminate_destroy: sym!("mpv_terminate_destroy"),
                set_option_string: sym!("mpv_set_option_string"),
                command: sym!("mpv_command"),
                set_property_string: sym!("mpv_set_property_string"),
                set_property: sym!("mpv_set_property"),
                get_property: sym!("mpv_get_property"),
                free: sym!("mpv_free"),
                wait_event: sym!("mpv_wait_event"),
                set_wakeup_callback: sym!("mpv_set_wakeup_callback"),
                error_string: sym!("mpv_error_string"),
                render_create: sym!("mpv_render_context_create"),
                render_set_update_callback: sym!("mpv_render_context_set_update_callback"),
                render_update: sym!("mpv_render_context_update"),
                render_render: sym!("mpv_render_context_render"),
                render_report_swap: sym!("mpv_render_context_report_swap"),
                render_free: sym!("mpv_render_context_free"),
                _lib: lib,
            })
        }
    }
}

/// 엔진 파일 위치(엔진 폴더 → 실행 폴더 → 시스템)
pub fn locate() -> Option<PathBuf> {
    suite_core::engines::MPV.locate()
}

pub enum Event {
    FileLoaded,
    /// 재생 끝(정상 끝이면 true)
    EndFile { eof: bool, error: Option<String> },
    StartFile,
    Shutdown,
}

pub struct Mpv {
    api: Api,
    handle: *mut mpv_handle,
    render: *mut mpv_render_context,
}

// mpv 핸들은 스레드 안전(API 문서). 렌더 컨텍스트는 GL 스레드(UI 스레드)에서만 쓴다.
unsafe impl Send for Mpv {}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

impl Mpv {
    /// mpv를 만들고 초기화. `options`는 initialize 전에 넣을 설정들.
    pub fn new(lib: &Path, options: &[(&str, String)]) -> Result<Mpv> {
        let api = Api::load(lib)?;
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            bail!("mpv를 만들지 못했습니다");
        }
        let mpv = Mpv { api, handle, render: ptr::null_mut() };
        for (k, v) in options {
            // 모르는 설정은 무시(엔진 버전 차이)
            let _ = mpv.set_option(k, v);
        }
        mpv.check(unsafe { (mpv.api.initialize)(mpv.handle) })?;
        Ok(mpv)
    }

    fn check(&self, code: c_int) -> Result<()> {
        if code >= 0 {
            return Ok(());
        }
        let msg = unsafe { CStr::from_ptr((self.api.error_string)(code)) }.to_string_lossy().into_owned();
        bail!("mpv 오류: {msg}")
    }

    pub fn set_option(&self, name: &str, value: &str) -> Result<()> {
        let (n, v) = (cstr(name), cstr(value));
        self.check(unsafe { (self.api.set_option_string)(self.handle, n.as_ptr(), v.as_ptr()) })
    }

    pub fn command(&self, args: &[&str]) -> Result<()> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(ptr::null());
        self.check(unsafe { (self.api.command)(self.handle, ptrs.as_mut_ptr()) })
    }

    pub fn set_str(&self, name: &str, value: &str) -> Result<()> {
        let (n, v) = (cstr(name), cstr(value));
        self.check(unsafe { (self.api.set_property_string)(self.handle, n.as_ptr(), v.as_ptr()) })
    }

    pub fn set_f64(&self, name: &str, mut value: f64) -> Result<()> {
        let n = cstr(name);
        self.check(unsafe { (self.api.set_property)(self.handle, n.as_ptr(), FORMAT_DOUBLE, &mut value as *mut f64 as *mut c_void) })
    }

    pub fn set_flag(&self, name: &str, value: bool) -> Result<()> {
        let n = cstr(name);
        let mut v: c_int = value as c_int;
        self.check(unsafe { (self.api.set_property)(self.handle, n.as_ptr(), FORMAT_FLAG, &mut v as *mut c_int as *mut c_void) })
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        let n = cstr(name);
        let mut v = 0f64;
        let r = unsafe { (self.api.get_property)(self.handle, n.as_ptr(), FORMAT_DOUBLE, &mut v as *mut f64 as *mut c_void) };
        (r >= 0).then_some(v)
    }

    pub fn get_i64(&self, name: &str) -> Option<i64> {
        let n = cstr(name);
        let mut v = 0i64;
        let r = unsafe { (self.api.get_property)(self.handle, n.as_ptr(), FORMAT_INT64, &mut v as *mut i64 as *mut c_void) };
        (r >= 0).then_some(v)
    }

    pub fn get_flag(&self, name: &str) -> Option<bool> {
        let n = cstr(name);
        let mut v: c_int = 0;
        let r = unsafe { (self.api.get_property)(self.handle, n.as_ptr(), FORMAT_FLAG, &mut v as *mut c_int as *mut c_void) };
        (r >= 0).then_some(v != 0)
    }

    pub fn get_str(&self, name: &str) -> Option<String> {
        let n = cstr(name);
        let mut p: *mut c_char = ptr::null_mut();
        let r = unsafe { (self.api.get_property)(self.handle, n.as_ptr(), FORMAT_STRING, &mut p as *mut *mut c_char as *mut c_void) };
        if r < 0 || p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { (self.api.free)(p as *mut c_void) };
        Some(s)
    }

    /// 쌓인 사건을 모두 꺼낸다(기다리지 않음).
    pub fn events(&self) -> Vec<Event> {
        let mut out = vec![];
        loop {
            let e = unsafe { &*(self.api.wait_event)(self.handle, 0.0) };
            match e.event_id {
                EVENT_NONE => break,
                EVENT_FILE_LOADED => out.push(Event::FileLoaded),
                EVENT_START_FILE => out.push(Event::StartFile),
                EVENT_END_FILE => {
                    let (reason, err) = if e.data.is_null() { (0, 0) } else { unsafe { let d = &*(e.data as *const mpv_event_end_file); (d.reason, d.error) } };
                    let error = (reason == 4).then(|| unsafe { CStr::from_ptr((self.api.error_string)(err)) }.to_string_lossy().into_owned());
                    out.push(Event::EndFile { eof: reason == 0, error });
                }
                EVENT_SHUTDOWN => {
                    out.push(Event::Shutdown);
                    break;
                }
                _ => {}
            }
        }
        out
    }

    /// 사건이 생기면 부를 함수(아무 스레드에서나 불림). `ctx`는 프로그램이 끝날 때까지 살아 있어야 한다.
    pub fn set_wakeup(&self, cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void) {
        unsafe { (self.api.set_wakeup_callback)(self.handle, Some(cb), ctx) }
    }

    /// OpenGL 렌더 컨텍스트 만들기(GL 컨텍스트가 현재인 스레드에서).
    /// `loader`가 있으면 창을 만든 쪽(glutin)과 같은 함수 찾기를 쓴다. mpv는 만드는 동안에만 이를 부른다.
    pub fn init_gl(&mut self, loader: Option<&GetProc>, update_cb: unsafe extern "C" fn(*mut c_void), cb_ctx: *mut c_void) -> Result<()> {
        if !self.render.is_null() {
            return Ok(());
        }
        let api_type = cstr("opengl");
        let mut init = match loader {
            Some(f) => mpv_opengl_init_params { get_proc_address: Some(gl_proc_with), get_proc_address_ctx: &f as *const &GetProc as *mut c_void },
            None => mpv_opengl_init_params { get_proc_address: Some(gl_proc_address), get_proc_address_ctx: ptr::null_mut() },
        };
        let mut params = [
            mpv_render_param { type_: RENDER_PARAM_API_TYPE, data: api_type.as_ptr() as *mut c_void },
            mpv_render_param { type_: RENDER_PARAM_OPENGL_INIT_PARAMS, data: &mut init as *mut _ as *mut c_void },
            mpv_render_param { type_: RENDER_PARAM_INVALID, data: ptr::null_mut() },
        ];
        let mut ctx: *mut mpv_render_context = ptr::null_mut();
        self.check(unsafe { (self.api.render_create)(&mut ctx, self.handle, params.as_mut_ptr()) })?;
        self.render = ctx;
        unsafe { (self.api.render_set_update_callback)(ctx, Some(update_cb), cb_ctx) };
        Ok(())
    }

    /// 새 장면이 있으면 true
    pub fn needs_render(&self) -> bool {
        !self.render.is_null() && unsafe { (self.api.render_update)(self.render) } & RENDER_UPDATE_FRAME != 0
    }

    /// FBO에 현재 장면을 그린다.
    pub fn render_to(&self, fbo: u32, w: i32, h: i32) {
        if self.render.is_null() {
            return;
        }
        let mut f = mpv_opengl_fbo { fbo: fbo as c_int, w, h, internal_format: 0 };
        // 텍스처는 위가 위로 오도록(egui 텍스처 좌표와 맞춤)
        let mut flip: c_int = 0;
        let mut block: c_int = 0;
        let mut params = [
            mpv_render_param { type_: RENDER_PARAM_OPENGL_FBO, data: &mut f as *mut _ as *mut c_void },
            mpv_render_param { type_: RENDER_PARAM_FLIP_Y, data: &mut flip as *mut _ as *mut c_void },
            mpv_render_param { type_: RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: &mut block as *mut _ as *mut c_void },
            mpv_render_param { type_: RENDER_PARAM_INVALID, data: ptr::null_mut() },
        ];
        unsafe {
            (self.api.render_render)(self.render, params.as_mut_ptr());
            (self.api.render_report_swap)(self.render);
        }
    }

    /// 렌더 컨텍스트 해제(GL 컨텍스트가 살아 있을 때)
    pub fn free_gl(&mut self) {
        if !self.render.is_null() {
            unsafe { (self.api.render_free)(self.render) };
            self.render = ptr::null_mut();
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        self.free_gl();
        unsafe { (self.api.terminate_destroy)(self.handle) };
    }
}

// ---- OpenGL 함수 주소 찾기(플랫폼별) ----

struct GlLoader {
    libs: Vec<Library>,
    #[allow(clippy::type_complexity)]
    get: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
}

static GL: std::sync::OnceLock<GlLoader> = std::sync::OnceLock::new();

fn gl_loader() -> &'static GlLoader {
    GL.get_or_init(|| unsafe {
        let mut libs = vec![];
        let mut get = None;
        #[cfg(windows)]
        {
            if let Ok(l) = Library::new("opengl32.dll") {
                get = l.get::<unsafe extern "C" fn(*const c_char) -> *mut c_void>(b"wglGetProcAddress\0").ok().map(|s| *s);
                libs.push(l);
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            // eframe(glutin)이 EGL을 쓰면 EGL로, 아니면 GLX로
            if let Ok(l) = Library::new("libEGL.so.1") {
                let current = l.get::<unsafe extern "C" fn() -> *mut c_void>(b"eglGetCurrentContext\0").ok().map(|f| f());
                if current.is_some_and(|c| !c.is_null()) {
                    get = l.get::<unsafe extern "C" fn(*const c_char) -> *mut c_void>(b"eglGetProcAddress\0").ok().map(|s| *s);
                }
                libs.push(l);
            }
            if get.is_none() {
                if let Ok(l) = Library::new("libGL.so.1") {
                    get = l.get::<unsafe extern "C" fn(*const c_char) -> *mut c_void>(b"glXGetProcAddressARB\0").ok().map(|s| *s);
                    libs.push(l);
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Ok(l) = Library::new("/System/Library/Frameworks/OpenGL.framework/OpenGL") {
                libs.push(l);
            }
        }
        GlLoader { libs, get }
    })
}

/// 창 쪽이 주는 GL 함수 찾기
pub type GetProc = dyn Fn(&CStr) -> *const c_void + Send + Sync;

unsafe extern "C" fn gl_proc_with(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let f = &*(ctx as *const &GetProc);
    let p = f(CStr::from_ptr(name)) as *mut c_void;
    if p.is_null() {
        gl_proc_address(ptr::null_mut(), name)
    } else {
        p
    }
}

unsafe extern "C" fn gl_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let l = gl_loader();
    if let Some(get) = l.get {
        let p = get(name);
        // wglGetProcAddress는 실패 시 0·1·2·3·-1을 돌려줄 수 있다
        if !p.is_null() && !matches!(p as isize, 1 | 2 | 3 | -1) {
            return p;
        }
    }
    let name = CStr::from_ptr(name).to_bytes_with_nul();
    for lib in &l.libs {
        if let Ok(s) = lib.get::<*mut c_void>(name) {
            return *s;
        }
    }
    ptr::null_mut()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 설치된 libmpv가 있으면 실제로 불러 짧은 소리를 끝까지 재생해 본다(없으면 건너뜀).
    #[test]
    fn real_libmpv_plays() {
        let Some(lib) = locate() else {
            eprintln!("libmpv 없음: 건너뜀");
            return;
        };
        let opts: Vec<(&str, String)> = vec![("vo", "null".into()), ("ao", "null".into()), ("idle", "yes".into()), ("config", "no".into()), ("terminal", "no".into())];
        let m = Mpv::new(&lib, &opts).expect("mpv 생성");
        m.command(&["loadfile", "av://lavfi:sine=frequency=440:duration=0.5"]).expect("loadfile");
        let start = std::time::Instant::now();
        let (mut loaded, mut ended) = (false, false);
        while start.elapsed().as_secs() < 10 && !ended {
            for e in m.events() {
                match e {
                    Event::FileLoaded => loaded = true,
                    Event::EndFile { eof, error } => {
                        assert!(error.is_none(), "{error:?}");
                        ended = eof;
                    }
                    _ => {}
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(loaded && ended, "loaded={loaded} ended={ended}");
        // 잘못된 파일은 오류로 끝나야 한다
        m.command(&["loadfile", "/없는/파일.mp4"]).unwrap();
        let start = std::time::Instant::now();
        let mut err = None;
        while start.elapsed().as_secs() < 10 && err.is_none() {
            for e in m.events() {
                if let Event::EndFile { error: Some(x), .. } = e {
                    err = Some(x);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(err.is_some());
    }
}
