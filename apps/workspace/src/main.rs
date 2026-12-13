#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-workspace — LiteSuite 통합 로컬 워크스페이스.
//!
//! 메모장과 같은 폴더를 쓰는 문서·달력·마인드맵·가계부 보기. 모든 데이터는 평문 파일이고,
//! 열 때(백그라운드)·닫을 때(단명 프로세스)·직접 누를 때만 동기화한다.

mod calendar;
mod docs;
mod ledger;
mod mindmap;
mod store;

use chrono::{Datelike, NaiveDate, Weekday};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use suite_core::{handoff::LaunchArgs, settings, sync, SuitePaths};
use suite_ui::{dialog, egui, Toast};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, PartialEq, Default)]
pub enum Tab {
    #[default]
    Docs,
    Calendar,
    MindMap,
    Ledger,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(default)]
pub struct WsSettings {
    tab: Tab,
    font_size: f32,
    week_starts_monday: bool,
    last_doc: Option<PathBuf>,
    pub expense_categories: Vec<String>,
    pub income_categories: Vec<String>,
    pub pay_methods: Vec<String>,
}

impl Default for WsSettings {
    fn default() -> Self {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
        WsSettings {
            tab: Tab::Docs,
            font_size: 15.0,
            week_starts_monday: false,
            last_doc: None,
            expense_categories: v(&["식비", "카페·간식", "교통", "주거·통신", "생활용품", "의료·건강", "문화·여가", "교육", "경조사", "기타"]),
            income_categories: v(&["월급", "부수입", "용돈", "이자", "기타"]),
            pay_methods: v(&["카드", "현금", "계좌이체"]),
        }
    }
}

/// 보기 사이에서 주고받는 요청.
pub enum Action {
    OpenDoc(PathBuf),
}

pub fn weekday_ko(d: NaiveDate) -> &'static str {
    weekday_name(d.weekday())
}

pub fn weekday_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "월",
        Weekday::Tue => "화",
        Weekday::Wed => "수",
        Weekday::Thu => "목",
        Weekday::Fri => "금",
        Weekday::Sat => "토",
        Weekday::Sun => "일",
    }
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1).and_then(|d| d.pred_opt()).map(|d| d.day()).unwrap_or(30)
}

/// 동기화가 남긴 충돌 사본 안내 줄. 처리하면 목록에서 뺀다.
pub fn conflict_banner(ui: &mut egui::Ui, copies: &mut Vec<PathBuf>, msg: &mut Option<String>) {
    let mut done = vec![];
    egui::Frame::new().fill(egui::Color32::from_rgb(90, 70, 20)).inner_margin(6.0).corner_radius(4.0).show(ui, |ui| {
        ui.colored_label(egui::Color32::from_rgb(250, 210, 120), format!("⚠ 다른 기기와 동시에 고쳐진 파일이 {}개 있습니다. 합치면 두 쪽 내용을 모두 남깁니다.", copies.len()));
        for (i, c) in copies.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(c.file_name().unwrap_or_default().to_string_lossy());
                if ui.small_button("원본에 합치기").clicked() {
                    *msg = Some(match store::resolve_by_merge(c) {
                        Ok(_) => "합쳤습니다".into(),
                        Err(e) => format!("{e:#}"),
                    });
                    done.push(i);
                }
                if ui.small_button("사본 버리기").on_hover_text("보관함으로 옮깁니다").clicked() {
                    let _ = store::discard(c);
                    done.push(i);
                }
            });
        }
    });
    for i in done.into_iter().rev() {
        copies.remove(i);
    }
}

const USAGE: &str = "\
lite-workspace — LiteSuite 워크스페이스(문서·달력·마인드맵·가계부)

  lite-workspace [파일]                   메모와 같은 폴더의 평문 파일을 쓴다
";

