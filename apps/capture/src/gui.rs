//! 화면 캡처 창. 한 창이 단계에 따라 모습을 바꾼다.
//!   처음 화면 → (창 숨김) 화면 찍기 → 전체 화면 선택 덮개 → 편집기
//! 스크롤 캡처는 영역을 고른 뒤 창을 숨기고 휠을 굴리며 이어 찍는다.
//! 창이 숨어 있는 동안에는 eframe이 `App::logic`만 불러 주므로 그쪽에서 일을 진행한다.

use crate::grab::{self, IRect, Shot};
use crate::render::{self, Pos, Rgba, Shape};
use crate::stitch::{Step, Stitcher};
use crate::tiles::Tiles;
use egui::{pos2, vec2, Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke};
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use suite_core::{catalog::IMAGE_EXTS, fsutil, settings};
use suite_ui::{dialog, egui, Toast};

const ID: &str = "capture";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Region,
    Window,
    Full,
    Scroll,
    Ocr,
}

impl Mode {
    pub const ALL: [Mode; 5] = [Mode::Region, Mode::Window, Mode::Full, Mode::Scroll, Mode::Ocr];
    pub fn label(self) -> &'static str {
        match self {
            Mode::Region => "영역",
            Mode::Window => "창",
            Mode::Full => "전체 화면",
            Mode::Scroll => "스크롤",
            Mode::Ocr => "글자 읽기(OCR)",
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Mode::Region => "끌어서 영역을 고르세요 · 클릭하면 그 창 · Esc 취소",
            Mode::Window => "찍을 창을 누르세요 · Esc 취소",
            Mode::Scroll => "스크롤할 영역을 끌어서 고르세요(클릭하면 그 창) · 고른 뒤 자동으로 내려가며 찍습니다 · Esc 취소",
            Mode::Ocr => "글자를 읽을 영역을 끌어서 고르세요 · Esc 취소",
            Mode::Full => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Tool {
    Pen,
    Marker,
    Rect,
    Ellipse,
    Arrow,
    Text,
    Number,
    Mosaic,
    Crop,
}

impl Tool {
    const ALL: [Tool; 9] = [Tool::Pen, Tool::Marker, Tool::Rect, Tool::Ellipse, Tool::Arrow, Tool::Text, Tool::Number, Tool::Mosaic, Tool::Crop];
    fn label(self) -> &'static str {
        match self {
            Tool::Pen => "펜",
            Tool::Marker => "형광펜",
            Tool::Rect => "사각형",
            Tool::Ellipse => "원",
            Tool::Arrow => "화살표",
            Tool::Text => "글자",
            Tool::Number => "번호",
            Tool::Mosaic => "모자이크",
            Tool::Crop => "자르기",
        }
    }
    fn key(self) -> Key {
        match self {
            Tool::Pen => Key::P,
            Tool::Marker => Key::H,
            Tool::Rect => Key::R,
            Tool::Ellipse => Key::E,
            Tool::Arrow => Key::A,
            Tool::Text => Key::T,
            Tool::Number => Key::N,
            Tool::Mosaic => Key::M,
            Tool::Crop => Key::C,
        }
    }
}

const COLORS: [Rgba; 8] = [[230, 40, 40, 255], [250, 140, 20, 255], [250, 220, 0, 255], [40, 180, 70, 255], [30, 120, 240, 255], [150, 60, 220, 255], [20, 20, 20, 255], [255, 255, 255, 255]];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Format {
    Png,
    Jpg,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureSettings {
    save_dir: Option<PathBuf>,
    format: Format,
    auto_copy: bool,
    auto_save: bool,
    delay: u32,
    tool: Tool,
    color: Rgba,
    width: f32,
    text_size: f32,
    ocr_lang: String,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        CaptureSettings {
            save_dir: None,
            format: Format::Png,
            auto_copy: true,
            auto_save: false,
            delay: 0,
            tool: Tool::Rect,
            color: COLORS[0],
            width: 4.0,
            text_size: 28.0,
            ocr_lang: String::new(),
        }
    }
}

impl CaptureSettings {
    fn save_dir(&self) -> PathBuf {
        self.save_dir.clone().unwrap_or_else(|| dirs::picture_dir().or_else(dirs::home_dir).unwrap_or_default().join("LiteSuite 캡처"))
    }
}

enum Msg {
    Shot(Mode, anyhow::Result<Shot>),
    Scrolled(anyhow::Result<RgbaImage>),
    Ocr(anyhow::Result<String>),
}

#[derive(Clone)]
struct Doc {
    base: Arc<RgbaImage>,
    shapes: Vec<Shape>,
}

struct Editor {
    doc: Doc,
    undo: Vec<Doc>,
    redo: Vec<Doc>,
    tiles: Tiles,
    baked: Arc<RgbaImage>,
    /// None이면 창에 맞춤
    zoom: Option<f32>,
    drag: Option<Pos>,
    draft: Option<Shape>,
    crop: Option<(Pos, Pos)>,
    text: Option<(Pos, String)>,
    saved: Option<PathBuf>,
    changed: bool,
    ocr_open: bool,
    ocr_busy: bool,
    ocr_text: String,
}

impl Editor {
    fn new(ctx: &egui::Context, img: RgbaImage) -> Editor {
        let base = Arc::new(img);
        Editor {
            tiles: Tiles::new(ctx, "edit", &base, false),
            baked: base.clone(),
            doc: Doc { base, shapes: vec![] },
            undo: vec![],
            redo: vec![],
            zoom: None,
            drag: None,
            draft: None,
            crop: None,
            text: None,
            saved: None,
            changed: false,
            ocr_open: false,
            ocr_busy: false,
            ocr_text: String::new(),
        }
    }

    fn rebake(&mut self, ctx: &egui::Context) {
        self.baked = Arc::new(render::bake(&self.doc.base, &self.doc.shapes));
        self.tiles = Tiles::new(ctx, "edit", &self.baked, false);
    }

    fn commit(&mut self, ctx: &egui::Context, next: Doc) {
        self.undo.push(std::mem::replace(&mut self.doc, next));
        if self.undo.len() > 60 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.changed = true;
        self.rebake(ctx);
    }

    fn add(&mut self, ctx: &egui::Context, s: Shape) {
        let mut next = self.doc.clone();
        next.shapes.push(s);
        self.commit(ctx, next);
    }

