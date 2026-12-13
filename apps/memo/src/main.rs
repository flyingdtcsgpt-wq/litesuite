#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-memo — LiteSuite 초경량 메모장.
//!
//! 워크스페이스 폴더(`.md`/`.txt`)를 통합 워크스페이스(2차)와 함께 쓴다.
//! 열 때 → 백그라운드로 동기화(받기), 닫을 때 → 단명 프로세스로 동기화(올리기).
//!
//! 단축키: Ctrl+N 새 메모, Ctrl+S 저장, Ctrl+E 미리보기, Ctrl+F 찾기, Ctrl+P 메모 검색,
//! Ctrl+휠·Ctrl+=/- 글자 크기.

use suite_core::textdoc::{self as doc, Doc};
use suite_ui::markdown;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use suite_core::{handoff::LaunchArgs, settings, sync, SuitePaths};
use suite_ui::{dialog, egui, Toast};

const SCRATCH: &str = "스크래치패드.md";

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(default)]
struct MemoSettings {
    font_size: f32,
    preview: bool,
    autosave: bool,
    wrap: bool,
    last_file: Option<PathBuf>,
}

impl Default for MemoSettings {
    fn default() -> Self {
        MemoSettings { font_size: 15.0, preview: false, autosave: true, wrap: true, last_file: None }
    }
}

const USAGE: &str = "\
lite-memo — LiteSuite 메모장(텍스트·마크다운)

  lite-memo [파일.md|파일.txt]            파일을 주지 않으면 마지막에 쓰던 메모(없으면 스크래치패드)

  Ctrl+N 새 메모 · Ctrl+S 저장 · Ctrl+E 미리보기 · Ctrl+F 찾기 · Ctrl+P 메모 검색
  Ctrl+휠, Ctrl+= / Ctrl+-  글자 크기
";

fn main() {
    suite_core::help_if_asked("lite-memo", USAGE);
    let args = LaunchArgs::from_env();
    let file = args.files().into_iter().next();
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 메모",
        suite_ui::native_options("litesuite-memo", [980.0, 680.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(Memo::new(file, &cc.egui_ctx)))
        }),
    );
}

#[derive(Clone, Default)]
enum SyncState {
    #[default]
    Off,
    Running,
    Done(String),
    Failed(String),
}

struct Memo {
    workspace: PathBuf,
    notes: Vec<PathBuf>,
    doc: Doc,
    last_edit: Option<Instant>,
    last_disk_check: Instant,
    external_change: bool,
    settings: MemoSettings,
    filter: String,
    find: Option<String>,
    find_from: usize,
    rename: Option<String>,
    sync_state: Arc<Mutex<SyncState>>,
    toast: Toast,
    focus_editor: bool,
}

impl Memo {
    fn new(file: Option<PathBuf>, ctx: &egui::Context) -> Memo {
        let workspace = SuitePaths::get().workspace_dir();
        if !workspace.join(SCRATCH).exists() {
            let _ = std::fs::write(workspace.join(SCRATCH), "");
        }
        let settings: MemoSettings = settings::load("memo");
        let target = file
            .or_else(|| settings.last_file.clone().filter(|p| p.exists()))
            .unwrap_or_else(|| workspace.join(SCRATCH));
        let doc = Doc::open(&target).unwrap_or_else(|_| Doc::open(&workspace.join(SCRATCH)).expect("scratch"));
        let mut m = Memo {
            workspace,
            notes: vec![],
            doc,
            last_edit: None,
            last_disk_check: Instant::now(),
            external_change: false,
            settings,
            filter: String::new(),
            find: None,
            find_from: 0,
            rename: None,
            sync_state: Arc::default(),
            toast: Toast::default(),
            focus_editor: true,
        };
        m.refresh_list();
        m.start_sync(ctx);
        m
    }