fn main() {
    suite_core::help_if_asked("lite-workspace", USAGE);
    let args = LaunchArgs::from_env();
    let file = args.files().into_iter().next();
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 워크스페이스",
        suite_ui::native_options("litesuite-workspace", [1200.0, 780.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(App::new(file, &cc.egui_ctx)))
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

struct App {
    root: PathBuf,
    settings: WsSettings,
    docs: docs::DocsView,
    calendar: calendar::CalendarView,
    mindmap: mindmap::MindMapView,
    ledger: ledger::LedgerView,
    sync_state: Arc<Mutex<SyncState>>,
    sync_seen: bool,
    last_poll: Instant,
    toast: Toast,
}

impl App {
    fn new(file: Option<PathBuf>, ctx: &egui::Context) -> App {
        let root = SuitePaths::get().workspace_dir();
        let settings: WsSettings = settings::load("workspace");
        let mut app = App {
            docs: docs::DocsView::new(&root),
            calendar: calendar::CalendarView::new(&root),
            mindmap: mindmap::MindMapView::new(&root),
            ledger: ledger::LedgerView::new(&root),
            root,
            settings,
            sync_state: Arc::default(),
            sync_seen: true,
            last_poll: Instant::now(),
            toast: Toast::default(),
        };
        match file {
            Some(f) => {
                app.open_path(&f);
            }
            None => {
                if let Some(p) = app.settings.last_doc.clone().filter(|p| p.exists()) {
                    app.docs.open(&p);
                }
            }
        }
        app.start_sync(ctx);
        app
    }

    /// 파일 종류에 맞는 보기로 연다.
    fn open_path(&mut self, p: &Path) {
        let in_mm = p.parent().is_some_and(|d| d.file_name().is_some_and(|n| n == store::MINDMAP));
        if suite_core::fsutil::ext_lower(p) == "csv" {
            self.settings.tab = Tab::Ledger;
        } else if in_mm {
            self.mindmap.open(p);
            self.settings.tab = Tab::MindMap;
        } else {
            self.docs.open(p);
            self.settings.tab = Tab::Docs;
        }
    }

    fn start_sync(&mut self, ctx: &egui::Context) {
        if !sync::SyncSettings::load().is_configured() {
            *self.sync_state.lock().unwrap() = SyncState::Off;
            return;
        }
        self.docs.flush();
        self.mindmap.flush();
        *self.sync_state.lock().unwrap() = SyncState::Running;
        self.sync_seen = false;
        let (state, ctx) = (self.sync_state.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = sync::run(Some("workspace"));
            *state.lock().unwrap() = match r {
                Ok(reps) => SyncState::Done(
                    reps.iter()
                        .map(|r| format!("받음 {} · 올림 {} · 충돌 {}", r.pulled.len(), r.pushed.len(), r.conflicts.len()))
                        .collect::<Vec<_>>()
                        .join(" / "),
                ),
                Err(e) => SyncState::Failed(format!("{e:#}")),
            };
            ctx.request_repaint();
        });
    }

    fn reload_all(&mut self) {
        self.docs.refresh();
        self.calendar.reload();
        self.mindmap.refresh_list();
        self.ledger.reload();
    }

    fn set_root(&mut self, d: &Path) {
        if SuitePaths::get().set_workspace_dir(d).is_ok() {
            self.root = d.to_path_buf();
            self.docs.set_root(d);
            self.calendar.set_root(d);
            self.mindmap.set_root(d);
            self.ledger.set_root(d);
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, st: &SyncState) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("ws_top").show(ui, |ui| {
            ui.horizontal(|ui| {
                let tabs = [(Tab::Docs, "📄 문서"), (Tab::Calendar, "📅 달력"), (Tab::MindMap, "🧠 마인드맵"), (Tab::Ledger, "💰 가계부")];
                for (t, label) in tabs {
                    let r = ui.selectable_value(&mut self.settings.tab, t, egui::RichText::new(label).size(15.0));
                    if r.clicked() {
                        self.docs.flush();
                        self.mindmap.flush();
                        if t == Tab::Calendar {
                            self.calendar.reload();
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.menu_button("⋯", |ui| {
                        if ui.button("워크스페이스 폴더 열기").clicked() {
                            suite_ui::reveal(&self.root);
                            ui.close();
                        }
                        if ui.button("워크스페이스 폴더 바꾸기…").clicked() {
                            if let Some(d) = dialog::pick_folder() {
                                self.docs.flush();
                                self.mindmap.flush();
                                self.set_root(&d);
                            }
                            ui.close();
                        }
                        ui.checkbox(&mut self.settings.week_starts_monday, "달력: 월요일부터");
                        ui.horizontal(|ui| {
                            ui.label("글자 크기");
                            ui.add(egui::DragValue::new(&mut self.settings.font_size).range(10.0..=32.0));
                        });
                    });
                    let syncing = matches!(st, SyncState::Running);
                    if ui.add_enabled(!syncing, egui::Button::new("⟳ 동기화")).clicked() {
                        self.start_sync(&ctx);
                    }
                    match st {
                        SyncState::Off => ui.weak("동기화 꺼짐"),
                        SyncState::Running => ui.weak("동기화 중…"),
                        SyncState::Done(s) => ui.weak(s.as_str()),
                        SyncState::Failed(e) => ui.colored_label(egui::Color32::LIGHT_RED, "동기화 실패").on_hover_text(e.as_str()),
                    };
                });
            });
        });
    }
}

impl suite_ui::eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        let st = self.sync_state.lock().unwrap().clone();
        if !self.sync_seen && matches!(st, SyncState::Done(_) | SyncState::Failed(_)) {
            self.sync_seen = true;
            self.reload_all();
            if let SyncState::Done(s) = &st {
                self.toast.show(&ctx, format!("동기화 완료: {s}"));
            }
        }
        for f in suite_ui::dropped_files(&ctx) {
            if matches!(suite_core::fsutil::ext_lower(&f).as_str(), "md" | "txt") {
                self.open_path(&f);
            }
        }

        // 바깥 변경 확인·자동 저장
        self.docs.poll_disk(&ctx);
        if self.last_poll.elapsed() > Duration::from_secs(2) {
            self.last_poll = Instant::now();
            match self.settings.tab {
                Tab::Calendar => self.calendar.poll_disk(),
                Tab::MindMap => {}
                Tab::Ledger => self.ledger.poll_disk(),
                Tab::Docs => {}
            }
        }
        self.mindmap.poll_disk(&ctx);
        // 창이 뒤에 있을 때는 깨어나지 않는다(유휴 CPU 0). 다시 앞으로 오면 포커스 이벤트로 바로 확인한다.
        if ctx.input(|i| i.focused) {
            ctx.request_repaint_after(Duration::from_secs(2));
        }

        self.top_bar(ui, &st);
        let font = self.settings.font_size;
        let week_mon = self.settings.week_starts_monday;
        let mut action = None;
        egui::CentralPanel::default().show(ui, |ui| match self.settings.tab {
            Tab::Docs => self.docs.ui(ui, font),
            Tab::Calendar => action = self.calendar.ui(ui, week_mon),
            Tab::MindMap => self.mindmap.ui(ui),
            Tab::Ledger => self.ledger.ui(ui, &mut self.settings),
        });
        if let Some(Action::OpenDoc(p)) = action {
            self.docs.refresh();
            self.docs.open(&p);
            self.settings.tab = Tab::Docs;
        }
        if let Some(p) = self.docs.current() {
            if self.settings.last_doc.as_deref() != Some(p) {
                self.settings.last_doc = Some(p.to_path_buf());
            }
        }
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        self.docs.flush();
        self.mindmap.flush();
        let _ = settings::save("workspace", &self.settings);
        let _ = suite_core::handoff::spawn_background_sync("workspace");
    }
}