    fn undo(&mut self, ctx: &egui::Context) {
        if let Some(d) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.doc, d));
            self.changed = true;
            self.rebake(ctx);
        }
    }

    fn redo(&mut self, ctx: &egui::Context) {
        if let Some(d) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.doc, d));
            self.changed = true;
            self.rebake(ctx);
        }
    }

    fn size(&self) -> [u32; 2] {
        [self.doc.base.width(), self.doc.base.height()]
    }

    fn next_number(&self) -> u32 {
        self.doc.shapes.iter().filter(|s| matches!(s, Shape::Number { .. })).count() as u32 + 1
    }
}

struct Select {
    shot: Arc<Shot>,
    mode: Mode,
    tiles: Tiles,
    start: Option<(f32, f32)>,
    fitted: bool,
}

enum Stage {
    Home,
    /// 창을 숨기고 찍는 중
    Hidden,
    Select(Box<Select>),
    Scrolling { cancel: Arc<AtomicBool> },
    Edit,
}

pub struct Launch {
    pub mode: Option<Mode>,
    pub shot: Option<Shot>,
    pub open: Option<PathBuf>,
}

pub struct App {
    s: CaptureSettings,
    stage: Stage,
    /// 덮개를 취소하면 돌아갈 단계(처음 화면이 없이 바로 찍기로 시작했으면 끝냄)
    back_to_edit: bool,
    started_direct: bool,
    ed: Option<Editor>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    clipboard: Option<arboard::Clipboard>,
    langs: Option<Vec<crate::ocr::Lang>>,
    toast: Toast,
    pending_toast: Option<String>,
    status: Arc<Mutex<String>>,
}

impl App {
    pub fn new(ctx: &egui::Context, launch: Launch) -> App {
        let (tx, rx) = channel();
        let mut app = App {
            s: settings::load(ID),
            stage: Stage::Home,
            back_to_edit: false,
            started_direct: launch.mode.is_some(),
            ed: None,
            tx,
            rx,
            clipboard: None,
            langs: None,
            toast: Toast::default(),
            pending_toast: None,
            status: Arc::new(Mutex::new(String::new())),
        };
        if let Some(p) = launch.open {
            app.open_image(ctx, &p);
        } else if let (Some(mode), Some(shot)) = (launch.mode, launch.shot) {
            app.got_shot(ctx, mode, shot);
        }
        app
    }

    fn notify(&mut self, ctx: &egui::Context, text: impl Into<String>) {
        self.toast.show(ctx, text);
    }

    fn open_image(&mut self, ctx: &egui::Context, p: &std::path::Path) {
        match image::open(p) {
            Ok(img) => {
                self.ed = Some(Editor::new(ctx, img.to_rgba8()));
                if let Some(e) = &mut self.ed {
                    e.saved = Some(p.to_path_buf());
                }
                self.stage = Stage::Edit;
                self.fit_window(ctx);
            }
            Err(e) => self.notify(ctx, format!("이미지를 열 수 없습니다: {e}")),
        }
    }

    // ───────── 찍기 ─────────

