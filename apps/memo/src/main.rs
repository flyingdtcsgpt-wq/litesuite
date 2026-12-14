#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-memo — LiteSuite 메모장.
//!
//! 워크스페이스 폴더(`.md`/`.txt`)를 통합 워크스페이스(2차)와 함께 쓴다.
//! 열 때 → 백그라운드로 동기화(받기), 닫을 때 → 단명 프로세스로 동기화(올리기).
//!
//! 메모는 언제나 보통 마크다운 텍스트다. 그림·스케치는 메모 옆 `첨부/` 폴더에 파일로 두고 메모에는
//! 링크 한 줄만 적으며, 편집기가 그 줄 아래에 그림을 바로 보여 준다(`suite-note`).
//!
//! 녹음도 `첨부/` 폴더에 WAV 파일로 두고, 녹음하면서 적은 줄의 시각 표시(`[3:12]`)를 누르면 그 대목부터 들려준다.
//!
//! 단축키: Ctrl+N 새 메모, Ctrl+S 저장, Ctrl+E 미리보기, Ctrl+F 찾기, Ctrl+L 할 일(체크 상자),
//! Ctrl+T 녹음 시각 표시, Ctrl+휠·Ctrl+=/- 글자 크기.

mod organize;
mod panels;
mod record;
mod tools;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use suite_core::textdoc::Doc;
use suite_core::{handoff::LaunchArgs, settings, sync, SuitePaths};
use suite_note::editor::{NoteEditor, Prefix};
use suite_ui::{egui, Toast};

const SCRATCH: &str = "스크래치패드.md";

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(default)]
struct MemoSettings {
    font_size: f32,
    preview: bool,
    autosave: bool,
    wrap: bool,
    /// 글자 너비가 같은 글꼴로 쓴다(표·코드를 맞춰 쓸 때)
    monospace: bool,
    /// 계산기 패널을 열어 둔다
    calculator: bool,
    /// 녹음할 장치(없으면 기본 마이크)
    mic: Option<String>,
    /// 녹음하는 동안 새 줄마다 그때의 시각을 적는다
    auto_stamp: bool,
    last_file: Option<PathBuf>,
}

impl Default for MemoSettings {
    fn default() -> Self {
        MemoSettings { font_size: 15.0, preview: false, autosave: true, wrap: true, monospace: false, calculator: false, mic: None, auto_stamp: true, last_file: None }
    }
}

const USAGE: &str = "\
lite-memo — LiteSuite 메모장(텍스트·마크다운, 그림·스케치·계산·녹음)

  lite-memo [파일.md|파일.txt]            파일을 주지 않으면 마지막에 쓰던 메모(없으면 스크래치패드)

  Ctrl+N 새 메모 · Ctrl+S 저장 · Ctrl+E 미리보기 · Ctrl+F 찾기 · Ctrl+L 할 일(체크 상자)
  Ctrl+T 녹음 시각 표시 · Ctrl+휠, Ctrl+= / Ctrl+-  글자 크기
  그림: 붙여 넣기(Ctrl+V)·끌어다 놓기 → 메모 옆 `첨부` 폴더에 저장되고 메모 안에 바로 보입니다
        브라우저에서 끌어 오거나 복사한 그림은 아래에 출처(주소)도 같이 적습니다
  계산: 줄 끝에 = 를 치면 답이 보이고 Tab으로 적습니다 (예: 1200*3 + 4500 =)
  녹음: 🎙 녹음 → 메모 옆 `첨부` 폴더에 WAV로 저장됩니다. 녹음하며 적은 줄의 [3:12]를 누르면 그 대목부터 들립니다
";