    fn refresh_list(&mut self) {
        let mut v: Vec<PathBuf> = walkdir::WalkDir::new(&self.workspace)
            .max_depth(4)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path())
            .filter(|p| matches!(suite_core::fsutil::ext_lower(p).as_str(), "md" | "txt"))
            .collect();
        // 최근 수정 순
        v.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(p).and_then(|m| m.modified()).ok()));
        if let Some(i) = v.iter().position(|p| p.file_name().is_some_and(|n| n == SCRATCH)) {
            let s = v.remove(i);
            v.insert(0, s);
        }
        self.notes = v;
    }

    /// 열 때 동기화: 백그라운드 스레드로 돌리고, 끝나면 목록·문서를 새로 고친다.
    fn start_sync(&mut self, ctx: &egui::Context) {
        if !sync::SyncSettings::load().is_configured() {
            *self.sync_state.lock().unwrap() = SyncState::Off;
            return;
        }
        if self.doc.dirty() {
            let _ = self.doc.save();
        }
        *self.sync_state.lock().unwrap() = SyncState::Running;
        let (state, ctx) = (self.sync_state.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = sync::run(Some("workspace"));
            *state.lock().unwrap() = match r {
                Ok(reps) => SyncState::Done(reps.iter().map(|r| format!("받음 {} · 올림 {} · 충돌 {}", r.pulled.len(), r.pushed.len(), r.conflicts.len())).collect::<Vec<_>>().join(" / ")),
                Err(e) => SyncState::Failed(format!("{e:#}")),
            };
            ctx.request_repaint();
        });
    }

    fn switch_to(&mut self, path: &Path) {
        if self.doc.dirty() {
            if let Err(e) = self.doc.save() {
                self.toast.show_text(format!("저장 실패: {e:#}"));
                return;
            }
        }
        match Doc::open(path) {
            Ok(d) => {
                self.doc = d;
                self.external_change = false;
                self.settings.last_file = Some(path.to_path_buf());
                self.focus_editor = true;
            }
            Err(e) => self.toast.show_text(format!("{e:#}")),
        }
    }

    fn new_note(&mut self) {
        let name = chrono::Local::now().format("메모 %Y-%m-%d %H%M%S.md").to_string();
        let path = suite_core::fsutil::unique_path(&self.workspace.join(name));
        let _ = std::fs::write(&path, "");
        self.switch_to(&path);
        self.refresh_list();
        self.rename = Some(String::new());
    }

    fn save(&mut self) {
        if self.doc.changed_on_disk() {
            self.external_change = true;
            return;
        }
        match self.doc.save() {
            Ok(()) => self.last_edit = None,
            Err(e) => self.toast.show_text(format!("저장 실패: {e:#}")),
        }
    }

    fn title_of(p: &Path) -> String {
        p.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }
}

