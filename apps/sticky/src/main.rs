#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-sticky — 바탕화면에 붙여 두는 색 쪽지.
//!
//! 쪽지 하나가 창 하나이고, 내용은 워크스페이스의 `붙임쪽지/` 폴더에 보통 마크다운 파일로 둔다
//! (메모장에서도 열리고 동기화된다). 창의 자리·크기·색·맨 위/맨 아래는 PC마다 `local/sticky.json`에 둔다.
//!
//! 창을 여럿 띄우는 프로그램이지만 프로세스는 하나다: 첫 쪽지가 바탕 창(root viewport)이 되고 나머지는
//! 같은 프로세스의 딸린 창이다. 바탕 창의 쪽지를 닫으면 다른 쪽지가 그 창으로 옮겨 온다.

mod autostart;
mod instance;
mod today;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use suite_core::textdoc::Doc;
use suite_core::{fsutil, handoff, SuitePaths};
use suite_note::editor::{Event, NoHost, NoteEditor, Options, Prefix};
use suite_note::{attach, scan};
use suite_ui::egui::{self, Color32, RichText, ViewportCommand, ViewportId};

const USAGE: &str = "\
lite-sticky — 바탕화면 붙임쪽지

  lite-sticky              열어 둔 쪽지들을 띄운다(없으면 가장 최근 쪽지, 그것도 없으면 새 쪽지)
  lite-sticky --new        새 쪽지
  lite-sticky --today      오늘 일정 쪽지
  lite-sticky --startup    로그인할 때 쓰는 것: 열어 둔 쪽지가 없으면 창 없이 끝낸다

