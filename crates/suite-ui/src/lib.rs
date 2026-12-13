//! LiteSuite 공용 GUI 도우미(egui).
//!
//! - 한글 글꼴: 실행 파일에 넣지 않고 OS 글꼴(맑은 고딕 등)을 실행 시 불러와 용량을 줄인다.
//! - 파일 대화상자: Windows는 기본 대화상자(rfd), 그 외는 zenity가 있으면 사용.
//! - "보내기" 메뉴: 다른 모듈로 파일 넘기기 / 바구니에 담기.

use std::path::PathBuf;
use std::sync::Arc;
use suite_core::{basket::Basket, handoff, registry};

pub use eframe;
pub use egui;

mod gpu;
pub mod markdown;

/// 시스템에서 한글 글꼴을 찾아 egui 기본 글꼴 뒤에 대체 글꼴로 등록한다.
pub fn setup_fonts(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());
}

/// 기본 글꼴 + 시스템 한글 글꼴("korean") 정의. 모듈이 글꼴을 더 얹을 때 쓴다.
pub fn font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    if let Some(f) = suite_core::fonts::regular() {
        let mut data = egui::FontData::from_static(f.data);
        data.index = f.index;
        fonts.font_data.insert("korean".into(), Arc::new(data));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push("korean".into());
        }
    }
    fonts
}

/// 모든 모듈 공통 초기화(글꼴, 약간 큰 글자).
pub fn init(ctx: &egui::Context) {
    setup_fonts(ctx);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(8.0, 4.0);
    });
}

/// 모듈 창의 기본 설정. GPU는 [`gpu`] 모듈의 가벼운 설정을 쓴다.
pub fn native_options(app_id: &str, size: [f32; 2]) -> eframe::NativeOptions {
    let mut options = native_options_basic(app_id, size);
    gpu::configure(&mut options.wgpu_options);
    options
}

/// GPU 장치를 미리 만들지 않는 기본 설정. 렌더러를 직접 고르는 모듈(OpenGL을 쓰는 플레이어)용.
pub fn native_options_basic(app_id: &str, size: [f32; 2]) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(size)
            .with_min_inner_size([320.0, 200.0])
            .with_drag_and_drop(true)
            .with_app_id(app_id),
        // 창 위치·크기 기억은 eframe 저장소를 쓰지 않고 가볍게 유지
        persist_window: false,
        ..Default::default()
    }
}

/// True when `key` was pressed this frame with Ctrl/Cmd and Shift exactly as given.
/// Checks each key event's own modifiers: `InputState::modifiers` is the state at the end
/// of the frame, which misses a shortcut whose modifier was released in the same frame.
pub fn shortcut(i: &egui::InputState, command: bool, shift: bool, key: egui::Key) -> bool {
    i.events.iter().any(|e| {
        matches!(e, egui::Event::Key { key: k, pressed: true, modifiers, .. }
            if *k == key && modifiers.command == command && modifiers.shift == shift)
    })
}

/// 창 제목을 바꾼다. **바뀌었을 때만** 창에 알린다.
///
/// 창 명령은 보낼 때마다 "다시 그려라"를 함께 부른다. 그래서 프레임마다 제목을 보내면 가만히 둔 창도
/// 쉬지 않고 화면을 다시 그린다(유휴 CPU·GPU 사용). 제목은 이 함수로만 바꾼다.
pub fn set_title(ctx: &egui::Context, title: &str) {
    let id = egui::Id::unique("suite_window_title");
    let changed = ctx.data_mut(|d| {
        let cur = d.get_temp_mut_or_default::<String>(id);
        if cur.as_str() == title {
            false
        } else {
            *cur = title.to_owned();
            true
        }
    });
    if changed {
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.to_owned()));
    }
}

/// 이번 프레임에 끌어다 놓은 파일 경로들.
pub fn dropped_files(ctx: &egui::Context) -> Vec<PathBuf> {
    ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect())
}

/// 파일을 끌고 들어오는 중인지(오버레이 표시용).
pub fn is_hovering_files(ctx: &egui::Context) -> bool {
    ctx.input(|i| !i.raw.hovered_files.is_empty())
}