/// Toast를 Context 없이 쓰기 위한 작은 확장(다음 프레임에 표시).
trait ToastText {
    fn show_text(&mut self, s: String);
}
impl ToastText for Toast {
    fn show_text(&mut self, s: String) {
        PENDING.with(|p| *p.borrow_mut() = Some(s));
        let _ = self;
    }
}
thread_local! {
    static PENDING: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

impl suite_ui::eframe::App for Memo {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(s) = PENDING.with(|p| p.borrow_mut().take()) {
            self.toast.show(&ctx, s);
        }

        // 동기화가 끝났으면 목록 갱신 + 편집 안 한 문서는 새로 읽기
        let st = self.sync_state.lock().unwrap().clone();
        if let SyncState::Done(_) | SyncState::Failed(_) = st {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                self.refresh_list();
                if !self.doc.dirty() && self.doc.changed_on_disk() {
                    let _ = self.doc.reload();
                }
            }
        }

        for f in suite_ui::dropped_files(&ctx) {
            if matches!(suite_core::fsutil::ext_lower(&f).as_str(), "md" | "txt") {
                self.switch_to(&f);
            }
        }
        self.shortcuts(&ctx);

        // 자동 저장(입력 멈춘 뒤 0.8초)
        if let Some(t) = self.last_edit {
            if (self.settings.autosave || self.is_scratch()) && t.elapsed() > Duration::from_millis(800) && self.doc.dirty() {
                self.save();
            } else {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
        // 바깥에서 바뀌었는지 2초마다 확인한다. 창이 뒤에 있을 때는 깨어나지 않고(유휴 CPU 0),
        // 다시 앞으로 올 때 들어오는 포커스 이벤트로 그 자리에서 한 번 확인한다.
        if self.last_disk_check.elapsed() > Duration::from_secs(2) {
            self.last_disk_check = Instant::now();
            if !self.external_change && self.doc.changed_on_disk() {
                if self.doc.dirty() {
                    self.external_change = true;
                } else {
                    let _ = self.doc.reload();
                    self.toast.show(&ctx, "다른 곳에서 바뀐 내용을 불러왔습니다");
                }
            }
        }
        if ctx.input(|i| i.focused) {
            ctx.request_repaint_after(Duration::from_secs(2));
        }

        self.sidebar(ui, &st);
        self.status_bar(ui, &st);
        if self.external_change {
            self.conflict_bar(ui);
        }
        egui::CentralPanel::default().show(ui, |ui| self.editor(ui));
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        if self.doc.dirty() && !self.doc.changed_on_disk() {
            let _ = self.doc.save();
        }
        let _ = settings::save("memo", &self.settings);
        // 닫을 때 동기화는 별도 단명 프로세스로 넘겨 창은 바로 닫힌다
        let _ = suite_core::handoff::spawn_background_sync("workspace");
    }
}

impl Memo {
    fn is_scratch(&self) -> bool {
        self.doc.path.file_name().is_some_and(|n| n == SCRATCH)
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, KeyboardShortcut, Modifiers};
        let cmd = |k| KeyboardShortcut::new(Modifiers::COMMAND, k);
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::S))) {
            self.save();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::N))) {
            self.new_note();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::E))) {
            self.settings.preview = !self.settings.preview;
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::F))) {
            self.find = Some(self.find.take().unwrap_or_default());
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::Equals)) || i.consume_shortcut(&cmd(Key::Plus))) {
            self.settings.font_size = (self.settings.font_size + 1.0).min(40.0);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::Minus))) {
            self.settings.font_size = (self.settings.font_size - 1.0).max(9.0);
        }
        let zoom = ctx.input(|i| i.zoom_delta());
        if zoom != 1.0 {
            self.settings.font_size = (self.settings.font_size * zoom).clamp(9.0, 40.0);
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, st: &SyncState) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("notes").default_size(230.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("＋ 새 메모").on_hover_text("Ctrl+N").clicked() {
                    self.new_note();
                }
                let syncing = matches!(st, SyncState::Running);
                if ui.add_enabled(!syncing, egui::Button::new("⟳ 동기화")).clicked() {
                    self.start_sync(&ctx);
                }
            });
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("🔍 제목·내용 검색"));
            ui.separator();
            let filter = self.filter.to_lowercase();
            let mut open = None;
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for p in &self.notes {
                    let title = Memo::title_of(p);
                    if !filter.is_empty() && !title.to_lowercase().contains(&filter) {
                        // 내용 검색(작은 파일만)
                        let hit = std::fs::metadata(p).map(|m| m.len() < 512 * 1024).unwrap_or(false)
                            && std::fs::read(p).map(|b| doc::decode(&b).0.to_lowercase().contains(&filter)).unwrap_or(false);
                        if !hit {
                            continue;
                        }
                    }
                    let current = *p == self.doc.path;
                    let label = if p.file_name().is_some_and(|n| n == SCRATCH) { format!("📌 {title}") } else { title };
                    if ui.selectable_label(current, label).clicked() && !current {
                        open = Some(p.clone());
                    }
                }
            });
            if let Some(p) = open {
                self.switch_to(&p);
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, st: &SyncState) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.weak(if self.doc.dirty() { "● 편집 중" } else { "✔ 저장됨" });
                ui.weak(format!("· {}자 · {}줄", self.doc.text.chars().count(), self.doc.text.lines().count()));
                ui.weak(format!("· {}{}", self.doc.encoding.label(), if self.doc.crlf { " CRLF" } else { "" }));
                ui.separator();
                match st {
                    SyncState::Off => ui.weak("동기화 꺼짐 (허브 → 동기화에서 설정)"),
                    SyncState::Running => ui.weak("동기화 중…"),
                    SyncState::Done(s) => ui.weak(format!("동기화: {s}")),
                    SyncState::Failed(e) => ui.colored_label(egui::Color32::LIGHT_RED, format!("동기화 실패: {e}")),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.checkbox(&mut self.settings.wrap, "줄바꿈");
                    ui.checkbox(&mut self.settings.autosave, "자동 저장");
                    ui.toggle_value(&mut self.settings.preview, "미리보기").on_hover_text("Ctrl+E");
                });
            });
        });
    }

    fn conflict_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("conflict").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(egui::Color32::from_rgb(240, 190, 80), "⚠ 이 메모가 다른 곳(동기화·다른 프로그램)에서 바뀌었습니다.");
                if ui.button("바뀐 내용 불러오기(내 편집 버림)").clicked() {
                    let _ = self.doc.reload();
                    self.external_change = false;
                }
                if ui.button("내 편집을 사본으로 저장").clicked() {
                    match self.doc.save_copy_and_reload() {
                        Ok(p) => self.toast.show(&ctx, format!("사본: {}", Memo::title_of(&p))),
                        Err(e) => self.toast.show(&ctx, format!("{e:#}")),
                    }
                    self.external_change = false;
                    self.refresh_list();
                }
                if ui.button("내 편집으로 덮어쓰기").clicked() {
                    let _ = self.doc.save();
                    self.external_change = false;
                }
            });
        });
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        // 제목(파일 이름) 줄
        ui.horizontal(|ui| {
            match &mut self.rename {
                Some(name) => {
                    let r = ui.add(egui::TextEdit::singleline(name).hint_text("새 제목 입력 후 Enter").desired_width(320.0));
                    r.request_focus();
                    if r.lost_focus() {
                        let name = suite_core::settings::sanitize_name(name);
                        let ext = self.doc.path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "md".into());
                        if !name.is_empty() && name != "이름없음" && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            let target = suite_core::fsutil::unique_path(&self.doc.path.with_file_name(format!("{name}.{ext}")));
                            let _ = self.doc.save();
                            if std::fs::rename(&self.doc.path, &target).is_ok() {
                                self.doc.path = target.clone();
                                self.settings.last_file = Some(target);
                                self.refresh_list();
                            }
                        }
                        self.rename = None;
                        self.focus_editor = true;
                    }
                }
                None => {
                    ui.heading(Memo::title_of(&self.doc.path));
                    if !self.is_scratch() && ui.small_button("✏").on_hover_text("이름 바꾸기").clicked() {
                        self.rename = Some(Memo::title_of(&self.doc.path));
                    }
                    if !self.doc.path.starts_with(&self.workspace) {
                        ui.weak("(워크스페이스 밖 파일)");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("⋯", |ui| {
                            if ui.button("다른 파일 열기…").clicked() {
                                if let Some(p) = dialog::pick_file(&[("텍스트", &["md", "txt"])]) {
                                    self.switch_to(&p);
                                }
                                ui.close();
                            }
                            if ui.button("파일 위치 열기").clicked() {
                                suite_ui::reveal(&self.doc.path);
                                ui.close();
                            }
                            if ui.button("워크스페이스 폴더 바꾸기…").clicked() {
                                if let Some(d) = dialog::pick_folder() {
                                    if SuitePaths::get().set_workspace_dir(&d).is_ok() {
                                        self.workspace = d;
                                        self.refresh_list();
                                    }
                                }
                                ui.close();
                            }
                            if !self.is_scratch() && ui.button("🗑 이 메모 휴지통으로").clicked() {
                                let trash = SuitePaths::get().trash_dir().join("memo");
                                let _ = std::fs::create_dir_all(&trash);
                                let dst = suite_core::fsutil::unique_path(&trash.join(self.doc.path.file_name().unwrap_or_default()));
                                if std::fs::rename(&self.doc.path, &dst).is_ok() {
                                    let scratch = self.workspace.join(SCRATCH);
                                    self.doc = Doc::open(&scratch).expect("scratch");
                                    self.refresh_list();
                                }
                                ui.close();
                            }
                        });
                    });
                }
            }
        });

        if self.find.is_some() {
            let mut close = false;
            let mut q = self.find.take().unwrap_or_default();
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut q).hint_text("찾기 (Enter: 다음)").desired_width(220.0));
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.find_from = find_next(&self.doc.text, &q, self.find_from);
                    r.request_focus();
                }
                let count = if q.is_empty() { 0 } else { self.doc.text.matches(q.as_str()).count() };
                ui.weak(format!("{count}개"));
                close = ui.small_button("✖").clicked();
            });
            if !close {
                self.find = Some(q);
            }
        }
        ui.separator();

        let font = egui::FontId::monospace(self.settings.font_size);
        let preview = self.settings.preview;
        let mut changed = false;
        let editor_id = egui::Id::unique("memo_editor");

        let mut show_editor = |ui: &mut egui::Ui, this: &mut Memo| {
            egui::ScrollArea::vertical().id_salt("edit_scroll").auto_shrink(false).show(ui, |ui| {
                let mut te = egui::TextEdit::multiline(&mut this.doc.text)
                    .id(editor_id)
                    .font(font.clone())
                    .frame(egui::Frame::NONE)
                    .desired_width(if this.settings.wrap { f32::INFINITY } else { f32::MAX })
                    .desired_rows(30)
                    .lock_focus(true);
                if !this.settings.wrap {
                    te = te.code_editor();
                }
                let out = te.show(ui);
                if this.focus_editor {
                    out.response.request_focus();
                    this.focus_editor = false;
                }
                if out.response.changed() {
                    changed = true;
                }
                // 찾기 결과로 커서 이동
                if let Some(q) = &this.find {
                    if this.find_from > 0 && !q.is_empty() {
                        let start = this.doc.text[..this.find_from.min(this.doc.text.len())].chars().count();
                        let len = q.chars().count();
                        let mut state = out.state.clone();
                        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(start.saturating_sub(len)),
                            egui::text::CCursor::new(start),
                        )));
                        state.store(ui.ctx(), editor_id);
                    }
                }
            });
        };

        if preview {
            let w = ui.available_width() / 2.0;
            ui.horizontal_top(|ui| {
                let down = egui::Layout::top_down(egui::Align::Min);
                ui.allocate_ui_with_layout(egui::vec2(w - 6.0, ui.available_height()), down, |ui| show_editor(ui, self));
                ui.separator();
                ui.allocate_ui_with_layout(egui::vec2(w - 6.0, ui.available_height()), down, |ui| {
                    egui::ScrollArea::vertical().id_salt("preview_scroll").auto_shrink(false).show(ui, |ui| {
                        markdown::show(ui, &self.doc.text, self.settings.font_size);
                    });
                });
            });
        } else {
            show_editor(ui, self);
        }

        if changed {
            self.last_edit = Some(Instant::now());
        }
    }
}

/// `from` 이후 다음 일치 위치의 끝(바이트). 없으면 처음부터 다시.
fn find_next(text: &str, q: &str, from: usize) -> usize {
    if q.is_empty() {
        return 0;
    }
    let from = from.min(text.len());
    let start = if text.is_char_boundary(from) { from } else { 0 };
    match text[start..].find(q) {
        Some(i) => start + i + q.len(),
        None => text.find(q).map(|i| i + q.len()).unwrap_or(0),
    }
}