fn main() {
    suite_core::help_if_asked("lite-memo", USAGE);
    let args = LaunchArgs::from_env();
    let file = args.files().into_iter().next();
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 메모",
        suite_ui::native_options("litesuite-memo", [1040.0, 700.0]),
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
    ctx: egui::Context,
    workspace: PathBuf,
    notes: Vec<PathBuf>,
    doc: Doc,
    last_edit: Option<Instant>,
    last_disk_check: Instant,
    external_change: bool,
    settings: MemoSettings,
    filter: String,
    /// (검색어, 맞는 메모들). 검색어나 목록이 바뀌면 다시 찾는다
    filter_hits: Option<(String, Vec<PathBuf>)>,
    find: Option<String>,
    /// 마지막으로 찾은 곳(바이트 범위)
    found: Option<std::ops::Range<usize>>,
    focus_find: bool,
    rename: Option<String>,
    sync_state: Arc<Mutex<SyncState>>,
    toast: Toast,
    focus_editor: bool,
    editor: NoteEditor,
    /// 스케치 판. 창을 닫아도 그리던 것은 남는다(메모에 넣으면 비운다)
    sketch: suite_note::sketch::Sketch,
    sketch_open: bool,
    calculator: tools::Calculator,
    /// 정리할지 묻는 중인 "쓰지 않는 첨부 파일" 목록
    cleanup: Option<Vec<PathBuf>>,
    /// 녹음기와 재생기
    deck: record::Deck,
    /// AI로 정리(선택)
    organizer: organize::Organizer,
    /// 뒤에서 내려받은 그림이 돌아오는 길
    fetched: (std::sync::mpsc::Sender<tools::Fetched>, std::sync::mpsc::Receiver<tools::Fetched>),
    /// 창에 끌어 놓은 것을 직접 받는 통로(브라우저의 그림과 출처까지 받으려고). 첫 프레임에 단다
    #[cfg(windows)]
    drops: Option<suite_note::grab::Drops>,
    #[cfg(windows)]
    drops_tried: bool,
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
            ctx: ctx.clone(),
            workspace,
            notes: vec![],
            doc,
            last_edit: None,
            last_disk_check: Instant::now(),
            external_change: false,
            settings,
            filter: String::new(),
            filter_hits: None,
            find: None,
            found: None,
            focus_find: false,
            rename: None,
            sync_state: Arc::default(),
            toast: Toast::default(),
            focus_editor: true,
            editor: NoteEditor::default(),
            sketch: Default::default(),
            sketch_open: false,
            calculator: tools::Calculator::default(),
            cleanup: None,
            deck: record::Deck::new(ctx),
            organizer: Default::default(),
            fetched: std::sync::mpsc::channel(),
            #[cfg(windows)]
            drops: None,
            #[cfg(windows)]
            drops_tried: false,
        };
        m.refresh_list();
        m.start_sync();
        m
    }

    fn editor_id() -> egui::Id {
        egui::Id::unique("memo_editor")
    }

    /// 잠깐 보였다 사라지는 알림.
    fn notify(&mut self, text: impl Into<String>) {
        self.toast.show(&self.ctx, text);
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
        self.filter_hits = None;
    }

    /// 열 때 동기화: 백그라운드 스레드로 돌리고, 끝나면 목록·문서를 새로 고친다.
    fn start_sync(&mut self) {
        if !sync::SyncSettings::load().is_configured() {
            *self.sync_state.lock().unwrap() = SyncState::Off;
            return;
        }
        if self.doc.dirty() {
            let _ = self.doc.save();
        }
        *self.sync_state.lock().unwrap() = SyncState::Running;
        let (state, ctx) = (self.sync_state.clone(), self.ctx.clone());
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
                self.notify(format!("저장 실패: {e:#}"));
                return;
            }
        }
        match Doc::open(path) {
            Ok(d) => self.show_doc(d),
            Err(e) => self.notify(format!("{e:#}")),
        }
    }

    /// 연 문서를 화면에 올린다. 앞 메모의 그림·커서·되돌리기 기록은 비운다.
    fn show_doc(&mut self, doc: Doc) {
        self.settings.last_file = Some(doc.path.clone());
        self.doc = doc;
        self.external_change = false;
        self.last_edit = None;
        self.found = None;
        self.focus_editor = true;
        self.editor.reset(&self.ctx, Self::editor_id());
        // 듣던 녹음은 앞 메모의 것이다(녹음은 메모를 바꿔도 이어진다)
        self.deck.stop_playing();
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
            Err(e) => self.notify(format!("저장 실패: {e:#}")),
        }
    }

    /// 글이 바뀌었다(자동 저장 시계를 다시 돌린다).
    fn touched(&mut self) {
        self.last_edit = Some(Instant::now());
        self.found = None;
    }

    fn title_of(p: &Path) -> String {
        p.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }

    fn is_scratch(&self) -> bool {
        self.doc.path.file_name().is_some_and(|n| n == SCRATCH)
    }
}

