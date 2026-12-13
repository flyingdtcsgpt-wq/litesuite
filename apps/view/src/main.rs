#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-view — LiteSuite 이미지 뷰어.
//!
//! 단축키: ←/→·PgUp/PgDn·휠 이전/다음, Ctrl+휠·+/- 확대/축소, 0 화면 맞춤, 1 원본 크기,
//! R/Shift+R 회전, C 자르기, I 정보(EXIF), O 최적화로 보내기, P PDF로 묶기, B 바구니,
//! Ctrl+S 회전·자르기 결과 저장, F11/Enter 전체 화면, Esc 닫기.

mod loader;

use loader::Loader;
use std::path::{Path, PathBuf};
use suite_core::{catalog::IMAGE_EXTS, fsutil, handoff::LaunchArgs, settings};
use suite_ui::{dialog, egui, Toast};

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq)]
#[serde(default)]
struct ViewSettings {
    /// true: 휠 = 이전/다음 (Ctrl+휠 = 확대), false: 휠 = 확대
    wheel_navigates: bool,
    show_info: bool,
    dark_background: bool,
}

impl Default for ViewSettings {
    fn default() -> Self {
        ViewSettings { wheel_navigates: true, show_info: false, dark_background: true }
    }
}

const USAGE: &str = "\
lite-view — LiteSuite 이미지 뷰어

  lite-view [그림...]                     하나만 주면 같은 폴더의 그림을 넘겨 본다

  ←/→ · PgUp/PgDn · 휠   이전/다음          Ctrl+휠 · + / -   확대/축소
  0 화면 맞춤 · 1 원본 크기                  R / Shift+R       회전
  C 자르기 · Ctrl+S 결과 저장                I 정보(EXIF)
  O 최적화로 보내기 · P PDF로 묶기 · B 바구니   F11 / Enter 전체 화면 · Esc 닫기
";

fn main() {
    suite_core::help_if_asked("lite-view", USAGE);
    let args = LaunchArgs::from_env();
    let files = args.files();
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 이미지 뷰어",
        suite_ui::native_options("litesuite-view", [1100.0, 760.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(Viewer::new(files)))
        }),
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Zoom {
    Fit,
    Scale(f32),
}

/// 화면에 올라가 있는 텍스처.
struct Shown {
    path: PathBuf,
    tex: egui::TextureHandle,
    /// 원본 해상도인지(아니면 화면 크기 미리보기)
    full: bool,
}

struct Viewer {
    list: Vec<PathBuf>,
    index: usize,
    loader: Loader,
    texture: Option<Shown>,
    zoom: Zoom,
    pan: egui::Vec2,
    /// 시계 방향 90° 회전 횟수(보기 상태, Ctrl+S로 저장)
    quarter_turns: u8,
    crop_mode: bool,
    /// 자르기 영역(회전한 뒤의 원본 픽셀 좌표). 표시용 텍스처 해상도와는 무관하다
    crop: Option<egui::Rect>,
    crop_drag_start: Option<egui::Pos2>,
    settings: ViewSettings,
    toast: Toast,
    fullscreen: bool,
    /// 마지막으로 계산한 '화면 맞춤' 배율(맞춤 상태에서 확대 시작점)
    last_fit_scale: f32,
}

impl Viewer {
    fn new(files: Vec<PathBuf>) -> Viewer {
        let mut v = Viewer {
            list: vec![],
            index: 0,
            loader: Loader::new(),
            texture: None,
            zoom: Zoom::Fit,
            pan: egui::Vec2::ZERO,
            quarter_turns: 0,
            crop_mode: false,
            crop: None,
            crop_drag_start: None,
            settings: settings::load("view"),
            toast: Toast::default(),
            fullscreen: false,
            last_fit_scale: 1.0,
        };
        v.open(files);
        v
    }

    /// 파일 1개면 같은 폴더의 이미지들을 탐색 목록으로, 여러 개면 그 목록만.
    fn open(&mut self, files: Vec<PathBuf>) {
        let files: Vec<PathBuf> = files.into_iter().filter(|f| f.is_dir() || is_image(f)).collect();
        match files.as_slice() {
            [] => {}
            [one] if one.is_dir() => {
                self.list = fsutil::list_files_with_ext(one, IMAGE_EXTS);
                self.index = 0;
            }
            [one] => {
                let dir = one.parent().unwrap_or(Path::new("."));
                self.list = fsutil::list_files_with_ext(dir, IMAGE_EXTS);
                self.index = self.list.iter().position(|p| same_file(p, one)).unwrap_or_else(|| {
                    self.list.insert(0, one.clone());
                    0
                });
            }
            many => {
                self.list = many.iter().filter(|p| p.is_file()).cloned().collect();
                self.index = 0;
            }
        }
        self.reset_view();
    }

    fn current(&self) -> Option<&PathBuf> {
        self.list.get(self.index)
    }