/// 파일을 끌고 있을 때 화면 위에 안내 문구를 그린다.
pub fn drop_overlay(ctx: &egui::Context, text: &str) {
    drop_overlay_when(ctx, is_hovering_files(ctx), text);
}

/// 끌고 있는 중인지를 부르는 쪽이 아는 경우(창의 끌어 놓기를 직접 받는 모듈)의 안내 문구.
pub fn drop_overlay_when(ctx: &egui::Context, hovering: bool, text: &str) {
    if !hovering {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop_overlay")));
    let rect = ctx.content_rect();
    painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(160));
    painter.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(24.0), egui::Color32::WHITE);
}

/// 파일 대화상자.
pub mod dialog {
    use std::path::PathBuf;

    pub type Filter<'a> = (&'a str, &'a [&'a str]);

    #[cfg(windows)]
    fn rfd_with(filters: &[Filter]) -> rfd::FileDialog {
        let mut d = rfd::FileDialog::new();
        for (name, exts) in filters {
            d = d.add_filter(*name, exts);
        }
        d
    }

    pub fn pick_files(filters: &[Filter]) -> Vec<PathBuf> {
        #[cfg(windows)]
        {
            rfd_with(filters).pick_files().unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            zenity(&["--file-selection", "--multiple", "--separator=\n"], filters)
        }
    }

    pub fn pick_file(filters: &[Filter]) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            rfd_with(filters).pick_file()
        }
        #[cfg(not(windows))]
        {
            zenity(&["--file-selection"], filters).into_iter().next()
        }
    }

    pub fn pick_folder() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            rfd::FileDialog::new().pick_folder()
        }
        #[cfg(not(windows))]
        {
            zenity(&["--file-selection", "--directory"], &[]).into_iter().next()
        }
    }

    pub fn save_file(default_name: &str, filters: &[Filter]) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            rfd_with(filters).set_file_name(default_name).save_file()
        }
        #[cfg(not(windows))]
        {
            let name = format!("--filename={default_name}");
            zenity(&["--file-selection", "--save", "--confirm-overwrite", &name], filters).into_iter().next()
        }
    }

    #[cfg(not(windows))]
    fn zenity(args: &[&str], filters: &[Filter]) -> Vec<PathBuf> {
        let mut cmd = std::process::Command::new("zenity");
        cmd.args(args);
        for (name, exts) in filters {
            let pats: Vec<String> = exts.iter().map(|e| format!("*.{e}")).collect();
            cmd.arg(format!("--file-filter={name} | {}", pats.join(" ")));
        }
        match cmd.output() {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect(),
            _ => vec![],
        }
    }
}

/// "보내기" 대상.
pub struct SendTarget {
    pub module: &'static str,
    pub sub: Option<&'static str>,
    pub label: &'static str,
}

pub const SEND_TARGETS: &[SendTarget] = &[
    SendTarget { module: "view", sub: None, label: "이미지 뷰어로 열기" },
    SendTarget { module: "imgopt", sub: None, label: "이미지 최적화로 보내기" },
    SendTarget { module: "capture", sub: None, label: "표시·모자이크 넣기" },
    SendTarget { module: "pdf", sub: Some("img2pdf"), label: "PDF로 묶기" },
    SendTarget { module: "pdf", sub: Some("merge"), label: "PDF 병합으로 보내기" },
    SendTarget { module: "zip", sub: Some("compress-gui"), label: "압축하기" },
    SendTarget { module: "media", sub: None, label: "미디어 변환으로 보내기" },
    SendTarget { module: "player", sub: None, label: "플레이어로 재생" },
];

/// 보내기 메뉴 내용. 결과 메시지를 돌려준다.
pub fn send_to_menu(ui: &mut egui::Ui, self_id: &str, files: &[PathBuf], allowed: &[&str]) -> Option<String> {
    let mut msg = None;
    if files.is_empty() {
        ui.label("선택한 파일이 없습니다");
        return None;
    }
    for t in SEND_TARGETS.iter().filter(|t| t.module != self_id || t.sub.is_some()) {
        let key = match t.sub { Some(s) => format!("{}:{s}", t.module), None => t.module.to_string() };
        if !allowed.is_empty() && !allowed.contains(&key.as_str()) && !allowed.contains(&t.module) {
            continue;
        }
        let installed = registry::find_exe(t.module).is_some();
        if ui.add_enabled(installed, egui::Button::new(t.label)).clicked() {
            let r = match t.sub {
                Some(sub) => handoff::send_files_with(t.module, sub, self_id, files),
                None => handoff::send_files(t.module, self_id, files),
            };
            msg = Some(match r {
                Ok(()) => format!("{}개 파일 → {}", files.len(), t.label),
                Err(e) => format!("실패: {e:#}"),
            });
            ui.close();
        }
    }
    ui.separator();
    if ui.button(format!("작업 바구니에 담기 ({}개)", files.len())).clicked() {
        msg = Some(match Basket::add(files, self_id) {
            Ok(n) => format!("바구니에 {n}개 담음"),
            Err(e) => format!("바구니 오류: {e:#}"),
        });
        ui.close();
    }
    msg
}

