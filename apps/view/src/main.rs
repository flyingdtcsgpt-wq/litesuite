#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-view — LiteSuite 이미지 뷰어.
//!
//! 그림 파일과 폴더, 그리고 압축 파일(ZIP·7Z·RAR·TAR, 만화책 묶음 CBZ·CBR·CB7·CBT)을 연다.
//! 압축 파일은 풀지 않고 안의 그림을 폴더처럼 넘겨 본다.
//! 카메라 RAW(ARW·CR2·CR3·NEF·DNG 등), 포토샵(PSD·PSB), 일러스트레이터(AI) 파일도 그림처럼 본다.
//!
//! 단축키: ←/→·PgUp/PgDn·휠 이전/다음, Ctrl+휠·+/- 확대/축소, 0 화면 맞춤, 1 원본 크기,
//! R/Shift+R 회전, C 자르기, I 정보(EXIF), O 최적화로 보내기, P PDF로 묶기, B 바구니,
//! Ctrl+S 회전·자르기 결과 저장, E 압축 속 그림 꺼내기, [ / ] 이전·다음 압축 파일,
//! F11/Enter 전체 화면, Esc 닫기.

mod ai;
mod loader;
mod raw;
mod source;
mod tone;

use loader::Loader;
use source::{Kind, Pack, Src};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use suite_core::{
    catalog::{IMAGE_EXTS, VIEWABLE_EXTS},
    fsutil,
    handoff::LaunchArgs,
    settings,
};
use suite_ui::{dialog, egui, Toast};

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq)]
#[serde(default)]
struct ViewSettings {
    /// true: 휠 = 이전/다음 (Ctrl+휠 = 확대), false: 휠 = 확대
    wheel_navigates: bool,
    show_info: bool,
    dark_background: bool,
    /// 카메라 미리보기가 작은 RAW는 확대할 때 센서 자료를 현상해서 보여 준다
    raw_develop: bool,
}

impl Default for ViewSettings {
    fn default() -> Self {
        ViewSettings { wheel_navigates: true, show_info: false, dark_background: true, raw_develop: true }
    }
}

const USAGE: &str = "\
lite-view — LiteSuite 이미지 뷰어

  lite-view [그림...]                     하나만 주면 같은 폴더의 그림을 넘겨 본다
  lite-view 묶음.zip                      압축 파일 속 그림을 풀지 않고 넘겨 본다
                                         (zip 7z rar tar tar.gz … 와 만화책 cbz cbr cb7 cbt, 암호 걸린 것도)
  lite-view 사진.ARW | 시안.psd | 로고.ai   카메라 RAW(arw cr2 cr3 nef dng raf orf rw2 …), 포토샵, 일러스트레이터

  ←/→ · PgUp/PgDn · 휠   이전/다음          Ctrl+휠 · + / -   확대/축소
  0 화면 맞춤 · 1 원본 크기                  R / Shift+R       회전
  C 자르기 · Ctrl+S 결과 저장                I 정보(EXIF)
  O 최적화로 보내기 · P PDF로 묶기 · B 바구니   F11 / Enter 전체 화면 · Esc 닫기
  E 압축 속 그림 꺼내기                      [ / ]  이전 · 다음 압축 파일
";