    /// 창을 숨기고(지연 포함) 화면을 찍는다
    fn start_capture(&mut self, ctx: &egui::Context, mode: Mode) {
        if mode == Mode::Scroll && !grab::can_scroll() {
            self.notify(ctx, "이 운영체제에서는 스크롤 캡처를 할 수 없습니다");
            return;
        }
        self.back_to_edit = self.ed.is_some();
        self.stage = Stage::Hidden;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        let (tx, ctx2) = (self.tx.clone(), ctx.clone());
        // 창이 사라지는 효과가 끝날 때까지 조금 기다린다
        let wait = Duration::from_millis(350) + Duration::from_secs(self.s.delay as u64);
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            let _ = tx.send(Msg::Shot(mode, grab::grab_all()));
            ctx2.request_repaint();
        });
    }

    fn got_shot(&mut self, ctx: &egui::Context, mode: Mode, shot: Shot) {
        if mode == Mode::Full {
            let img = shot.image;
            self.finish_capture(ctx, mode, img);
            return;
        }
        let tiles = Tiles::new(ctx, "shot", &shot.image, true);
        self.stage = Stage::Select(Box::new(Select { shot: Arc::new(shot), mode, tiles, start: None, fitted: false }));
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn leave_overlay(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    }

    fn cancel_capture(&mut self, ctx: &egui::Context) {
        if self.ed.is_none() && self.started_direct {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        self.leave_overlay(ctx);
        self.stage = if self.ed.is_some() { Stage::Edit } else { Stage::Home };
        if self.ed.is_some() {
            self.fit_window(ctx);
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(560.0, 470.0)));
        }
    }

    /// 찍은 이미지를 편집기로. 이전 캡처는 되돌리기로 돌아갈 수 있다.
    fn finish_capture(&mut self, ctx: &egui::Context, mode: Mode, img: RgbaImage) {
        self.leave_overlay(ctx);
        match &mut self.ed {
            Some(e) if self.back_to_edit => {
                let next = Doc { base: Arc::new(img), shapes: vec![] };
                e.commit(ctx, next);
                e.saved = None;
                e.zoom = None;
                e.crop = None;
                e.text = None;
            }
            _ => self.ed = Some(Editor::new(ctx, img)),
        }
        self.stage = Stage::Edit;
        self.fit_window(ctx);
        if mode == Mode::Ocr {
            if let Some(e) = &mut self.ed {
                e.ocr_open = true;
            }
            self.run_ocr(ctx);
            return;
        }
        let mut msgs = vec![];
        if self.s.auto_copy && self.copy_image().is_ok() {
            msgs.push("클립보드에 복사".to_string());
        }
        if self.s.auto_save {
            match self.quick_save() {
                Ok(p) => msgs.push(format!("저장: {}", fsutil::ext_lower(&p).to_uppercase()).replace("저장: ", &format!("{} 저장 ", p.file_name().unwrap_or_default().to_string_lossy()))),
                Err(e) => msgs.push(format!("저장 실패: {e:#}")),
            }
        }
        if let Some(e) = &mut self.ed {
            e.changed = false;
        }
        if !msgs.is_empty() {
            self.pending_toast = Some(msgs.join(" · "));
        }
    }

    /// 편집기 창 크기를 이미지에 맞추고 가운데로
    fn fit_window(&mut self, ctx: &egui::Context) {
        let Some(e) = &self.ed else { return };
        let ppp = ctx.input(|i| i.viewport().native_pixels_per_point).unwrap_or(1.0);
        let monitor = ctx.input(|i| i.viewport().monitor_size).unwrap_or(vec2(1600.0, 900.0));
        let [w, h] = e.size();
        let extra = if e.ocr_open { 340.0 } else { 0.0 };
        let want = vec2(w as f32 / ppp + 40.0 + extra, h as f32 / ppp + 120.0);
        let size = vec2(want.x.clamp(1000.0_f32.min(monitor.x * 0.92), monitor.x * 0.92), want.y.clamp(520.0, monitor.y * 0.9));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        let pos = pos2(((monitor.x - size.x) / 2.0).max(0.0), ((monitor.y - size.y) / 2.0 - 20.0).max(0.0));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
    }

    fn start_scroll(&mut self, ctx: &egui::Context, rect: IRect) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.stage = Stage::Scrolling { cancel: cancel.clone() };
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        let (tx, ctx2, status) = (self.tx.clone(), ctx.clone(), self.status.clone());
        std::thread::spawn(move || {
            let r = (|| -> anyhow::Result<RgbaImage> {
                std::thread::sleep(Duration::from_millis(450));
                let mut st = Stitcher::new(grab::grab_rect(rect)?);
                // 휠은 영역 오른쪽 가장자리 근처에서(마우스가 내용 위에 올라가 생기는 변화를 줄임)
                let (cx, cy) = (rect.x + rect.w - 8.max(rect.w / 20), rect.y + rect.h / 2);
                let mut stalls = 0;
                while !cancel.load(Ordering::Relaxed) && !grab::escape_pressed() && st.height() < 30000 && st.frames < 400 {
                    grab::scroll_down(cx, cy, 3)?;
                    std::thread::sleep(Duration::from_millis(420));
                    match st.push(grab::grab_rect(rect)?) {
                        Step::Added(_) => stalls = 0,
                        Step::NoChange => {
                            stalls += 1;
                            if stalls >= 2 {
                                break;
                            }
                        }
                        Step::Lost => break,
                    }
                    *status.lock().unwrap() = format!("{}장 · 높이 {}px", st.frames, st.height());
                }
                Ok(st.finish())
            })();
            let _ = tx.send(Msg::Scrolled(r));
            ctx2.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Shot(mode, Ok(shot)) => self.got_shot(ctx, mode, shot),
                Msg::Shot(_, Err(e)) => {
                    self.cancel_capture(ctx);
                    self.notify(ctx, format!("화면을 찍지 못했습니다: {e:#}"));
                }
                Msg::Scrolled(Ok(img)) => {
                    self.finish_capture(ctx, Mode::Scroll, img);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Msg::Scrolled(Err(e)) => {
                    self.cancel_capture(ctx);
                    self.notify(ctx, format!("스크롤 캡처 실패: {e:#}"));
                }
                Msg::Ocr(r) => {
                    if let Some(e) = &mut self.ed {
                        e.ocr_busy = false;
                        match r {
                            Ok(t) if t.trim().is_empty() => self.pending_toast = Some("읽은 글자가 없습니다".into()),
                            Ok(t) => {
                                e.ocr_text = t.clone();
                                ctx.copy_text(t);
                                self.pending_toast = Some("읽은 글자를 클립보드에 복사했습니다".into());
                            }
                            Err(err) => self.pending_toast = Some(format!("글자 인식 실패: {err:#}")),
                        }
                    }
                }
            }
        }
    }

    // ───────── 내보내기 ─────────

    fn copy_image(&mut self) -> anyhow::Result<()> {
        let Some(e) = &self.ed else { anyhow::bail!("이미지가 없습니다") };
        if self.clipboard.is_none() {
            self.clipboard = Some(arboard::Clipboard::new()?);
        }
        let img = &e.baked;
        self.clipboard.as_mut().unwrap().set_image(arboard::ImageData { width: img.width() as usize, height: img.height() as usize, bytes: std::borrow::Cow::Borrowed(img.as_raw()) })?;
        Ok(())
    }

    fn write_image(img: &RgbaImage, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = fsutil::tmp_sibling(path);
        match fsutil::ext_lower(path).as_str() {
            "jpg" | "jpeg" => {
                let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
                let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 92).encode_image(&rgb)?;
            }
            "webp" | "bmp" => img.save(&tmp)?,
            _ => img.save_with_format(&tmp, image::ImageFormat::Png)?,
        }
        fsutil::replace_file(&tmp, path)
    }

    fn quick_save(&mut self) -> anyhow::Result<PathBuf> {
        let ext = if self.s.format == Format::Jpg { "jpg" } else { "png" };
        let name = format!("캡처 {}.{ext}", chrono::Local::now().format("%Y-%m-%d %H%M%S"));
        let path = fsutil::unique_path(&self.s.save_dir().join(name));
        let Some(e) = &mut self.ed else { anyhow::bail!("이미지가 없습니다") };
        Self::write_image(&e.baked, &path)?;
        e.saved = Some(path.clone());
        e.changed = false;
        Ok(path)
    }

    fn save_as(&mut self) -> anyhow::Result<Option<PathBuf>> {
        let ext = if self.s.format == Format::Jpg { "jpg" } else { "png" };
        let default = format!("캡처 {}.{ext}", chrono::Local::now().format("%Y-%m-%d %H%M%S"));
        let Some(mut path) = dialog::save_file(&default, &[("PNG", &["png"]), ("JPG", &["jpg", "jpeg"])]) else { return Ok(None) };
        if path.extension().is_none() {
            path.set_extension(ext);
        }
        let Some(e) = &mut self.ed else { return Ok(None) };
        Self::write_image(&e.baked, &path)?;
        e.saved = Some(path.clone());
        e.changed = false;
        Ok(Some(path))
    }

    fn run_ocr(&mut self, ctx: &egui::Context) {
        let Some(e) = &mut self.ed else { return };
        if e.ocr_busy {
            return;
        }
        e.ocr_busy = true;
        e.ocr_open = true;
        // 표시를 그리기 전 원본에서 읽는 편이 정확하다
        let img = e.doc.base.clone();
        let lang = self.s.ocr_lang.clone();
        let (tx, ctx2) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Ocr(crate::ocr::recognize(&img, &lang)));
            ctx2.request_repaint();
        });
    }

    // ───────── 처음 화면 ─────────

    fn home_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.add_space(10.0);
        ui.heading("화면 캡처");
        ui.weak("찍은 뒤 바로 표시·모자이크·글자를 넣고 복사하거나 저장합니다.");
        ui.add_space(10.0);
        let mut go = None;
        egui::Grid::new("modes").num_columns(3).spacing([10.0, 10.0]).show(ui, |ui| {
            for (i, m) in Mode::ALL.iter().enumerate() {
                let enabled = *m != Mode::Scroll || grab::can_scroll();
                if ui.add_enabled(enabled, egui::Button::new(RichText::new(m.label()).size(17.0)).min_size(vec2(160.0, 48.0))).clicked() {
                    go = Some(*m);
                }
                if i % 3 == 2 {
                    ui.end_row();
                }
            }
            if ui.add(egui::Button::new(RichText::new("이미지 열어 편집").size(15.0)).min_size(vec2(160.0, 48.0))).clicked() {
                if let Some(p) = dialog::pick_file(&[("이미지", IMAGE_EXTS)]) {
                    self.open_image(&ctx, &p);
                }
            }
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label("찍기 전 기다림");
            for d in [0u32, 3, 5, 10] {
                ui.selectable_value(&mut self.s.delay, d, if d == 0 { "없음".to_string() } else { format!("{d}초") });
            }
        });
        ui.separator();
        self.save_settings_ui(ui);
        ui.separator();
        ui.weak("바로가기 키: lite-capture의 바로 가기를 만들고 대상 끝에 --region(또는 --window, --full, --scroll, --ocr)을 붙인 뒤 [속성 ▸ 바로 가기 키]에서 Ctrl+Alt+A 같은 키를 정하세요.");
        if let Some(m) = go {
            self.start_capture(&ctx, m);
        }
    }

    fn save_settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("저장 폴더");
            if ui.button(self.s.save_dir().display().to_string()).on_hover_text("바꾸기").clicked() {
                if let Some(d) = dialog::pick_folder() {
                    self.s.save_dir = Some(d);
                }
            }
            if ui.small_button("열기").clicked() {
                let d = self.s.save_dir();
                let _ = std::fs::create_dir_all(&d);
                suite_ui::reveal(&d);
            }
        });
        ui.horizontal(|ui| {
            ui.label("형식");
            ui.selectable_value(&mut self.s.format, Format::Png, "PNG");
            ui.selectable_value(&mut self.s.format, Format::Jpg, "JPG");
            ui.separator();
            ui.checkbox(&mut self.s.auto_copy, "찍으면 클립보드에 복사");
            ui.checkbox(&mut self.s.auto_save, "찍으면 바로 저장");
        });
    }

    // ───────── 선택 덮개 ─────────

    fn select_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Stage::Select(sel) = &mut self.stage else { return };
        let (inner, ppp, monitor) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.native_pixels_per_point.unwrap_or(1.0), v.monitor_size)
        });
        // 창 관리자가 전체 화면을 못 해 주는 환경이면 직접 크기를 맞춘다
        if !sel.fitted {
            sel.fitted = true;
            if let (Some(inner), Some(m)) = (inner, monitor) {
                if inner.width() < m.x - 4.0 || inner.height() < m.y - 4.0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(0.0, 0.0)));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(m));
                }
            }
        }
        let win_min = inner.map(|r| r.min).unwrap_or(Pos2::ZERO);
        let (ox, oy) = (sel.shot.origin.0 as f32, sel.shot.origin.1 as f32);
        // 창 안 점(포인트) ↔ 화면 화소
        let to_px = |p: Pos2| ((win_min.x + p.x) * ppp, (win_min.y + p.y) * ppp);
        let to_pt = |x: f32, y: f32| pos2(x / ppp - win_min.x, y / ppp - win_min.y);
        let full = ui.max_rect();
        let resp = ui.allocate_rect(full, Sense::click_and_drag());
        let painter = ui.painter_at(full);
        // 찍어 둔 화면 전체를 제자리에
        let [sw, sh] = sel.tiles.size;
        sel.tiles.paint(&painter, Rect::from_min_max(to_pt(ox, oy), to_pt(ox + sw as f32, oy + sh as f32)));
        let hover = resp.hover_pos().or(ctx.input(|i| i.pointer.latest_pos()));
        let hover_px = hover.map(to_px);
        let hovered_win = hover_px.and_then(|(x, y)| sel.shot.windows.iter().find(|w| w.rect.contains(x as i32, y as i32)));
        let hovered_title = hovered_win.map(|w| w.title.clone()).unwrap_or_default();
        let hovered_win = hovered_win.map(|w| w.rect);
        if resp.drag_started_by(egui::PointerButton::Primary) && sel.mode != Mode::Window {
            // 끌기로 판정되는 건 조금 움직인 뒤라서, 누른 자리에서 시작해야 한다
            sel.start = ctx.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()).map(to_px);
        }
        let drag_rect = match (sel.start, hover_px) {
            (Some((x0, y0)), Some((x1, y1))) if sel.mode != Mode::Window => Some(IRect::new(x0.min(x1).round() as i32, y0.min(y1).round() as i32, (x0 - x1).abs().round() as i32, (y0 - y1).abs().round() as i32)),
            _ => None,
        };
        let shown = drag_rect.filter(|r| r.w > 2 || r.h > 2).or(hovered_win);
        // 어둡게 + 고른 곳만 밝게
        let dim = Color32::from_black_alpha(120);
        match shown {
            Some(r) => {
                let rr = Rect::from_min_max(to_pt(r.x as f32, r.y as f32), to_pt((r.x + r.w) as f32, (r.y + r.h) as f32));
                painter.rect_filled(Rect::from_min_max(full.min, pos2(full.max.x, rr.min.y)), 0.0, dim);
                painter.rect_filled(Rect::from_min_max(pos2(full.min.x, rr.max.y), full.max), 0.0, dim);
                painter.rect_filled(Rect::from_min_max(pos2(full.min.x, rr.min.y), pos2(rr.min.x, rr.max.y)), 0.0, dim);
                painter.rect_filled(Rect::from_min_max(pos2(rr.max.x, rr.min.y), pos2(full.max.x, rr.max.y)), 0.0, dim);
                painter.rect_stroke(rr, 0.0, Stroke::new(2.0, Color32::from_rgb(60, 160, 255)), egui::StrokeKind::Outside);
                let dragging = drag_rect.is_some_and(|d| d.w > 2 || d.h > 2);
                let mut label = format!("{} × {}", r.w, r.h);
                if !dragging && !hovered_title.is_empty() {
                    let t: String = hovered_title.chars().take(60).collect();
                    label = format!("{label}  ·  {t}");
                }
                let at = if rr.min.y > 28.0 { rr.left_top() - vec2(0.0, 6.0) } else { rr.left_top() + vec2(4.0, 22.0) };
                let galley = painter.layout_no_wrap(label, FontId::proportional(14.0), Color32::WHITE);
                let bg = Rect::from_min_size(at - vec2(0.0, galley.size().y), galley.size()).expand(3.0);
                painter.rect_filled(bg, 3.0, Color32::from_black_alpha(190));
                painter.galley(bg.min + vec2(3.0, 3.0), galley, Color32::WHITE);
            }
            None => {
                painter.rect_filled(full, 0.0, dim);
            }
        }
        // 안내
        let hint = sel.mode.hint();
        let g = painter.layout_no_wrap(hint.to_string(), FontId::proportional(16.0), Color32::WHITE);
        let hr = Rect::from_center_size(pos2(full.center().x, full.min.y + 30.0), g.size()).expand2(vec2(12.0, 7.0));
        painter.rect_filled(hr, 6.0, Color32::from_black_alpha(200));
        painter.galley(hr.min + vec2(12.0, 7.0), g, Color32::WHITE);
        // 돋보기
        if let (Some(p), Some((px, py))) = (hover, hover_px) {
            let n: f32 = 15.0;
            let box_size = 135.0;
            let mut at = p + vec2(24.0, 24.0);
            if at.x + box_size > full.max.x {
                at.x = p.x - 24.0 - box_size;
            }
            if at.y + box_size + 20.0 > full.max.y {
                at.y = p.y - 24.0 - box_size - 20.0;
            }
            let dest = Rect::from_min_size(at, vec2(box_size, box_size));
            painter.rect_filled(dest, 0.0, Color32::BLACK);
            sel.tiles.paint_region(&painter, [px.floor() - ox - (n / 2.0).floor(), py.floor() - oy - (n / 2.0).floor(), n, n], dest);
            let c = dest.center();
            let cell = box_size / n;
            let cr = Rect::from_center_size(c, vec2(cell, cell));
            painter.rect_stroke(cr, 0.0, Stroke::new(1.0, Color32::BLACK), egui::StrokeKind::Outside);
            painter.rect_stroke(cr.expand(1.0), 0.0, Stroke::new(1.0, Color32::WHITE), egui::StrokeKind::Outside);
            painter.rect_stroke(dest, 0.0, Stroke::new(1.0, Color32::from_gray(200)), egui::StrokeKind::Outside);
            let pix = sel.shot.image.get_pixel_checked((px - ox) as u32, (py - oy) as u32).map(|p| format!("#{:02X}{:02X}{:02X}", p.0[0], p.0[1], p.0[2])).unwrap_or_default();
            let info = format!("{}, {}  {pix}", px as i32, py as i32);
            let ir = Rect::from_min_size(dest.left_bottom(), vec2(box_size, 20.0));
            painter.rect_filled(ir, 0.0, Color32::from_black_alpha(210));
            painter.text(ir.center(), Align2::CENTER_CENTER, info, FontId::monospace(11.0), Color32::WHITE);
        }
        // 확정·취소
        let released = resp.drag_stopped_by(egui::PointerButton::Primary) || (resp.clicked() && sel.start.is_none());
        let cancel = ctx.input(|i| i.key_pressed(Key::Escape)) || resp.secondary_clicked();
        if cancel {
            self.cancel_capture(&ctx);
            return;
        }
        if released {
            let chosen = drag_rect.filter(|r| r.w >= 4 && r.h >= 4).or(hovered_win);
            sel.start = None;
            if let Some(r) = chosen {
                let mode = sel.mode;
                let shot = sel.shot.clone();
                if mode == Mode::Scroll {
                    self.start_scroll(&ctx, r);
                } else if let Some(img) = shot.crop(r) {
                    self.finish_capture(&ctx, mode, img);
                }
            }
        }
        ctx.request_repaint();
    }

    // ───────── 편집기 ─────────

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui| {
            ui.menu_button(RichText::new("📷 새 캡처").strong(), |ui| {
                for m in Mode::ALL {
                    if ui.add_enabled(m != Mode::Scroll || grab::can_scroll(), egui::Button::new(m.label())).clicked() {
                        ui.close();
                        self.start_capture(&ctx, m);
                    }
                }
                ui.separator();
                if ui.button("이미지 열기…").clicked() {
                    ui.close();
                    if let Some(p) = dialog::pick_file(&[("이미지", IMAGE_EXTS)]) {
                        self.open_image(&ctx, &p);
                    }
                }
            });
            ui.separator();
            for t in Tool::ALL {
                let r = ui.selectable_value(&mut self.s.tool, t, t.label());
                r.on_hover_text(format!("단축키 {:?}", t.key()));
            }
            ui.separator();
            for c in COLORS {
                let (rect, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                ui.painter().rect_filled(rect, 3.0, Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]));
                if self.s.color == c {
                    ui.painter().rect_stroke(rect.expand(2.0), 4.0, Stroke::new(2.0, ui.visuals().strong_text_color()), egui::StrokeKind::Outside);
                }
                if resp.clicked() {
                    self.s.color = c;
                }
            }
            ui.separator();
            if self.s.tool == Tool::Text || self.s.tool == Tool::Number {
                ui.label("크기");
                ui.add(egui::DragValue::new(&mut self.s.text_size).range(10.0..=120.0).speed(0.5));
            } else {
                ui.label("굵기");
                ui.add(egui::DragValue::new(&mut self.s.width).range(1.0..=40.0).speed(0.2));
            }
        });
        ui.horizontal(|ui| {
            let (can_undo, can_redo) = self.ed.as_ref().map(|e| (!e.undo.is_empty(), !e.redo.is_empty())).unwrap_or((false, false));
            if ui.add_enabled(can_undo, egui::Button::new("↶")).on_hover_text("되돌리기 (Ctrl+Z)").clicked() {
                if let Some(e) = &mut self.ed {
                    e.undo(&ctx);
                }
            }
            if ui.add_enabled(can_redo, egui::Button::new("↷")).on_hover_text("다시 하기 (Ctrl+Y)").clicked() {
                if let Some(e) = &mut self.ed {
                    e.redo(&ctx);
                }
            }
            ui.separator();
            if ui.button("📋 복사").on_hover_text("Ctrl+C").clicked() {
                let r = self.copy_image();
                self.notify(&ctx, match r {
                    Ok(()) => "클립보드에 복사했습니다".to_string(),
                    Err(e) => format!("복사 실패: {e:#}"),
                });
            }
            if ui.button("💾 저장").on_hover_text(format!("Ctrl+S · {}", self.s.save_dir().display())).clicked() {
                self.save_quick_with_toast(&ctx);
            }
            if ui.button("다른 이름으로…").on_hover_text("Ctrl+Shift+S").clicked() {
                self.save_as_with_toast(&ctx);
            }
            let busy = self.ed.as_ref().is_some_and(|e| e.ocr_busy);
            if ui.add_enabled(!busy, egui::Button::new(if busy { "글자 읽는 중…" } else { "🔤 글자 읽기" })).clicked() {
                self.run_ocr(&ctx);
            }
            ui.menu_button("보내기", |ui| {
                let path = match self.ed.as_ref().and_then(|e| if e.changed { None } else { e.saved.clone() }) {
                    Some(p) => Some(p),
                    None => self.quick_save().ok(),
                };
                if let Some(p) = path {
                    if let Some(msg) = suite_ui::send_to_menu(ui, "capture", &[p], &["imgopt", "pdf:img2pdf", "view"]) {
                        self.pending_toast = Some(msg);
                    }
                }
            });
            ui.separator();
            if let Some(e) = &mut self.ed {
                if ui.selectable_label(e.zoom.is_none(), "맞춤").clicked() {
                    e.zoom = None;
                }
                let ppp = ctx.pixels_per_point();
                if ui.selectable_label(e.zoom == Some(1.0 / ppp), "100%").clicked() {
                    e.zoom = Some(1.0 / ppp);
                }
            }
        });
    }

    fn save_quick_with_toast(&mut self, ctx: &egui::Context) {
        let msg = match self.quick_save() {
            Ok(p) => format!("저장했습니다: {}", p.display()),
            Err(e) => format!("저장 실패: {e:#}"),
        };
        self.notify(ctx, msg);
    }

    fn save_as_with_toast(&mut self, ctx: &egui::Context) {
        match self.save_as() {
            Ok(Some(p)) => self.notify(ctx, format!("저장했습니다: {}", p.display())),
            Ok(None) => {}
            Err(e) => self.notify(ctx, format!("저장 실패: {e:#}")),
        }
    }

    fn editor_keys(&mut self, ctx: &egui::Context) {
        let typing = ctx.memory(|m| m.focused().is_some()) || self.ed.as_ref().is_some_and(|e| e.text.is_some());
        let (undo, redo, copy, save, save_as, tool) = ctx.input(|i| {
            let sc = |cmd, shift, k| suite_ui::shortcut(i, cmd, shift, k);
            let tool = Tool::ALL.into_iter().find(|t| {
                i.events.iter().any(|e| matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. }
                    if *key == t.key() && !modifiers.command && !modifiers.alt))
            });
            (
                sc(true, false, Key::Z),
                sc(true, false, Key::Y) || sc(true, true, Key::Y) || sc(true, true, Key::Z),
                sc(true, false, Key::C) || i.events.iter().any(|e| matches!(e, egui::Event::Copy)),
                sc(true, false, Key::S),
                sc(true, true, Key::S),
                tool,
            )
        });
        if typing {
            return;
        }
        if let Some(e) = &mut self.ed {
            if undo {
                e.undo(ctx);
            }
            if redo {
                e.redo(ctx);
            }
        }
        if copy {
            let r = self.copy_image();
            self.notify(ctx, match r {
                Ok(()) => "클립보드에 복사했습니다".to_string(),
                Err(e) => format!("복사 실패: {e:#}"),
            });
        }
        if save {
            self.save_quick_with_toast(ctx);
        }
        if save_as {
            self.save_as_with_toast(ctx);
        }
        if let Some(t) = tool {
            self.s.tool = t;
        }
    }

    fn ocr_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.langs.is_none() {
            self.langs = Some(crate::ocr::languages());
        }
        let langs = self.langs.clone().unwrap_or_default();
        let Some(e) = &mut self.ed else { return };
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.strong("읽은 글자");
            if ui.small_button("✖").on_hover_text("닫기").clicked() {
                e.ocr_open = false;
            }
        });
        let current = langs.iter().find(|l| l.tag == self.s.ocr_lang).map(|l| l.name.clone()).unwrap_or_else(|| "기본 언어".into());
        let mut rerun = false;
        egui::ComboBox::from_id_salt("ocr_lang").selected_text(current).width(240.0).show_ui(ui, |ui| {
            if ui.selectable_value(&mut self.s.ocr_lang, String::new(), "기본 언어").clicked() {
                rerun = true;
            }
            for l in &langs {
                if ui.selectable_value(&mut self.s.ocr_lang, l.tag.clone(), &l.name).clicked() {
                    rerun = true;
                }
            }
        });
        if langs.is_empty() {
            ui.weak("글자 인식 엔진이 없습니다. Linux·macOS는 Tesseract를 설치하세요.");
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(!e.ocr_text.is_empty(), egui::Button::new("📋 모두 복사")).clicked() {
                ctx.copy_text(e.ocr_text.clone());
                self.pending_toast = Some("글자를 복사했습니다".into());
            }
            if ui.add_enabled(!e.ocr_busy, egui::Button::new("다시 읽기")).clicked() {
                rerun = true;
            }
            if e.ocr_busy {
                ui.spinner();
            }
        });
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add(egui::TextEdit::multiline(&mut e.ocr_text).desired_width(f32::INFINITY).desired_rows(20).hint_text("[글자 읽기]를 누르면 여기에 나옵니다. 고쳐서 복사할 수 있습니다."));
        });
        if rerun {
            self.run_ocr(&ctx);
        }
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (tool, color, width, text_size) = (self.s.tool, self.s.color, self.s.width, self.s.text_size);
        let Some(e) = &mut self.ed else { return };
        let [w, h] = e.size();
        let avail = ui.available_size();
        let ppp = ctx.pixels_per_point();
        let by_width = (avail.x - 24.0) / w as f32;
        let by_height = (avail.y - 8.0) / h as f32;
        // 아주 긴 스크롤 캡처는 너비에 맞추고 세로로 넘겨 보게
        let fit = if h as f32 > w as f32 * 3.0 { by_width } else { by_width.min(by_height) }.min(1.0 / ppp).max(0.02);
        let scale = e.zoom.unwrap_or(fit);
        // Ctrl+휠로 확대·축소
        let zoom_delta = ctx.input(|i| if i.modifiers.command { i.zoom_delta() } else { 1.0 });
        if (zoom_delta - 1.0).abs() > 1e-3 && ui.rect_contains_pointer(ui.max_rect()) {
            e.zoom = Some((scale * zoom_delta).clamp(0.02, 16.0));
        }
        let mut commit: Option<Shape> = None;
        let mut do_crop: Option<(Pos, Pos)> = None;
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            let size = vec2(w as f32 * scale, h as f32 * scale);
            let (outer, _) = ui.allocate_exact_size(vec2(size.x.max(avail.x - 8.0), size.y.max(avail.y - 8.0)), Sense::hover());
            let rect = Rect::from_center_size(outer.center(), size);
            let resp = ui.interact(rect, egui::Id::unique("capture_canvas"), Sense::click_and_drag());
            let painter = ui.painter_at(outer);
            painter.rect_filled(rect.expand(1.0), 0.0, Color32::from_gray(60));
            e.tiles.paint(&painter, rect);
            let to_img = |p: Pos2| -> Pos { [((p.x - rect.min.x) / scale).clamp(0.0, w as f32), ((p.y - rect.min.y) / scale).clamp(0.0, h as f32)] };
            let to_scr = |p: Pos| pos2(rect.min.x + p[0] * scale, rect.min.y + p[1] * scale);
            let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
            if resp.hovered() && tool != Tool::Text {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            // 글자 입력 중이면 다른 곳을 누를 때 확정
            if resp.clicked() || resp.drag_started() {
                if let Some((pos, text)) = e.text.take() {
                    if !text.trim().is_empty() {
                        commit = Some(Shape::Text { pos, text, color, size: text_size });
                    }
                }
            }
            match tool {
                Tool::Text => {
                    if resp.clicked() && commit.is_none() {
                        if let Some(p) = pointer {
                            e.text = Some((to_img(p), String::new()));
                        }
                    }
                }
                Tool::Number => {
                    if resp.clicked() {
                        if let Some(p) = pointer {
                            commit = Some(Shape::Number { pos: to_img(p), n: e.next_number(), color, size: text_size });
                        }
                    }
                }
                _ => {
                    if resp.drag_started() {
                        e.drag = ctx.input(|i| i.pointer.press_origin()).or(pointer).map(to_img);
                    }
                    if let (Some(a), Some(p)) = (e.drag, pointer) {
                        let b = to_img(p);
                        let wpx = width;
                        e.draft = match tool {
                            Tool::Pen | Tool::Marker => {
                                let mut pts = match e.draft.take() {
                                    Some(Shape::Pen { pts, .. }) | Some(Shape::Marker { pts, .. }) => pts,
                                    _ => vec![a],
                                };
                                if pts.last().is_none_or(|l| (l[0] - b[0]).hypot(l[1] - b[1]) > 1.0 / scale.max(0.25)) {
                                    pts.push(b);
                                }
                                Some(if tool == Tool::Pen { Shape::Pen { pts, color, width: wpx } } else { Shape::Marker { pts, color, width: wpx * 4.0 } })
                            }
                            Tool::Rect => Some(Shape::Rect { a, b, color, width: wpx }),
                            Tool::Ellipse => Some(Shape::Ellipse { a, b, color, width: wpx }),
                            Tool::Arrow => Some(Shape::Arrow { a, b, color, width: wpx }),
                            Tool::Mosaic => Some(Shape::Mosaic { a, b, block: (wpx * 3.0).max(6.0) as u32 }),
                            Tool::Crop => {
                                e.crop = Some((a, b));
                                None
                            }
                            _ => None,
                        };
                    }
                    if resp.drag_stopped() {
                        e.drag = None;
                        if let Some(c) = e.crop.take() {
                            do_crop = Some(c);
                        }
                        if let Some(d) = e.draft.take() {
                            let tiny = match &d {
                                Shape::Rect { a, b, .. } | Shape::Ellipse { a, b, .. } | Shape::Arrow { a, b, .. } | Shape::Mosaic { a, b, .. } => (a[0] - b[0]).abs() < 2.0 && (a[1] - b[1]).abs() < 2.0,
                                _ => false,
                            };
                            if !tiny {
                                commit = Some(d);
                            }
                        }
                    }
                }
            }
            // 그리는 중인 모양(대략) 미리 보기
            if let Some(d) = &e.draft {
                draw_preview(&painter, d, &to_scr, scale);
            }
            if let Some((a, b)) = e.crop {
                let r = Rect::from_two_pos(to_scr(a), to_scr(b));
                let dim = Color32::from_black_alpha(140);
                painter.rect_filled(Rect::from_min_max(rect.min, pos2(rect.max.x, r.min.y)), 0.0, dim);
                painter.rect_filled(Rect::from_min_max(pos2(rect.min.x, r.max.y), rect.max), 0.0, dim);
                painter.rect_filled(Rect::from_min_max(pos2(rect.min.x, r.min.y), pos2(r.min.x, r.max.y)), 0.0, dim);
                painter.rect_filled(Rect::from_min_max(pos2(r.max.x, r.min.y), pos2(rect.max.x, r.max.y)), 0.0, dim);
                painter.rect_stroke(r, 0.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Outside);
            }
            // 글자 입력 상자
            if let Some((pos, text)) = &mut e.text {
                let at = to_scr(*pos);
                let font = FontId::proportional((text_size * scale).max(8.0));
                let c = Color32::from_rgba_unmultiplied(color[0], color[1], color[2], 255);
                let mut done = false;
                let mut cancel = false;
                egui::Area::new(egui::Id::unique("text_input")).fixed_pos(at).order(egui::Order::Foreground).show(&ctx, |ui| {
                    let te = egui::TextEdit::multiline(text).font(font).text_color(c).frame(egui::Frame::NONE).desired_rows(1).desired_width(((text_size * scale) * 12.0).max(120.0)).hint_text("글자 입력 · Enter 확정");
                    let r = ui.add(te);
                    r.request_focus();
                    painter.rect_stroke(r.rect.expand(3.0), 2.0, Stroke::new(1.0, Color32::from_white_alpha(160)), egui::StrokeKind::Outside);
                    if ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
                        done = true;
                    }
                    if ui.input(|i| i.key_pressed(Key::Escape)) {
                        cancel = true;
                    }
                });
                if done {
                    let t = text.trim_end_matches('\n').to_string();
                    let p = *pos;
                    e.text = None;
                    if !t.trim().is_empty() {
                        commit = Some(Shape::Text { pos: p, text: t, color, size: text_size });
                    }
                } else if cancel {
                    e.text = None;
                }
            }
        });
        if let Some(s) = commit {
            e.add(&ctx, s);
        }
        if let Some((a, b)) = do_crop {
            let (x, y, cw, ch) = render::norm(a, b);
            if cw >= 4.0 && ch >= 4.0 {
                let img = image::imageops::crop_imm(&*e.baked, x as u32, y as u32, cw as u32, ch as u32).to_image();
                e.commit(&ctx, Doc { base: Arc::new(img), shapes: vec![] });
                e.zoom = None;
            }
        }
    }

    fn edit_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.editor_keys(&ctx);
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(e) = &self.ed {
                    let [w, h] = e.size();
                    ui.weak(format!("{w} × {h}"));
                    if let Some(p) = &e.saved {
                        ui.separator();
                        if ui.link(p.file_name().unwrap_or_default().to_string_lossy()).on_hover_text("폴더에서 보기").clicked() {
                            suite_ui::reveal(p);
                        }
                        if e.changed {
                            ui.weak("(고친 뒤 저장 안 함)");
                        }
                    }
                    ui.separator();
                    ui.weak("Ctrl+휠 확대 · Ctrl+Z 되돌리기 · Ctrl+C 복사 · Ctrl+S 저장");
                }
            });
        });
        if self.ed.as_ref().is_some_and(|e| e.ocr_open) {
            egui::Panel::right("ocr").resizable(true).default_size(320.0).min_size(240.0).show(ui, |ui| self.ocr_panel(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| self.canvas(ui));
    }
}