/// 짧게 보였다 사라지는 상태 메시지.
#[derive(Default)]
pub struct Toast {
    text: String,
    until: f64,
}

impl Toast {
    pub fn show(&mut self, ctx: &egui::Context, text: impl Into<String>) {
        self.text = text.into();
        self.until = ctx.input(|i| i.time) + 4.0;
        ctx.request_repaint();
    }

    pub fn ui(&self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if self.text.is_empty() || now > self.until {
            return;
        }
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -36.0])
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    // 가운데 정렬된 영역은 지난 프레임 너비로 줄바꿈되므로 글자 너비를 직접 정한다
                    let natural = egui::WidgetText::from(self.text.as_str()).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body).size().x;
                    let max = ctx.content_rect().width() * 0.8;
                    ui.set_min_width(natural.min(max));
                    ui.set_max_width(max);
                    ui.label(&self.text);
                });
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}

/// 이미지(RGBA8)를 텍스처로.
pub fn texture_from_rgba(ctx: &egui::Context, name: &str, w: u32, h: u32, rgba: &[u8]) -> egui::TextureHandle {
    let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba);
    ctx.load_texture(name, img, egui::TextureOptions::LINEAR)
}

#[cfg(windows)]
fn wide(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// 탐색기에서 파일 위치 열기(파일이면 선택 상태로, 폴더면 그 폴더를 연다).
pub fn reveal(path: &std::path::Path) {
    if path.is_file() {
        select_in_folder(path);
    } else {
        open_default(path);
    }
}

/// 들어 있는 폴더를 열고 이 항목(파일이든 폴더든)을 선택해 보인다.
pub fn select_in_folder(path: &std::path::Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
        // 셸에 경로를 그대로 넘긴다(명령줄을 거치지 않으므로 이름에 쉼표·따옴표·& 가 있어도 된다)
        let w = wide(path);
        let shown = unsafe {
            let item = ILCreateFromPathW(w.as_ptr());
            // 항목을 하나도 주지 않으면 `item` 자신을 부모 폴더에서 선택한다
            let ok = !item.is_null() && SHOpenFolderAndSelectItems(item, 0, std::ptr::null(), 0) >= 0;
            if !item.is_null() {
                ILFree(item);
            }
            ok
        };
        if !shown {
            if let Some(dir) = path.parent() {
                open_default(dir);
            }
        }
    }
    #[cfg(not(windows))]
    {
        open_default(path.parent().unwrap_or(path));
    }
}

/// 파일을 OS 기본 프로그램으로 열기(폴더면 탐색기로).
pub fn open_default(path: &std::path::Path) {
    #[cfg(windows)]
    {
        // `cmd /C start`를 쓰지 않는다: 이름에 & 나 ^ 가 든 파일이 명령으로 풀릴 수 있다
        let w = wide(path);
        unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(std::ptr::null_mut(), std::ptr::null(), w.as_ptr(), std::ptr::null(), std::ptr::null(), windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL);
        }
    }
    #[cfg(not(windows))]
    {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let _ = std::process::Command::new(opener).arg(path).spawn();
    }
}

/// 진행률 막대 + 현재 항목 + 취소 버튼. 취소를 누르면 true.
pub fn progress_ui(ui: &mut egui::Ui, fraction: f32, current: &str) -> bool {
    ui.add(egui::ProgressBar::new(fraction).show_percentage().animate(true));
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(egui::RichText::new(current).small().weak()).truncate());
    });
    ui.button("취소").clicked()
}