    fn reset_view(&mut self) {
        self.zoom = Zoom::Fit;
        self.pan = egui::Vec2::ZERO;
        self.quarter_turns = 0;
        self.crop_mode = false;
        self.crop = None;
    }

    fn go(&mut self, delta: isize) {
        if self.list.is_empty() {
            return;
        }
        let n = self.list.len() as isize;
        self.index = ((self.index as isize + delta).rem_euclid(n)) as usize;
        self.reset_view();
    }

    fn go_to(&mut self, i: usize) {
        if i < self.list.len() {
            self.index = i;
            self.reset_view();
        }
    }

    fn send(&mut self, ctx: &egui::Context, module: &str, sub: Option<&str>) {
        let Some(cur) = self.current().cloned() else { return };
        let r = match sub {
            Some(s) => suite_core::handoff::send_files_with(module, s, "view", &[cur]),
            None => suite_core::handoff::send_files(module, "view", &[cur]),
        };
        self.toast.show(ctx, match r {
            Ok(()) => "보냈습니다".to_string(),
            Err(e) => format!("{e:#}"),
        });
    }

    /// 회전·자르기를 원본 해상도로 적용해 저장. `overwrite`가 아니면 새 이름.
    fn save_edit(&mut self, ctx: &egui::Context, overwrite: bool) {
        let Some(path) = self.current().cloned() else { return };
        if self.loader.get(&path).is_none() {
            return;
        }
        let crop = self.crop.map(|r| [r.min.x, r.min.y, r.width(), r.height()]);
        let target = if overwrite {
            path.clone()
        } else {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let ext = path.extension().unwrap_or_default().to_string_lossy();
            match dialog::save_file(&format!("{stem}_편집.{ext}"), &[("이미지", IMAGE_EXTS)]) {
                Some(p) => p,
                None => return,
            }
        };
        match loader::save_edited(&path, &target, self.quarter_turns, crop) {
            Ok(()) => {
                self.toast.show(ctx, format!("저장: {}", target.display()));
                self.loader.invalidate(&target);
                if target != path {
                    let dir_same = target.parent() == path.parent();
                    if dir_same {
                        self.list.insert(self.index + 1, target);
                    }
                }
                self.texture = None;
                self.reset_view();
            }
            Err(e) => self.toast.show(ctx, format!("저장 실패: {e:#}")),
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        use egui::Key;
        // Each key's own modifiers: the end-of-frame state misses a quick Ctrl+S.
        let pressed: Vec<(Key, egui::Modifiers)> = ctx.input(|i| {
            i.events.iter().filter_map(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            }).collect()
        });
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        for (k, mods) in pressed {
            match k {
                Key::ArrowRight | Key::PageDown | Key::Space => self.go(1),
                Key::ArrowLeft | Key::PageUp | Key::Backspace => self.go(-1),
                Key::Home => self.go_to(0),
                Key::End => self.go_to(self.list.len().saturating_sub(1)),
                Key::Num0 | Key::F => self.zoom = Zoom::Fit,
                Key::Num1 => { self.zoom = Zoom::Scale(1.0); self.pan = egui::Vec2::ZERO; }
                Key::Plus | Key::Equals => self.zoom_by(1.25, None),
                Key::Minus => self.zoom_by(0.8, None),
                Key::R if mods.shift => { self.quarter_turns = (self.quarter_turns + 3) % 4; self.crop = None; }
                Key::R => { self.quarter_turns = (self.quarter_turns + 1) % 4; self.crop = None; }
                Key::C => { self.crop_mode = !self.crop_mode; if !self.crop_mode { self.crop = None; } }
                Key::I => { self.settings.show_info = !self.settings.show_info; let _ = settings::save("view", &self.settings); }
                Key::O => self.send(ctx, "imgopt", None),
                Key::P => self.send(ctx, "pdf", Some("img2pdf")),
                Key::B => {
                    if let Some(c) = self.current().cloned() {
                        let msg = match suite_core::basket::Basket::add(&[c], "view") {
                            Ok(n) => format!("바구니에 {n}개 담음"),
                            Err(e) => format!("{e:#}"),
                        };
                        self.toast.show(ctx, msg);
                    }
                }
                Key::S if mods.command => self.save_edit(ctx, mods.shift),
                Key::F11 | Key::Enter => {
                    self.fullscreen = !self.fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
                }
                Key::Escape => {
                    if self.crop_mode {
                        self.crop_mode = false;
                        self.crop = None;
                    } else if self.fullscreen {
                        self.fullscreen = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                    } else {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                _ => {}
            }
        }
    }

    fn zoom_by(&mut self, factor: f32, _anchor: Option<egui::Pos2>) {
        let cur = match self.zoom { Zoom::Scale(s) => s, Zoom::Fit => self.last_fit_scale };
        self.zoom = Zoom::Scale((cur * factor).clamp(0.02, 40.0));
    }
}

fn is_image(p: &Path) -> bool {
    IMAGE_EXTS.contains(&fsutil::ext_lower(p).as_str())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

mod ui;