/// 그리는 중인 모양을 egui로 대략 그리기(확정하면 tiny-skia 결과로 바뀜)
fn draw_preview(p: &egui::Painter, s: &Shape, to_scr: &dyn Fn(Pos) -> Pos2, scale: f32) {
    let col = |c: Rgba, a: u8| Color32::from_rgba_unmultiplied(c[0], c[1], c[2], a);
    match s {
        Shape::Pen { pts, color, width } => {
            p.add(egui::Shape::line(pts.iter().map(|q| to_scr(*q)).collect(), Stroke::new(width * scale, col(*color, 255))));
        }
        Shape::Marker { pts, color, width } => {
            p.add(egui::Shape::line(pts.iter().map(|q| to_scr(*q)).collect(), Stroke::new(width * scale, col(*color, 110))));
        }
        Shape::Rect { a, b, color, width } => {
            p.rect_stroke(Rect::from_two_pos(to_scr(*a), to_scr(*b)), 0.0, Stroke::new(width * scale, col(*color, 255)), egui::StrokeKind::Middle);
        }
        Shape::Ellipse { a, b, color, width } => {
            let r = Rect::from_two_pos(to_scr(*a), to_scr(*b));
            let pts: Vec<Pos2> = (0..=72).map(|i| {
                let t = i as f32 / 72.0 * std::f32::consts::TAU;
                pos2(r.center().x + r.width() / 2.0 * t.cos(), r.center().y + r.height() / 2.0 * t.sin())
            }).collect();
            p.add(egui::Shape::line(pts, Stroke::new(width * scale, col(*color, 255))));
        }
        Shape::Arrow { a, b, color, width } => {
            let h = render::arrow_head(*a, *b, *width);
            let base = [(h[1][0] + h[2][0]) / 2.0, (h[1][1] + h[2][1]) / 2.0];
            p.line_segment([to_scr(*a), to_scr(base)], Stroke::new(width * scale, col(*color, 255)));
            p.add(egui::Shape::convex_polygon(h.iter().map(|q| to_scr(*q)).collect(), col(*color, 255), Stroke::NONE));
        }
        Shape::Mosaic { a, b, .. } => {
            let r = Rect::from_two_pos(to_scr(*a), to_scr(*b));
            p.rect_filled(r, 0.0, Color32::from_white_alpha(40));
            p.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::WHITE), egui::StrokeKind::Outside);
        }
        _ => {}
    }
}