이미 떠 있으면 그 창들에 넘긴다(두 번 뜨지 않는다).
쪽지 파일: 워크스페이스/붙임쪽지/*.md (메모장에서도 보인다)

쪽지 안에서:
  Ctrl+N 새 쪽지 · Ctrl+L 체크 상자 · Ctrl+W 쪽지 닫기 · Ctrl+휠 글자 크기
  줄 끝에 = 를 치면 계산, 그림 파일을 끌어 놓으면 쪽지에 넣는다
";

/// 쪽지가 있는 폴더 이름(워크스페이스 안).
const DIR: &str = "붙임쪽지";
const INK: Color32 = Color32::from_rgb(38, 38, 38);
const COLORS: [(&str, Color32); 6] = [
    ("노랑", Color32::from_rgb(255, 241, 150)),
    ("분홍", Color32::from_rgb(255, 207, 226)),
    ("하늘", Color32::from_rgb(198, 229, 255)),
    ("연두", Color32::from_rgb(212, 242, 190)),
    ("보라", Color32::from_rgb(228, 216, 255)),
    ("회색", Color32::from_rgb(234, 234, 230)),
];
const BAR: f32 = 26.0;

fn main() {
    suite_core::help_if_asked("lite-sticky", USAGE);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let word = if has("--new") {
        "new"
    } else if has("--today") {
        "today"
    } else {
        "show"
    };
    // 이미 떠 있으면 넘기고 끝(로그인할 때 부른 것은 이미 떠 있으면 할 일이 없다)
    if instance::forward(if has("--startup") { "show" } else { word }) {
        return;
    }
    let listener = instance::listen();
    let mut board = Board::load();
    match word {
        "new" => {
            board.new_sheet(None);
        }
        "today" => board.layout.today.open = true,
        _ if has("--startup") => {}
        _ => board.ensure_something_open(),
    }
    board.cascade();
    let Some(root) = board.open_slots().into_iter().next() else {
        // 로그인할 때 띄울 쪽지가 없다
        instance::forget();
        return;
    };
    board.root = root.clone();
    let place = board.place(&root).clone();
    let mut options = suite_ui::native_options("litesuite-sticky", place.size);
    let mut viewport = options.viewport.clone().with_title(board.title(&root)).with_decorations(false).with_min_inner_size([170.0, 120.0]).with_window_level(place.level.egui());
    if let Some(pos) = place.pos {
        viewport = viewport.with_position(pos);
    }
    options.viewport = viewport;
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 붙임쪽지",
        options,
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            // 쪽지는 밝은 색종이 위에 쓴다
            cc.egui_ctx.set_theme(egui::Theme::Light);
            board.attach(&cc.egui_ctx, listener);
            Ok(Box::new(board))
        }),
    );
    instance::forget();
}

// ───────────────────────── 자리와 모양(PC마다) ─────────────────────────

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
#[serde(rename_all = "lowercase")]
enum Level {
    /// 다른 창 위에 늘 보인다
    Top,
    #[default]
    Normal,
    /// 바탕화면처럼 다른 창 아래에 깔린다
    Bottom,
}

impl Level {
    fn egui(self) -> egui::WindowLevel {
        match self {
            Level::Top => egui::WindowLevel::AlwaysOnTop,
            Level::Normal => egui::WindowLevel::Normal,
            Level::Bottom => egui::WindowLevel::AlwaysOnBottom,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
struct Place {
    /// 창 바깥 왼쪽 위(화면 좌표). 없으면 계단식으로 놓는다
    pos: Option<[f32; 2]>,
    size: [f32; 2],
    color: usize,
    level: Level,
    /// 화면에 띄워 두었는가(닫은 쪽지는 파일만 남는다)
    open: bool,
}

impl Default for Place {
    fn default() -> Self {
        Place { pos: None, size: [260.0, 250.0], color: 0, level: Level::Normal, open: true }
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(default)]
struct Layout {
    /// 파일 이름 → 자리
    notes: BTreeMap<String, Place>,
    today: Place,
    font_size: f32,
}

impl Default for Layout {
    fn default() -> Self {
        Layout { notes: BTreeMap::new(), today: Place { open: false, color: 2, size: [250.0, 230.0], ..Default::default() }, font_size: 15.0 }
    }
}

fn layout_file() -> PathBuf {
    SuitePaths::get().local_dir().join("sticky.json")
}

/// 창 하나에 든 것.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Slot {
    Note(String),
    Today,
}

impl Slot {
    fn viewport(&self) -> ViewportId {
        match self {
            Slot::Note(name) => ViewportId::from_hash_of(("sticky", name)),
            Slot::Today => ViewportId::from_hash_of("sticky-today"),
        }
    }
}

/// 띄워 둔 쪽지 하나.
struct Sheet {
    doc: Doc,
    editor: NoteEditor,
    last_edit: Option<Instant>,
    focus: bool,
    confirm_delete: bool,
}

/// 그리는 동안 모은 할 일. 다 그린 뒤에 처리한다.
enum Act {
    New(Slot),
    Close(Slot),
    Delete(Slot),
    Color(Slot, usize),
    Level(Slot, Level),
    /// 닫아 둔 쪽지를 띄우거나, 띄운 것을 닫는다
    Toggle(String),
    ShowAll,
    Today(bool),
    Font(f32),
    OpenInMemo(Slot),
    Calendar,
    Autostart(bool),
    Quit,
}

struct Board {
    ctx: egui::Context,
    dir: PathBuf,
    layout: Layout,
    sheets: HashMap<String, Sheet>,
    /// 바탕 창에 든 쪽지
    root: Slot,
    today: today::Today,
    /// 딸린 창을 처음 만들 때의 자리(만든 뒤에는 창을 옮겨도 다시 보내지 않는다)
    spawn: HashMap<Slot, ([f32; 2], Option<[f32; 2]>)>,
    acts: Vec<Act>,
    commands: Option<Receiver<String>>,
    layout_changed: Option<Instant>,
    last_disk_check: Instant,
    autostart: bool,
    toast: suite_ui::Toast,
    /// ⋯ 를 눌러 쪽지 안에 설정을 펼친 쪽지(작은 창이라 떠 있는 메뉴는 잘린다)
    menu: Option<Slot>,
    /// 설정 안의 "모든 쪽지" 목록을 펼쳤는가
    list_open: bool,
    /// "끝내기"를 눌렀다: 바탕 창 닫기를 쪽지 하나 닫기로 받지 않는다
    quitting: bool,
}

impl Board {
    fn load() -> Board {
        let workspace = SuitePaths::get().workspace_dir();
        let dir = workspace.join(DIR);
        let _ = std::fs::create_dir_all(&dir);
        let mut layout: Layout = fsutil::read_json_or_default(&layout_file());
        // 파일이 없어진 쪽지는 자리도 지우고, 새로 생긴 파일(다른 PC에서 만든 쪽지)은 띄운다
        let files = note_files(&dir);
        layout.notes.retain(|name, _| files.iter().any(|f| f == name));
        for f in &files {
            layout.notes.entry(f.clone()).or_default();
        }
        if !(9.0..=40.0).contains(&layout.font_size) {
            layout.font_size = 15.0;
        }
        let mut board = Board {
            ctx: egui::Context::default(),
            dir,
            layout,
            sheets: HashMap::new(),
            root: Slot::Today,
            today: today::Today::new(workspace),
            spawn: HashMap::new(),
            acts: vec![],
            commands: None,
            layout_changed: None,
            last_disk_check: Instant::now(),
            autostart: autostart::enabled(),
            toast: Default::default(),
            menu: None,
            list_open: false,
            quitting: false,
        };
        let open: Vec<String> = board.layout.notes.iter().filter(|(_, p)| p.open).map(|(n, _)| n.clone()).collect();
        for name in open {
            board.load_sheet(&name);
        }
        board.cascade();
        board
    }

    /// 창을 만든 뒤에 할 일: 넘겨받는 자리를 열고, 저장해 둔 그림을 풀 곳을 안다.
    fn attach(&mut self, ctx: &egui::Context, listener: Option<std::net::TcpListener>) {
        self.ctx = ctx.clone();
        if let Some(listener) = listener {
            let (tx, rx) = std::sync::mpsc::channel();
            let wake = ctx.clone();
            instance::serve(listener, tx, move || wake.request_repaint());
            self.commands = Some(rx);
        }
    }

    fn path_of(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn load_sheet(&mut self, name: &str) -> bool {
        match Doc::open(&self.path_of(name)) {
            Ok(doc) => {
                self.sheets.insert(name.to_string(), Sheet { doc, editor: NoteEditor::default(), last_edit: None, focus: false, confirm_delete: false });
                true
            }
            Err(_) => {
                self.layout.notes.remove(name);
                false
            }
        }
    }

    fn place(&self, slot: &Slot) -> &Place {
        match slot {
            Slot::Note(name) => self.layout.notes.get(name).unwrap_or(&self.layout.today),
            Slot::Today => &self.layout.today,
        }
    }

    fn place_mut(&mut self, slot: &Slot) -> Option<&mut Place> {
        match slot {
            Slot::Note(name) => self.layout.notes.get_mut(name),
            Slot::Today => Some(&mut self.layout.today),
        }
    }

    fn title(&self, slot: &Slot) -> String {
        match slot {
            Slot::Today => "오늘 일정 — 붙임쪽지".into(),
            Slot::Note(name) => {
                let first = self.sheets.get(name).and_then(|s| s.doc.text.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.chars().take(30).collect::<String>()));
                format!("{} — 붙임쪽지", first.unwrap_or_else(|| "새 쪽지".into()))
            }
        }
    }

    /// 띄워 둔 것들(쪽지는 오래된 것부터, 오늘 일정은 맨 끝).
    fn open_slots(&self) -> Vec<Slot> {
        let mut v: Vec<Slot> = self.layout.notes.iter().filter(|(n, p)| p.open && self.sheets.contains_key(*n)).map(|(n, _)| Slot::Note(n.clone())).collect();
        if self.layout.today.open {
            v.push(Slot::Today);
        }
        v
    }

    /// 아무것도 띄워 두지 않았으면 가장 최근에 고친 쪽지를, 쪽지가 없으면 새 쪽지를 띄운다.
    fn ensure_something_open(&mut self) {
        if !self.open_slots().is_empty() {
            return;
        }
        let newest = self.layout.notes.keys().max_by_key(|n| std::fs::metadata(self.path_of(n)).and_then(|m| m.modified()).ok()).cloned();
        match newest {
            Some(name) if self.load_sheet(&name) => {
                if let Some(p) = self.layout.notes.get_mut(&name) {
                    p.open = true;
                }
            }
            _ => {
                self.new_sheet(None);
            }
        }
    }

    /// 자리가 없는 쪽지를 놓는다. 쪽지는 이미 놓인 쪽지와 겹치지 않는 계단 자리에,
    /// 오늘 일정 쪽지는 쪽지들 오른쪽 옆에.
    fn cascade(&mut self) {
        let mut taken = self.taken_spots();
        for place in self.layout.notes.values_mut() {
            if place.pos.is_none() && place.open {
                let spot = free_spot(&taken, [62.0, 62.0]);
                place.pos = Some(spot);
                taken.push(spot);
            }
        }
        if self.layout.today.open && self.layout.today.pos.is_none() {
            let right = self.layout.notes.values().filter(|p| p.open).filter_map(|p| p.pos.map(|[x, _]| x + p.size[0])).fold(70.0_f32, f32::max);
            self.layout.today.pos = Some([right + 20.0, 90.0]);
        }
    }

    fn taken_spots(&self) -> Vec<[f32; 2]> {
        self.layout.notes.values().chain(std::iter::once(&self.layout.today)).filter(|p| p.open).filter_map(|p| p.pos).collect()
    }

    /// 새 쪽지. `beside` 옆에 같은 색으로 놓는다.
    fn new_sheet(&mut self, beside: Option<&Slot>) -> Option<String> {
        let name = fsutil::unique_path(&self.dir.join(chrono::Local::now().format("쪽지 %Y-%m-%d %H%M%S.md").to_string())).file_name()?.to_string_lossy().into_owned();
        if let Err(e) = std::fs::write(self.path_of(&name), "") {
            self.toast.show(&self.ctx, format!("쪽지를 만들지 못했습니다 — {e}"));
            return None;
        }
        let mut place = Place::default();
        if let Some(from) = beside {
            let p = self.place(from);
            place.color = p.color;
            place.level = p.level;
            place.pos = p.pos.map(|from| free_spot(&self.taken_spots(), from));
        }
        self.layout.notes.insert(name.clone(), place);
        self.load_sheet(&name);
        if let Some(sheet) = self.sheets.get_mut(&name) {
            sheet.focus = true;
        }
        self.cascade();
        self.layout_changed = Some(Instant::now());
        Some(name)
    }

    // ───────────────────────── 그리기 ─────────────────────────

    fn draw(&mut self, ui: &mut egui::Ui, slot: &Slot) {
        let ctx = ui.ctx().clone();
        // 창을 옮기거나 크기를 바꿨으면 기억한다
        let (outer, inner, close) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect, i.viewport().close_requested()));
        if let Some(place) = self.place_mut(slot) {
            let mut moved = false;
            if let Some(o) = outer {
                let pos = [o.min.x.round(), o.min.y.round()];
                if place.pos != Some(pos) {
                    place.pos = Some(pos);
                    moved = true;
                }
            }
            if let Some(r) = inner {
                let size = [r.width().round(), r.height().round()];
                if size[0] >= 100.0 && place.size != size {
                    place.size = size;
                    moved = true;
                }
            }
            if moved {
                self.layout_changed = Some(Instant::now());
            }
        }
        if close && !self.quitting {
            // 창의 닫기(Alt+F4 등)는 그 쪽지만 닫는다. 바탕 창이면 다른 쪽지가 옮겨 올 때까지 닫지 않는다
            if *slot == self.root && self.open_slots().len() > 1 {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
            self.acts.push(Act::Close(slot.clone()));
        }

        let place = self.place(slot).clone();
        let fill = COLORS[place.color.min(COLORS.len() - 1)].1;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(fill)).show(ui, |ui| {
            let full = ui.max_rect();
            self.title_bar(ui, slot, &place, fill);
            let menu_here = self.menu.as_ref() == Some(slot);
            egui::Frame::new().inner_margin(egui::Margin { left: 10, right: 8, top: 4, bottom: 6 }).show(ui, |ui| match slot {
                _ if menu_here => {
                    egui::ScrollArea::vertical().id_salt("sticky_menu").auto_shrink(false).show(ui, |ui| self.menu(ui, slot, &place));
                }
                Slot::Today => {
                    let mut calendar = false;
                    egui::ScrollArea::vertical().id_salt("today_scroll").auto_shrink(false).show(ui, |ui| self.today.ui(ui, INK, &mut calendar));
                    if calendar {
                        self.acts.push(Act::Calendar);
                    }
                }
                Slot::Note(name) => self.note_body(ui, name, slot),
            });
            resize_grip(ui, full, fill);
        });
        self.keys(&ctx, slot);
        self.take_drops(&ctx, slot);
    }

    /// 위쪽 띠: 새 쪽지, 끌어서 옮기기, 메뉴, 닫기.
    fn title_bar(&mut self, ui: &mut egui::Ui, slot: &Slot, place: &Place, fill: Color32) {
        let bar = darker(fill);
        egui::Frame::new().fill(bar).inner_margin(egui::Margin::symmetric(4, 1)).show(ui, |ui| {
            ui.set_height(BAR - 2.0);
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if ui.add(egui::Button::new(RichText::new("＋").color(INK).size(16.0)).frame(false)).on_hover_text("새 쪽지 (Ctrl+N)").clicked() {
                    self.acts.push(Act::New(slot.clone()));
                }
                let right = 52.0;
                let (rect, drag) = ui.allocate_exact_size(egui::vec2((ui.available_width() - right).max(8.0), BAR - 4.0), egui::Sense::click_and_drag());
                if drag.drag_started() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                }
                let mark = match place.level {
                    Level::Top => "📌",
                    Level::Bottom => "⬇",
                    Level::Normal => "",
                };
                if !mark.is_empty() {
                    ui.painter().text(rect.left_center() + egui::vec2(4.0, 0.0), egui::Align2::LEFT_CENTER, mark, egui::FontId::proportional(12.0), INK.gamma_multiply(0.6));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new("✕").color(INK)).frame(false)).on_hover_text("닫기 (Ctrl+W)\n쪽지는 지워지지 않습니다. ⋯ → 모든 쪽지에서 다시 띄웁니다").clicked() {
                        self.acts.push(Act::Close(slot.clone()));
                    }
                    let open = self.menu.as_ref() == Some(slot);
                    if ui.add(egui::Button::selectable(open, RichText::new("⋯").color(INK).size(16.0))).on_hover_text("색·맨 위 고정·모든 쪽지…").clicked() {
                        self.menu = if open { None } else { Some(slot.clone()) };
                    }
                });
            });
        });
    }

    /// ⋯ 설정: 쪽지 안에 펼친다. 다시 ⋯ 나 Esc를 누르면 글로 돌아간다.
    fn menu(&mut self, ui: &mut egui::Ui, slot: &Slot, place: &Place) {
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.menu = None;
        }
        ui.horizontal_wrapped(|ui| {
            for (i, (name, color)) in COLORS.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
                ui.painter().circle_filled(rect.center(), 9.0, *color);
                ui.painter().circle_stroke(rect.center(), 9.0, egui::Stroke::new(if i == place.color { 2.0 } else { 1.0 }, INK.gamma_multiply(if i == place.color { 0.9 } else { 0.3 })));
                if resp.on_hover_text(*name).clicked() {
                    self.acts.push(Act::Color(slot.clone(), i));
                }
            }
        });
        ui.separator();
        for (level, label) in [(Level::Top, "📌 늘 맨 위에"), (Level::Normal, "보통"), (Level::Bottom, "⬇ 바탕화면에 깔기 (늘 맨 아래)")] {
            if ui.radio(place.level == level, label).clicked() {
                self.acts.push(Act::Level(slot.clone(), level));
            }
        }
        ui.separator();
        let list = egui::CollapsingHeader::new(RichText::new(format!("📋 모든 쪽지 ({})", self.layout.notes.len())).color(INK)).id_salt("all_notes").open(Some(self.list_open)).show(ui, |ui| {
            let names: Vec<(String, bool)> = self.layout.notes.iter().map(|(n, p)| (n.clone(), p.open && self.sheets.contains_key(n))).collect();
            for (name, open) in names {
                let preview = self.preview(&name);
                if ui.add(egui::Button::selectable(open, preview)).on_hover_text(if open { "띄워 둔 쪽지 — 누르면 닫습니다" } else { "닫아 둔 쪽지 — 누르면 띄웁니다" }).clicked() {
                    self.acts.push(Act::Toggle(name));
                }
            }
            if ui.button("모두 띄우기").clicked() {
                self.acts.push(Act::ShowAll);
            }
        });
        if list.header_response.clicked() {
            self.list_open = !self.list_open;
        }
        let mut today = self.layout.today.open;
        if ui.checkbox(&mut today, "📅 오늘 일정 쪽지").on_hover_text("워크스페이스 달력의 오늘 일정을 쪽지로 띄웁니다").changed() {
            self.acts.push(Act::Today(today));
        }
        ui.horizontal(|ui| {
            ui.label("글자");
            let size = self.layout.font_size;
            if ui.small_button("−").clicked() {
                self.acts.push(Act::Font(size - 1.0));
            }
            ui.label(format!("{size:.0}"));
            if ui.small_button("＋").clicked() {
                self.acts.push(Act::Font(size + 1.0));
            }
        });
        if let Slot::Note(_) = slot {
            if ui.button("메모장에서 열기").clicked() {
                self.acts.push(Act::OpenInMemo(slot.clone()));
                self.menu = None;
            }
        }
        let mut auto = self.autostart;
        let label = if cfg!(windows) { "Windows를 시작할 때 쪽지 띄우기" } else { "로그인할 때 쪽지 띄우기" };
        if ui.checkbox(&mut auto, label).changed() {
            self.acts.push(Act::Autostart(auto));
        }
        ui.separator();
        if ui.button("↩ 글로 돌아가기").clicked() {
            self.menu = None;
        }
        if let Slot::Note(_) = slot {
            if ui.button("🗑 이 쪽지 지우기…").clicked() {
                self.acts.push(Act::Delete(slot.clone()));
                self.menu = None;
            }
        }
        if ui.button("붙임쪽지 끝내기").on_hover_text("모든 쪽지 창을 닫습니다. 다음에 열면 지금 띄운 쪽지들이 그대로 나옵니다").clicked() {
            self.acts.push(Act::Quit);
        }
    }

    fn preview(&self, name: &str) -> String {
        let text = match self.sheets.get(name) {
            Some(s) => s.doc.text.clone(),
            None => std::fs::read(self.path_of(name)).map(|b| suite_core::textdoc::decode(&b).0).unwrap_or_default(),
        };
        let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("(빈 쪽지)");
        let mut s: String = first.chars().take(28).collect();
        if first.chars().count() > 28 {
            s.push('…');
        }
        s
    }

    fn note_body(&mut self, ui: &mut egui::Ui, name: &str, slot: &Slot) {
        let font = self.layout.font_size;
        let Some(sheet) = self.sheets.get_mut(name) else { return };
        if sheet.confirm_delete {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("이 쪽지를 지울까요?").color(INK).strong());
                if ui.button("지우기").clicked() {
                    self.acts.push(Act::Delete(slot.clone()));
                }
                if ui.button("그만두기").clicked() {
                    sheet.confirm_delete = false;
                }
            });
            ui.add_space(4.0);
        }
        let row = ui.fonts_mut(|f| f.row_height(&egui::FontId::proportional(font)));
        let min_rows = ((ui.available_height() - 4.0) / row).floor().max(2.0) as usize;
        let mut events = vec![];
        egui::ScrollArea::vertical().id_salt(("sticky_scroll", name)).auto_shrink(false).show(ui, |ui| {
            let opt = Options {
                id: editor_id(name),
                note: &sheet.doc.path,
                font_size: font,
                monospace: false,
                wrap: true,
                focus: std::mem::take(&mut sheet.focus),
                hint: "적어 두세요…",
                text_color: Some(INK),
                min_rows,
            };
            let out = sheet.editor.show(ui, &mut sheet.doc.text, &opt, &mut NoHost);
            if out.changed {
                sheet.last_edit = Some(Instant::now());
            }
            events = out.events;
        });
        for e in events {
            if let Event::OpenImage(file) = e {
                suite_ui::open_default(&file);
            }
        }
    }

    /// 쪽지 창의 단축키.
    fn keys(&mut self, ctx: &egui::Context, slot: &Slot) {
        use egui::{Key, KeyboardShortcut, Modifiers};
        let cmd = |k| KeyboardShortcut::new(Modifiers::COMMAND, k);
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::N))) {
            self.acts.push(Act::New(slot.clone()));
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::W))) {
            self.acts.push(Act::Close(slot.clone()));
        }
        if let Slot::Note(name) = slot {
            if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::L))) {
                if let Some(s) = self.sheets.get_mut(name) {
                    s.editor.toggle_prefix(ctx, editor_id(name), &mut s.doc.text, Prefix::Check);
                    s.last_edit = Some(Instant::now());
                }
            }
        }
        let zoom = ctx.input(|i| i.zoom_delta());
        if zoom != 1.0 {
            self.acts.push(Act::Font(self.layout.font_size * zoom));
        }
    }

    /// 끌어다 놓은 그림 파일을 쪽지에 넣는다(쪽지 옆 `첨부/`로 복사).
    fn take_drops(&mut self, ctx: &egui::Context, slot: &Slot) {
        let Slot::Note(name) = slot else { return };
        let files = suite_ui::dropped_files(ctx);
        if files.is_empty() {
            return;
        }
        let Some(sheet) = self.sheets.get_mut(name) else { return };
        let mut skipped = 0;
        for f in files {
            if !scan::IMAGE_EXTS.contains(&fsutil::ext_lower(&f).as_str()) {
                skipped += 1;
                continue;
            }
            match attach::import_image_file(&sheet.doc.path, &f) {
                Ok(saved) => {
                    let block = attach::image_markdown(&attach::link_target(&sheet.doc.path, &saved), "", None);
                    sheet.editor.insert_block(ctx, editor_id(name), &mut sheet.doc.text, &block);
                    sheet.last_edit = Some(Instant::now());
                }
                Err(e) => self.toast.show(ctx, format!("그림을 넣지 못했습니다 — {e:#}")),
            }
        }
        if skipped > 0 {
            self.toast.show(ctx, "쪽지에는 그림 파일만 넣을 수 있습니다");
        }
    }

    // ───────────────────────── 할 일 처리 ─────────────────────────

    fn apply(&mut self, ctx: &egui::Context) {
        for act in std::mem::take(&mut self.acts) {
            match act {
                Act::New(from) => {
                    self.new_sheet(Some(&from));
                }
                Act::Close(slot) => self.close(ctx, &slot),
                Act::Delete(slot) => self.delete(ctx, &slot),
                Act::Color(slot, c) => {
                    if let Some(p) = self.place_mut(&slot) {
                        p.color = c;
                    }
                }
                Act::Level(slot, level) => {
                    if let Some(p) = self.place_mut(&slot) {
                        p.level = level;
                    }
                    // 딸린 창은 다음에 그릴 때 창 설정이 바뀐 것을 보고 egui가 알린다. 바탕 창은 직접 알린다
                    if slot == self.root {
                        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level.egui()));
                    }
                }
                Act::Toggle(name) => {
                    let open = self.layout.notes.get(&name).is_some_and(|p| p.open) && self.sheets.contains_key(&name);
                    if open {
                        self.close(ctx, &Slot::Note(name));
                    } else {
                        self.reopen(&name);
                    }
                }
                Act::ShowAll => {
                    let names: Vec<String> = self.layout.notes.keys().cloned().collect();
                    for n in names {
                        self.reopen(&n);
                    }
                }
                Act::Today(on) => {
                    if on {
                        self.layout.today.open = true;
                        self.cascade();
                    } else {
                        self.close(ctx, &Slot::Today);
                    }
                }
                Act::Font(size) => self.layout.font_size = size.clamp(9.0, 40.0),
                Act::OpenInMemo(Slot::Note(name)) => {
                    self.save_sheet(&name);
                    if let Err(e) = handoff::launch("memo", &[self.path_of(&name).into_os_string()]) {
                        self.toast.show(ctx, format!("{e:#}"));
                    }
                }
                Act::OpenInMemo(Slot::Today) => {}
                Act::Calendar => {
                    if let Err(e) = handoff::launch("workspace", &["--calendar".into()]) {
                        self.toast.show(ctx, format!("{e:#}"));
                    }
                }
                Act::Autostart(on) => match autostart::set(on) {
                    Ok(()) => self.autostart = autostart::enabled(),
                    Err(e) => self.toast.show(ctx, format!("바꾸지 못했습니다 — {e:#}")),
                },
                Act::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
                }
            }
            self.layout_changed = Some(Instant::now());
        }
    }

    fn reopen(&mut self, name: &str) {
        if !self.sheets.contains_key(name) && !self.load_sheet(name) {
            return;
        }
        if let Some(p) = self.layout.notes.get_mut(name) {
            p.open = true;
        }
        self.cascade();
        self.ctx.send_viewport_cmd_to(Slot::Note(name.to_string()).viewport(), ViewportCommand::Focus);
    }

    /// 쪽지를 닫는다(파일은 남는다. 빈 쪽지는 지운다). 바탕 창의 쪽지면 다른 쪽지를 그 창으로 옮긴다.
    fn close(&mut self, ctx: &egui::Context, slot: &Slot) {
        let others: Vec<Slot> = self.open_slots().into_iter().filter(|s| s != slot).collect();
        if *slot == self.root && others.is_empty() {
            // 마지막 쪽지: 띄워 둔 채로 끝낸다(다음에 열면 그대로 나온다)
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            return;
        }
        if let Slot::Note(name) = slot {
            self.save_sheet(name);
            let empty = self.sheets.get(name).is_some_and(|s| s.doc.text.trim().is_empty());
            self.sheets.remove(name);
            if empty {
                let _ = std::fs::remove_file(self.path_of(name));
                self.layout.notes.remove(name);
            } else if let Some(p) = self.layout.notes.get_mut(name) {
                p.open = false;
            }
        } else {
            self.layout.today.open = false;
        }
        self.spawn.remove(slot);
        if *slot == self.root {
            self.promote(ctx, others[0].clone());
        }
    }

    /// 다른 쪽지를 바탕 창으로 옮긴다: 바탕 창을 그 쪽지의 자리·크기·높이로 옮기고, 그 쪽지의 딸린 창은 닫힌다.
    fn promote(&mut self, ctx: &egui::Context, next: Slot) {
        let place = self.place(&next).clone();
        if let Some([x, y]) = place.pos {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::OuterPosition(egui::pos2(x, y)));
        }
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::InnerSize(egui::vec2(place.size[0], place.size[1])));
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::WindowLevel(place.level.egui()));
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Title(self.title(&next)));
        self.spawn.remove(&next);
        self.root = next;
    }

    fn delete(&mut self, ctx: &egui::Context, slot: &Slot) {
        let Slot::Note(name) = slot else { return };
        let Some(sheet) = self.sheets.get_mut(name) else { return };
        // 글이 있으면 한 번 묻는다
        if !sheet.doc.text.trim().is_empty() && !sheet.confirm_delete {
            sheet.confirm_delete = true;
            return;
        }
        let others: Vec<Slot> = self.open_slots().into_iter().filter(|s| s != slot).collect();
        let path = self.path_of(name);
        // 저장한 글이 있던 쪽지는 LiteSuite 휴지통으로(허브의 저장 공간 화면에서 되찾을 수 있다)
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 0) {
            let trash = SuitePaths::get().trash_dir().join("sticky");
            let _ = std::fs::create_dir_all(&trash);
            let dst = fsutil::unique_path(&trash.join(name));
            if std::fs::rename(&path, &dst).is_err() && std::fs::copy(&path, &dst).is_ok() {
                let _ = std::fs::remove_file(&path);
            }
        }
        let _ = std::fs::remove_file(&path);
        self.sheets.remove(name);
        self.layout.notes.remove(name);
        self.spawn.remove(slot);
        if *slot == self.root {
            match others.into_iter().next() {
                Some(next) => self.promote(ctx, next),
                None => ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close),
            }
        }
        self.toast.show(ctx, "쪽지를 휴지통으로 보냈습니다");
    }

    // ───────────────────────── 저장 ─────────────────────────

    fn save_sheet(&mut self, name: &str) {
        let Some(sheet) = self.sheets.get_mut(name) else { return };
        if !sheet.doc.dirty() {
            return;
        }
        match sheet.doc.save() {
            Ok(()) => sheet.last_edit = None,
            Err(e) => self.toast.show(&self.ctx, format!("저장 실패: {e:#}")),
        }
    }

    /// 고친 쪽지 저장(입력을 멈추고 0.8초 뒤), 바깥에서 바뀐 쪽지 다시 읽기, 자리 저장.
    fn housekeeping(&mut self, ctx: &egui::Context) {
        let due: Vec<String> = self.sheets.iter().filter(|(_, s)| s.last_edit.is_some_and(|t| t.elapsed() > Duration::from_millis(800))).map(|(n, _)| n.clone()).collect();
        for name in due {
            self.save_sheet(&name);
        }
        if self.sheets.values().any(|s| s.last_edit.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        // 메모장이나 다른 PC(동기화)에서 고친 쪽지는 다시 읽는다. 창이 쉬는 동안은 깨우지 않는다
        if self.last_disk_check.elapsed() > Duration::from_secs(2) {
            self.last_disk_check = Instant::now();
            for s in self.sheets.values_mut() {
                if !s.doc.dirty() && s.doc.changed_on_disk() {
                    let _ = s.doc.reload();
                }
            }
            if self.layout.today.open {
                self.today.refresh();
            }
        }
        if let Some(t) = self.layout_changed {
            if t.elapsed() > Duration::from_millis(1500) {
                self.save_layout();
            } else {
                ctx.request_repaint_after(Duration::from_millis(1600));
            }
        }
        // 오늘 일정은 날이 바뀌거나 달력에서 고친 것을 보여야 하므로 가끔 깬다
        if self.layout.today.open {
            ctx.request_repaint_after(Duration::from_secs(60));
        }
    }

    fn save_layout(&mut self) {
        self.layout_changed = None;
        let _ = fsutil::write_json(&layout_file(), &self.layout);
    }

    fn take_commands(&mut self, ctx: &egui::Context) {
        let words: Vec<String> = self.commands.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
        for word in words {
            match word.as_str() {
                "new" => {
                    let root = self.root.clone();
                    self.new_sheet(Some(&root));
                }
                "today" => {
                    self.layout.today.open = true;
                    self.cascade();
                    ctx.send_viewport_cmd_to(Slot::Today.viewport(), ViewportCommand::Focus);
                }
                _ => {
                    // 띄워 둔 쪽지를 모두 앞으로
                    for slot in self.open_slots() {
                        let id = if slot == self.root { ViewportId::ROOT } else { slot.viewport() };
                        ctx.send_viewport_cmd_to(id, ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd_to(id, ViewportCommand::Focus);
                    }
                }
            }
        }
    }

    fn builder(&mut self, slot: &Slot) -> egui::ViewportBuilder {
        let place = self.place(slot).clone();
        let (size, pos) = *self.spawn.entry(slot.clone()).or_insert((place.size, place.pos));
        let mut b = egui::ViewportBuilder::default()
            .with_title(self.title(slot))
            .with_app_id("litesuite-sticky")
            .with_inner_size(size)
            .with_min_inner_size([170.0, 120.0])
            .with_decorations(false)
            .with_taskbar(false)
            .with_drag_and_drop(true)
            .with_window_level(place.level.egui());
        if let Some(pos) = pos {
            b = b.with_position(pos);
        }
        b
    }
}

impl suite_ui::eframe::App for Board {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.take_commands(&ctx);
        // 딸린 창들(바탕 창의 쪽지는 빼고)
        for slot in self.open_slots() {
            if slot == self.root {
                continue;
            }
            let builder = self.builder(&slot);
            ctx.show_viewport_immediate(slot.viewport(), builder, |ui, _| self.draw(ui, &slot));
        }
        let root = self.root.clone();
        self.draw(ui, &root);
        // 알림은 바탕 창에만 띄운다(모든 쪽지에 같은 알림이 뜨지 않게)
        self.toast.ui(&ctx);
        suite_ui::set_title(&ctx, &self.title(&self.root));
        self.apply(&ctx);
        self.housekeeping(&ctx);
    }

    fn on_exit(&mut self) {
        let names: Vec<String> = self.sheets.keys().cloned().collect();
        for name in names {
            self.save_sheet(&name);
        }
        self.save_layout();
        instance::forget();
        let _ = handoff::spawn_background_sync("workspace");
    }
}

fn editor_id(name: &str) -> egui::Id {
    egui::Id::unique(("sticky_editor", name))
}

/// 띠 색: 쪽지 색보다 조금 짙게.
fn darker(c: Color32) -> Color32 {
    let f = |v: u8| (v as f32 * 0.9) as u8;
    Color32::from_rgb(f(c.r()), f(c.g()), f(c.b()))
}

/// 오른쪽 아래 모서리를 끌어 크기를 바꾼다(테두리 없는 창이라 직접 그린다).
fn resize_grip(ui: &mut egui::Ui, full: egui::Rect, fill: Color32) {
    let size = 14.0;
    let rect = egui::Rect::from_min_size(full.max - egui::vec2(size, size), egui::vec2(size, size));
    let resp = ui.interact(rect, ui.scope_id().with("resize_grip"), egui::Sense::drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeSouthEast);
    }
    if resp.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(egui::ResizeDirection::SouthEast));
    }
    let stroke = egui::Stroke::new(1.0, darker(darker(fill)));
    for k in [4.0, 8.0, 12.0] {
        ui.painter().line_segment([egui::pos2(rect.max.x - k, rect.max.y - 2.0), egui::pos2(rect.max.x - 2.0, rect.max.y - k)], stroke);
    }
}

/// 쪽지 파일 이름들(`.md`, 이름 순).
fn note_files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| n.to_lowercase().ends_with(".md") && !n.starts_with('.'))
        .collect();
    v.sort();
    v
}

/// `from`에서 오른쪽 아래로 한 칸씩 내려가며 다른 쪽지와 겹치지 않는 자리.
fn free_spot(taken: &[[f32; 2]], from: [f32; 2]) -> [f32; 2] {
    (1..40)
        .map(|n| [from[0] + 28.0 * n as f32, from[1] + 28.0 * n as f32])
        .find(|c| !taken.iter().any(|t| (t[0] - c[0]).abs() < 14.0 && (t[1] - c[1]).abs() < 14.0))
        .unwrap_or([from[0] + 28.0, from[1] + 28.0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_reads_old_and_partial_files() {
        let l: Layout = serde_json::from_str(r#"{"notes":{"쪽지 1.md":{"color":3,"level":"top"}},"font_size":18}"#).unwrap();
        let p = &l.notes["쪽지 1.md"];
        assert_eq!((p.color, p.level, p.open, p.size), (3, Level::Top, true, [260.0, 250.0]));
        assert!(!l.today.open, "오늘 일정 쪽지는 처음엔 닫혀 있다");
        let back: Layout = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!(back.notes, l.notes);
    }

    #[test]
    fn only_markdown_files_are_notes() {
        let dir = std::env::temp_dir().join(format!("lite-sticky-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("첨부")).unwrap();
        for f in ["b.md", "a.MD", ".숨김.md", "그림.png"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        assert_eq!(note_files(&dir), ["a.MD", "b.md"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