fn main() {
    // RAW 현상은 이 프로그램을 한 번 더 띄워서 시킨다(raw.rs). 창을 만들기 전에 가로챈다
    let mut argv = std::env::args_os().skip(1);
    if argv.next().is_some_and(|a| a == "--raw-helper") {
        let mode = argv.next().unwrap_or_default().to_string_lossy().into_owned();
        raw::helper_main(&mode, Path::new(&argv.next().unwrap_or_default()));
    }
    suite_core::help_if_asked("lite-view", USAGE);
    let args = LaunchArgs::from_env();
    let files = args.files();
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 이미지 뷰어",
        suite_ui::native_options("litesuite-view", [1100.0, 760.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(Viewer::new(files, cc.egui_ctx.clone())))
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
    src: Src,
    tex: egui::TextureHandle,
    /// 원본 해상도인지(아니면 화면 크기 미리보기)
    full: bool,
}

/// 뒤에서 만든 그림 목록(압축 파일은 목록을 읽는 데 시간이 걸릴 수 있다).
struct Opened {
    inputs: Vec<PathBuf>,
    list: Vec<Src>,
    /// 열지 못한 압축 파일과 이유
    failed: Vec<(PathBuf, String)>,
    /// 암호가 있어야 목록이 보이는 압축 파일(넣은 암호가 틀렸으면 true)
    locked: Option<(PathBuf, bool)>,
    /// 그림이 하나도 없는 압축 파일
    empty: Vec<PathBuf>,
}

struct Opening {
    rx: mpsc::Receiver<Opened>,
    name: String,
    /// 이전·다음 압축 파일로 넘어가는 중이면 (방향, 남은 시도 횟수): 그림이 없는 압축 파일은 건너뛴다
    step: Option<(isize, usize)>,
}

enum PromptFor {
    /// 목록부터 잠긴 압축 파일: 암호를 받아 다시 연다. 그만두면 나머지만 연다
    Open { opened: Opened, path: PathBuf },
    /// 이름은 보이고 내용만 잠긴 압축 파일
    Pack(Arc<Pack>),
}

struct Prompt {
    target: PromptFor,
    text: String,
    wrong: bool,
    focus: bool,
}

struct Viewer {
    ctx: egui::Context,
    list: Vec<Src>,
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
    opening: Option<Opening>,
    prompt: Option<Prompt>,
    /// 이번 실행에서 넣은 암호(압축 파일별). 같은 파일을 다시 열 때 다시 묻지 않는다
    passwords: HashMap<PathBuf, String>,
    /// 암호 입력을 그만둔 압축 파일. 다시 묻지 않고, 화면을 누르면 다시 묻는다
    declined: HashSet<u64>,
}

impl Viewer {
    fn new(files: Vec<PathBuf>, ctx: egui::Context) -> Viewer {
        let mut v = Viewer {
            ctx,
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
            opening: None,
            prompt: None,
            passwords: HashMap::new(),
            declined: HashSet::new(),
        };
        v.loader.set_options(loader::Options { raw_develop: v.settings.raw_develop });
        v.open(files);
        v
    }

    /// 그림 1개면 같은 폴더의 그림들을 탐색 목록으로, 여러 개면 그 목록만.
    /// 압축 파일이 끼어 있으면 그 안의 그림들을 목록에 넣는다(목록은 뒤에서 읽는다).
    fn open(&mut self, files: Vec<PathBuf>) {
        let given = files.len();
        let inputs: Vec<PathBuf> = files.into_iter().filter(|f| f.is_dir() || source::is_image(f) || source::is_archive(f)).collect();
        if inputs.is_empty() {
            if given > 0 {
                self.toast.show(&self.ctx, "열 수 있는 그림이나 압축 파일이 아닙니다");
            }
            return;
        }
        if inputs.iter().any(|f| f.is_file() && !source::is_image(f)) {
            self.open_in_background(inputs, None);
            return;
        }
        self.opening = None;
        self.prompt = None;
        match inputs.as_slice() {
            [one] if one.is_dir() => {
                self.list = files_of(fsutil::list_files_with_ext(one, VIEWABLE_EXTS));
                self.index = 0;
            }
            [one] => {
                let dir = one.parent().unwrap_or(Path::new("."));
                let siblings = fsutil::list_files_with_ext(dir, VIEWABLE_EXTS);
                let at = siblings.iter().position(|p| same_file(p, one));
                self.list = files_of(siblings);
                self.index = at.unwrap_or_else(|| {
                    self.list.insert(0, Src::File(one.clone()));
                    0
                });
            }
            many => {
                self.list = files_of(many.iter().filter(|p| p.is_file()).cloned().collect());
                self.index = 0;
            }
        }
        self.reset_view();
    }

    fn open_in_background(&mut self, inputs: Vec<PathBuf>, step: Option<(isize, usize)>) {
        let name = inputs.iter().find(|f| f.is_file() && !source::is_image(f)).and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy().into_owned();
        let passwords = self.passwords.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(build_list(inputs, &passwords));
            ctx.request_repaint();
        });
        self.prompt = None;
        self.opening = Some(Opening { rx, name, step });
    }

    /// 뒤에서 만든 목록이 왔는지 본다.
    fn poll_opening(&mut self) {
        let Some(op) = &self.opening else { return };
        let Ok(opened) = op.rx.try_recv() else { return };
        let step = op.step;
        self.opening = None;
        if let Some((path, wrong)) = opened.locked.clone() {
            self.prompt = Some(Prompt { target: PromptFor::Open { opened, path }, text: String::new(), wrong, focus: true });
            return;
        }
        self.apply_opened(opened, step);
    }

    fn apply_opened(&mut self, opened: Opened, step: Option<(isize, usize)>) {
        let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if opened.list.is_empty() {
            // 이전·다음 압축 파일로 넘어가던 중이면 그림이 없는 것은 건너뛴다
            if let (Some((delta, tries)), [only]) = (step, opened.inputs.as_slice()) {
                if tries > 0 && self.step_pack_from(only, delta, tries - 1) {
                    return;
                }
            }
            let msg = match (opened.failed.first(), opened.empty.first()) {
                (Some((p, why)), _) => format!("{}: {why}", name(p)),
                (None, Some(p)) => format!("{}: 그림이 들어 있지 않습니다", name(p)),
                (None, None) => "열 수 있는 그림이 없습니다".to_string(),
            };
            self.toast.show(&self.ctx, msg);
            return;
        }
        self.list = opened.list;
        self.index = 0;
        self.texture = None;
        self.reset_view();
        if let Some((p, why)) = opened.failed.first() {
            self.toast.show(&self.ctx, format!("{}: {why}", name(p)));
        }
    }

    fn current(&self) -> Option<&Src> {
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

    /// 같은 폴더의 이전·다음 압축 파일을 연다.
    fn go_pack(&mut self, delta: isize) {
        let Some(path) = self.current().and_then(|c| c.pack()).map(|p| p.path.clone()) else {
            self.toast.show(&self.ctx, "압축 파일을 보고 있을 때 쓸 수 있습니다");
            return;
        };
        let count = source::sibling_archives(&path).len();
        if !self.step_pack_from(&path, delta, count) {
            self.toast.show(&self.ctx, "같은 폴더에 다른 압축 파일이 없습니다");
        }
    }

    /// `from` 옆(방향 `delta`)의 압축 파일을 연다. 없으면 false.
    fn step_pack_from(&mut self, from: &Path, delta: isize, tries: usize) -> bool {
        let siblings = source::sibling_archives(from);
        let Some(at) = siblings.iter().position(|p| same_file(p, from)) else { return false };
        if siblings.len() < 2 {
            return false;
        }
        let next = siblings[(at as isize + delta).rem_euclid(siblings.len() as isize) as usize].clone();
        self.open_in_background(vec![next], Some((delta, tries)));
        true
    }

    fn send(&mut self, ctx: &egui::Context, module: &str, sub: Option<&str>) {
        let Some(cur) = self.current().cloned() else { return };
        let Some(file) = cur.file().cloned() else {
            self.toast.show(ctx, "압축 파일 속 그림입니다. 먼저 꺼내 주세요 (E)");
            return;
        };
        if cur.kind() != Kind::Image {
            self.toast.show(ctx, "RAW·PSD·AI 파일은 그대로 보낼 수 없습니다. 먼저 JPG·PNG로 저장해 주세요 (R로 돌리거나 C로 자른 뒤 Ctrl+S)");
            return;
        }
        let r = match sub {
            Some(s) => suite_core::handoff::send_files_with(module, s, "view", &[file]),
            None => suite_core::handoff::send_files(module, "view", &[file]),
        };
        self.toast.show(ctx, match r {
            Ok(()) => "보냈습니다".to_string(),
            Err(e) => format!("{e:#}"),
        });
    }

    /// 압축 속 그림을 원래 파일 그대로 꺼내 저장한다.
    fn extract_current(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.current().cloned() else { return };
        let Src::Entry { pack, index } = &cur else {
            self.toast.show(ctx, "압축 파일 속 그림을 볼 때 쓸 수 있습니다");
            return;
        };
        let Some(dst) = dialog::save_file(&cur.name(), &[("이미지", VIEWABLE_EXTS)]) else { return };
        let res = pack.reader.read(*index, &|| false).and_then(|bytes| fsutil::atomic_write(&dst, &bytes));
        self.toast.show(ctx, match res {
            Ok(()) => format!("꺼냈습니다: {}", dst.display()),
            Err(e) => format!("꺼내지 못했습니다: {e:#}"),
        });
    }

    /// 회전·자르기를 원본 해상도로 적용해 저장. `overwrite`가 아니면 새 이름.
    fn save_edit(&mut self, ctx: &egui::Context, overwrite: bool) {
        let Some(cur) = self.current().cloned() else { return };
        let Some(shown) = self.loader.get(&cur) else { return };
        let crop = self.crop.map(|r| [r.min.x, r.min.y, r.width(), r.height()]);
        let kind = cur.kind();
        let target = match (overwrite, cur.file()) {
            (true, Some(_)) if kind != Kind::Image => {
                self.toast.show(ctx, "RAW·PSD·AI 파일은 덮어쓸 수 없습니다. 다른 이름으로 저장하세요 (Ctrl+S)");
                return;
            }
            (true, Some(path)) => path.clone(),
            (true, None) => {
                self.toast.show(ctx, "압축 파일 속 그림은 덮어쓸 수 없습니다. 다른 이름으로 저장하세요 (Ctrl+S)");
                return;
            }
            (false, _) => {
                let name = cur.name();
                let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, "png"));
                // RAW·PSD·AI로는 저장할 수 없다: 사진은 JPG, 투명한 곳이 있을 수 있는 것은 PNG를 권한다
                let ext = match kind {
                    Kind::Image => ext,
                    Kind::Raw => "jpg",
                    Kind::Psd | Kind::Ai => "png",
                };
                match dialog::save_file(&format!("{stem}_편집.{ext}"), &[("이미지", IMAGE_EXTS)]) {
                    Some(p) => p,
                    None => return,
                }
            }
        };
        match loader::save_edited(&cur, &target, self.quarter_turns, crop, (shown.orig_w, shown.orig_h), self.loader.options()) {
            Ok(()) => {
                self.toast.show(ctx, format!("저장: {}", target.display()));
                let saved = Src::File(target.clone());
                self.loader.invalidate(&saved);
                if let Some(path) = cur.file() {
                    if target != *path && target.parent() == path.parent() {
                        self.list.insert(self.index + 1, saved);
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
        // 암호를 묻는 중에는 그 창이 키를 받는다
        if ctx.egui_wants_keyboard_input() || self.prompt.is_some() {
            return;
        }
        for (k, mods) in pressed {
            match k {
                Key::ArrowRight | Key::PageDown | Key::Space => self.go(1),
                Key::ArrowLeft | Key::PageUp | Key::Backspace => self.go(-1),
                Key::Home => self.go_to(0),
                Key::End => self.go_to(self.list.len().saturating_sub(1)),
                Key::CloseBracket => self.go_pack(1),
                Key::OpenBracket => self.go_pack(-1),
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
                Key::E => self.extract_current(ctx),
                Key::B => match self.current().map(|c| c.file().cloned()) {
                    Some(Some(file)) => {
                        let msg = match suite_core::basket::Basket::add(&[file], "view") {
                            Ok(n) => format!("바구니에 {n}개 담음"),
                            Err(e) => format!("{e:#}"),
                        };
                        self.toast.show(ctx, msg);
                    }
                    Some(None) => self.toast.show(ctx, "압축 파일 속 그림입니다. 먼저 꺼내 주세요 (E)"),
                    None => {}
                },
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

fn files_of(paths: Vec<PathBuf>) -> Vec<Src> {
    paths.into_iter().map(Src::File).collect()
}

/// 받은 것들을 순서대로 그림 목록으로 만든다: 그림은 그대로, 폴더는 그 안의 그림들, 압축 파일은 그 속의 그림들.
fn build_list(inputs: Vec<PathBuf>, passwords: &HashMap<PathBuf, String>) -> Opened {
    let mut out = Opened { inputs: vec![], list: vec![], failed: vec![], locked: None, empty: vec![] };
    for p in &inputs {
        if p.is_dir() {
            out.list.extend(files_of(fsutil::list_files_with_ext(p, VIEWABLE_EXTS)));
        } else if source::is_image(p) {
            out.list.push(Src::File(p.clone()));
        } else {
            match source::open_pack(p, passwords.get(p).map(String::as_str)) {
                Ok((_, items)) if items.is_empty() => out.empty.push(p.clone()),
                Ok((_, items)) => out.list.extend(items),
                Err(e) => match suite_archive::password_error(&e) {
                    Some(pe) => {
                        if out.locked.is_none() {
                            out.locked = Some((p.clone(), matches!(pe, suite_archive::PasswordError::Wrong) || passwords.contains_key(p)));
                        }
                    }
                    None => out.failed.push((p.clone(), format!("{e:#}"))),
                },
            }
        }
    }
    out.inputs = inputs;
    out
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

mod ui;

#[cfg(test)]
mod tests {
    use super::*;
    use suite_archive::{compress, CompressOptions, Kind, Progress};

    fn png(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::RgbImage::from_pixel(8, 8, image::Rgb([200, 100, 50])).save(path).unwrap();
    }

    fn pack(src: &Path, out: &Path, kind: Kind, password: Option<&str>) {
        compress(&[src.to_path_buf()], out, &CompressOptions { kind, level: 6, password: password.map(String::from) }, &Progress::new()).unwrap();
    }

    /// 그림·폴더·압축 파일을 섞어 열면 준 순서대로 한 목록이 된다. 잠긴 것·그림 없는 것·깨진 것은 따로 알린다.
    #[test]
    fn mixed_inputs_become_one_list() {
        let dir = std::env::temp_dir().join(format!("view-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for name in ["낱장.png", "폴더/b.png", "폴더/a.png", "책/2.png", "책/1.png", "비밀/x.png"] {
            png(&dir.join(name));
        }
        std::fs::create_dir_all(dir.join("글")).unwrap();
        std::fs::write(dir.join("글/메모.txt"), "그림 없음").unwrap();
        pack(&dir.join("책"), &dir.join("책.cbz"), Kind::Zip, None);
        pack(&dir.join("비밀"), &dir.join("비밀.7z"), Kind::SevenZ, Some("열쇠"));
        pack(&dir.join("글"), &dir.join("글.zip"), Kind::Zip, None);
        std::fs::write(dir.join("깨짐.zip"), b"PK\x03\x04 not really a zip").unwrap();
        assert!(source::is_archive(&dir.join("책.cbz")) && !source::is_archive(&dir.join("낱장.png")) && !source::is_archive(&dir.join("글/메모.txt")));

        let inputs: Vec<PathBuf> = ["낱장.png", "책.cbz", "폴더", "비밀.7z", "글.zip", "깨짐.zip"].iter().map(|n| dir.join(n)).collect();
        let mut passwords = HashMap::new();
        let opened = build_list(inputs.clone(), &passwords);
        let names: Vec<String> = opened.list.iter().map(|s| s.name()).collect();
        assert_eq!(names, ["낱장.png", "1.png", "2.png", "a.png", "b.png"]);
        assert_eq!(opened.locked, Some((dir.join("비밀.7z"), false)));
        assert_eq!(opened.empty, [dir.join("글.zip")]);
        assert_eq!(opened.failed.len(), 1);
        assert_eq!(opened.failed[0].0, dir.join("깨짐.zip"));

        // 틀린 암호 → 다시 묻는다, 맞는 암호 → 목록에 들어온다
        passwords.insert(dir.join("비밀.7z"), "아님".to_string());
        assert_eq!(build_list(inputs.clone(), &passwords).locked, Some((dir.join("비밀.7z"), true)));
        passwords.insert(dir.join("비밀.7z"), "열쇠".to_string());
        let opened = build_list(inputs, &passwords);
        assert!(opened.locked.is_none());
        assert_eq!(opened.list.len(), 6);
        assert_eq!(opened.list[5].place(), "비밀.7z › 비밀");

        // 이전·다음 압축 파일 목록(자연 정렬)
        let siblings: Vec<String> = source::sibling_archives(&dir.join("책.cbz")).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(siblings, ["글.zip", "깨짐.zip", "비밀.7z", "책.cbz"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