impl suite_ui::eframe::App for Memo {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.watch_drops(frame);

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

        self.take_dropped(&ctx);
        self.take_fetched();
        self.take_pasted(&ctx);
        self.watch_audio(&ctx);
        self.watch_organize(&ctx);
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
                    self.notify("다른 곳에서 바뀐 내용을 불러왔습니다");
                }
            }
        }
        if ctx.input(|i| i.focused) {
            ctx.request_repaint_after(Duration::from_secs(2));
        }

        // 떠 있는 창은 글상자보다 먼저 그린다(스케치의 Ctrl+Z가 글상자로 가지 않게)
        self.sketch_window(&ctx);
        self.cleanup_window(&ctx);
        self.organize_window(&ctx);

        self.sidebar(ui, &st);
        self.status_bar(ui, &st);
        if self.external_change {
            self.conflict_bar(ui);
        }
        if self.settings.calculator {
            self.calculator_panel(ui);
        }
        egui::CentralPanel::default().show(ui, |ui| self.editor_area(ui));
        suite_ui::drop_overlay_when(&ctx, self.drag_hovering(&ctx), "메모(.md·.txt)는 열고, 그림과 글은 이 메모에 넣습니다");
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        // 녹음하고 있었으면 파일을 마무리한다
        self.stop_recording();
        self.organizer.cancel();
        if self.doc.dirty() && !self.doc.changed_on_disk() {
            let _ = self.doc.save();
        }
        let _ = settings::save("memo", &self.settings);
        // 닫을 때 동기화는 별도 단명 프로세스로 넘겨 창은 바로 닫힌다
        let _ = suite_core::handoff::spawn_background_sync("workspace");
    }
}

impl Memo {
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
            self.focus_find = true;
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::L))) {
            self.toggle_prefix(Prefix::Check);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::T))) {
            self.insert_stamp();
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
}

/// `from` 이후 다음 일치 위치(바이트 범위). 끝까지 없으면 처음부터 다시 찾는다. 영문 대소문자는 가리지 않는다.
fn find_next(text: &str, q: &str, from: usize) -> Option<std::ops::Range<usize>> {
    if q.is_empty() {
        return None;
    }
    // 영문만 소문자로 바꾸므로 바이트 위치가 원래 글과 같다
    let (hay, needle) = (text.to_ascii_lowercase(), q.to_ascii_lowercase());
    let from = from.min(hay.len());
    let start = if hay.is_char_boundary(from) { from } else { 0 };
    let at = hay[start..].find(&needle).map(|i| start + i).or_else(|| hay.find(&needle))?;
    Some(at..at + needle.len())
}

/// 글에 `q`가 몇 번 나오는지(영문 대소문자는 가리지 않는다).
fn count_matches(text: &str, q: &str) -> usize {
    if q.is_empty() {
        return 0;
    }
    text.to_ascii_lowercase().matches(&q.to_ascii_lowercase()).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_goes_on_from_the_last_hit_and_wraps_around() {
        let text = "가나다 가나 라";
        assert_eq!(find_next(text, "가나", 0), Some(0..6));
        assert_eq!(find_next(text, "가나", 6), Some(10..16));
        assert_eq!(find_next(text, "가나", 16), Some(0..6), "끝까지 갔으면 처음부터");
        assert_eq!(find_next(text, "없음", 0), None);
        assert_eq!(find_next(text, "", 0), None);
        assert_eq!(find_next(text, "가나", 1), Some(0..6), "글자 중간에서 시작하면 처음부터 본다");
        assert_eq!(find_next("Todo: 우유, TODO: 달걀", "todo", 1), Some(14..18), "영문 대소문자는 가리지 않는다");
        assert_eq!(count_matches("Todo: 우유, TODO: 달걀", "todo"), 2);
        assert_eq!(count_matches("가나다", ""), 0);
    }
}