impl suite_ui::eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut suite_ui::eframe::Frame) {
        // 창이 숨어 있을 때도 불린다: 찍기·스크롤 결과를 받아 다음 단계로
        self.poll(ctx);
        if matches!(self.stage, Stage::Hidden | Stage::Scrolling { .. }) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(t) = self.pending_toast.take() {
            self.toast.show(&ctx, t);
        }
        let dropped = suite_ui::dropped_files(&ctx);
        if let Some(p) = dropped.iter().find(|p| IMAGE_EXTS.contains(&fsutil::ext_lower(p).as_str())) {
            if matches!(self.stage, Stage::Home | Stage::Edit) {
                let p = p.clone();
                self.open_image(&ctx, &p);
            }
        }
        match self.stage {
            Stage::Home => {
                egui::CentralPanel::default().show(ui, |ui| self.home_ui(ui));
            }
            Stage::Select(_) => {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.select_ui(ui));
            }
            Stage::Hidden => {}
            Stage::Scrolling { ref cancel } => {
                // 창이 보이는 경우(일부 환경)를 위한 안내
                let cancel = cancel.clone();
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.label(format!("스크롤 캡처 중… {}", self.status.lock().unwrap()));
                    if ui.button("멈추기").clicked() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                });
            }
            Stage::Edit => self.edit_ui(ui),
        }
        if !matches!(self.stage, Stage::Select(_)) {
            suite_ui::drop_overlay(&ctx, "놓으면 이 이미지를 편집");
        }
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        if let Stage::Scrolling { cancel } = &self.stage {
            cancel.store(true, Ordering::Relaxed);
        }
        let _ = settings::save(ID, &self.s);
    }
}
