//! 허브 관리 창. 탭: 모듈 / 연결 / 공용 엔진 / 작업 바구니 / 동기화 / 정보.

use crate::{assoc, engine, packages::{self, HubSettings}};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use suite_core::{basket::Basket, catalog::{self, Area}, engines, fsutil, handoff, registry, sync, SuitePaths};
use suite_ui::{dialog, egui, Toast};

#[derive(Clone, Copy, PartialEq)]
pub enum Tab { Modules, Assoc, Engines, Basket, Sync, About }

pub fn run(tab: Tab) {
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 허브",
        suite_ui::native_options("litesuite-hub", [900.0, 620.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(Hub::new(tab)))
        }),
    );
}

/// 백그라운드 작업 하나(내려받기·동기화·설치).
struct Task {
    label: String,
    result: Arc<Mutex<Option<Result<String, String>>>>,
    progress: Option<Arc<engine::DlProgress>>,
}

struct Hub {
    tab: Tab,
    settings: HubSettings,
    sync_settings: sync::SyncSettings,
    exclude_text: String,
    task: Option<Task>,
    log: Vec<String>,
    toast: Toast,
    basket: Basket,
}

impl Hub {
    fn new(tab: Tab) -> Hub {
        let sync_settings = sync::SyncSettings::load();
        Hub {
            tab,
            settings: HubSettings::load(),
            exclude_text: sync_settings.exclude_exts.join(", "),
            sync_settings,
            task: None,
            log: vec![],
            toast: Toast::default(),
            basket: Basket::load(),
        }
    }

    fn spawn(&mut self, ctx: &egui::Context, label: &str, progress: Option<Arc<engine::DlProgress>>, f: impl FnOnce() -> anyhow::Result<String> + Send + 'static) {
        if self.task.is_some() {
            return;
        }
        let result = Arc::new(Mutex::new(None));
        let (r, ctx) = (result.clone(), ctx.clone());
        std::thread::spawn(move || {
            *r.lock().unwrap() = Some(f().map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
        self.task = Some(Task { label: label.to_string(), result, progress });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(t) = &self.task else { return };
        let done = t.result.lock().unwrap().take();
        match done {
            None => ctx.request_repaint_after(std::time::Duration::from_millis(150)),
            Some(r) => {
                let msg = match r {
                    Ok(m) => format!("✔ {}: {m}", t.label),
                    Err(e) => format!("✖ {}: {e}", t.label),
                };
                self.toast.show(ctx, msg.clone());
                self.log.insert(0, format!("{} {msg}", chrono::Local::now().format("%H:%M:%S")));
                self.task = None;
            }
        }
    }
}

impl suite_ui::eframe::App for Hub {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        let dropped = suite_ui::dropped_files(&ctx);
        if !dropped.is_empty() {
            let _ = Basket::add(&dropped, "hub");
            self.basket = Basket::load();
            self.tab = Tab::Basket;
        }

        egui::Panel::left("nav").exact_size(150.0).show(ui, |ui| {
            ui.add_space(6.0);
            ui.heading("LiteSuite");
            ui.weak(format!("v{}", suite_core::SUITE_VERSION));
            ui.add_space(8.0);
            for (t, label) in [
                (Tab::Modules, "🧩 모듈"),
                (Tab::Assoc, "🔗 연결·우클릭"),
                (Tab::Engines, "⚙ 공용 엔진"),
                (Tab::Basket, "🧺 작업 바구니"),
                (Tab::Sync, "☁ 동기화"),
                (Tab::About, "ℹ 정보"),
            ] {
                if ui.add_sized([136.0, 28.0], egui::Button::selectable(self.tab == t, label)).clicked() {
                    self.tab = t;
                    if t == Tab::Basket {
                        self.basket = Basket::load();
                    }
                }
            }
        });
        egui::Panel::bottom("task").show(ui, |ui| {
            ui.horizontal(|ui| match &self.task {
                Some(t) => {
                    ui.spinner();
                    ui.label(&t.label);
                    if let Some(p) = &t.progress {
                        let (d, tot) = (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
                        if tot > 0 {
                            ui.add(egui::ProgressBar::new(d as f32 / tot as f32).desired_width(200.0));
                        }
                        ui.weak(fsutil::human_size(d));
                    }
                }
                None => {
                    ui.weak(self.log.first().cloned().unwrap_or_else(|| "허브는 상주하지 않습니다. 관리가 끝나면 닫으세요.".into()));
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.tab {
                Tab::Modules => self.modules(ui),
                Tab::Assoc => self.assoc(ui),
                Tab::Engines => self.engines(ui),
                Tab::Basket => self.basket_tab(ui),
                Tab::Sync => self.sync_tab(ui),
                Tab::About => self.about(ui),
            });
        });
        suite_ui::drop_overlay(&ctx, "놓으면 작업 바구니에 담기");
        self.toast.ui(&ctx);
    }
}

impl Hub {
    fn modules(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.heading("모듈");
        ui.horizontal(|ui| {
            ui.label("패키지 폴더:");
            let src = self.settings.package_source.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(설정 안 됨)".into());
            ui.add(egui::Label::new(egui::RichText::new(src).monospace()).truncate());
            if ui.button("변경…").clicked() {
                if let Some(d) = dialog::pick_folder() {
                    self.settings.package_source = Some(d);
                    let _ = self.settings.save();
                }
            }
            if let Some(src) = self.settings.package_source.clone() {
                if ui.button("업데이트 확인").clicked() {
                    self.spawn(&ctx, "업데이트", None, move || {
                        let ups = packages::updates(&src)?;
                        if ups.is_empty() {
                            return Ok("모두 최신입니다".into());
                        }
                        let mut done = vec![];
                        for (id, from, to) in ups {
                            packages::install(&src, &id)?;
                            done.push(format!("{id} {from}→{to}"));
                        }
                        Ok(done.join(", "))
                    });
                }
            }
        });
        ui.separator();

        let index = self.settings.package_source.as_ref().and_then(|s| packages::read_index(s).ok());
        let inst = registry::Installed::load();
        for area in [Area::Core, Area::ViewArchive, Area::Convert, Area::Knowledge] {
            ui.add_space(6.0);
            ui.strong(area.label());
            egui::Grid::new(area.label()).striped(true).num_columns(5).min_col_width(60.0).show(ui, |ui| {
                for m in catalog::MODULES.iter().filter(|m| m.area == area) {
                    ui.horizontal(|ui| {
                        ui.set_min_width(190.0);
                        ui.label(egui::RichText::new(m.name).strong()).on_hover_text(m.summary);
                    });
                    ui.horizontal(|ui| {
                        ui.set_min_width(30.0);
                        ui.weak(format!("{}차", m.phase));
                    });
                    let installed = inst.modules.get(m.id);
                    let exe = registry::find_exe(m.id);
                    let status_cell = |ui: &mut egui::Ui| ui.set_min_width(110.0);
                    ui.horizontal(|ui| { status_cell(ui); match (installed, m.implemented) {
                        (Some(i), _) => ui.label(format!("✔ {} ({})", i.version, if i.source == "bundled" { "번들" } else { "패키지" })),
                        (None, true) if exe.is_some() => ui.label("✔ 번들"),
                        (None, true) => ui.weak("설치 안 됨"),
                        (None, false) => ui.weak("예정"),
                    }; });
                    ui.horizontal(|ui| {
                        ui.set_min_width(130.0);
                        ui.weak(m.sync.label());
                    });
                    ui.horizontal(|ui| {
                        if m.id != "hub" && exe.is_some() && ui.small_button("실행").clicked() {
                            if let Err(e) = handoff::launch(m.id, &[]) {
                                self.toast.show(&ctx, format!("{e:#}"));
                            }
                        }
                        let available = index.as_ref().and_then(|ix| ix.modules.iter().find(|e| e.id == m.id));
                        if let (Some(entry), Some(src)) = (available, self.settings.package_source.clone()) {
                            let label = match installed {
                                Some(i) if packages::version_newer(&entry.version, &i.version) => format!("업데이트 {}", entry.version),
                                Some(_) => String::new(),
                                None => format!("설치 {}", entry.version),
                            };
                            if !label.is_empty() && ui.small_button(label).clicked() {
                                let id = m.id;
                                self.spawn(&ctx, &format!("{} 설치", m.name), None, move || Ok(format!("버전 {}", packages::install(&src, id)?)));
                            }
                        }
                        if m.id != "hub" && (installed.is_some() || exe.is_some()) && ui.small_button("제거").clicked() {
                            match packages::uninstall(m.id) {
                                Ok(()) => self.toast.show(&ctx, format!("{} 제거됨", m.name)),
                                Err(e) => self.toast.show(&ctx, format!("{e:#}")),
                            }
                        }
                    });
                    ui.end_row();
                }
            });
        }
    }

    fn assoc(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.heading("확장자 연결 · 탐색기 우클릭 메뉴");
        ui.label("현재 사용자 계정에만 등록합니다(관리자 권한 불필요).");
        ui.weak("Windows 10/11은 프로그램이 '기본 앱'을 직접 바꾸지 못하게 막습니다. 아래에서 등록한 뒤 [기본 앱 설정 열기]에서 LiteSuite를 고르세요.");
        ui.separator();
        let mut changed = false;
        for m in catalog::MODULES.iter().filter(|m| m.implemented && (!m.open_exts.is_empty() || !m.verbs.is_empty())) {
            ui.strong(m.name);
            ui.indent(m.id, |ui| {
                if !m.open_exts.is_empty() {
                    let mut on = self.settings.assoc_open.iter().any(|i| i == m.id);
                    if ui.checkbox(&mut on, format!("연결 프로그램에 등록: {}", m.open_exts.join(", "))).changed() {
                        self.settings.assoc_open.retain(|i| i != m.id);
                        if on {
                            self.settings.assoc_open.push(m.id.into());
                        }
                        changed = true;
                    }
                }
                for v in m.verbs {
                    let mut on = self.settings.assoc_verbs.iter().any(|k| k == v.key);
                    let scope = if v.exts.is_empty() { "모든 파일·폴더".to_string() } else { v.exts.join(", ") };
                    if ui.checkbox(&mut on, format!("우클릭 '{}' ({scope})", v.label.trim_start_matches("LiteSuite: "))).changed() {
                        self.settings.assoc_verbs.retain(|k| k != v.key);
                        if on {
                            self.settings.assoc_verbs.push(v.key.into());
                        }
                        changed = true;
                    }
                }
            });
        }
        if changed {
            let _ = self.settings.save();
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("적용").clicked() {
                let msg = assoc::apply(&self.settings).unwrap_or_else(|e| format!("{e:#}"));
                self.toast.show(&ctx, msg);
            }
            if ui.button("모두 제거").clicked() {
                let msg = assoc::remove_all().map(|_| "제거했습니다".to_string()).unwrap_or_else(|e| format!("{e:#}"));
                self.toast.show(&ctx, msg);
            }
            if ui.button(".reg로 내보내기…").clicked() {
                if let Some(p) = dialog::save_file("litesuite-assoc.reg", &[("레지스트리", &["reg"])]) {
                    let plan = assoc::plan(&self.settings);
                    let msg = assoc::write_reg_file(&plan, &p).map(|_| format!("{}개 키 → {}", plan.keys.len(), p.display())).unwrap_or_else(|e| format!("{e:#}"));
                    self.toast.show(&ctx, msg);
                }
            }
            if cfg!(windows) && ui.button("기본 앱 설정 열기").clicked() {
                assoc::open_default_apps_settings();
            }
        });
        ui.weak("여러 파일을 골라 우클릭해도 한 번에 처리됩니다(작업 모으기).");
    }

    fn engines(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.heading("공용 엔진");
        ui.label("엔진은 한 곳에만 두고 여러 모듈이 같이 씁니다. 동기화 대상이 아닙니다.");
        ui.separator();
        for e in engines::ENGINES {
            ui.horizontal(|ui| {
                ui.strong(e.name);
                ui.weak(format!("· 사용: {}", e.used_by));
            });
            ui.indent(e.id, |ui| {
                match e.locate() {
                    Some(p) => {
                        ui.label(format!("✔ {}", p.display()));
                    }
                    None => {
                        ui.weak("설치되어 있지 않음");
                    }
                }
                ui.horizontal(|ui| {
                    if e.can_download() {
                        let busy = self.task.is_some();
                        let label = if e.locate().is_some() { "다시 받기" } else { "내려받아 설치" };
                        if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                            let prog = Arc::new(engine::DlProgress::default());
                            let (id, p2) = (e.id, prog.clone());
                            self.spawn(&ctx, &format!("{} 설치", e.name), Some(prog), move || Ok(engine::install(id, p2)?.display().to_string()));
                        }
                    } else if e.members.is_empty() {
                        ui.weak("OS에 설치하면 자동으로 찾습니다(아래 안내 참고)");
                    } else {
                        ui.weak(format!("수동 설치: {} 를 {} 에 넣으세요", e.file, e.install_dir().display()));
                    }
                    if e.install_dir().join(e.file).exists() && ui.button("제거").clicked() {
                        let msg = engine::remove(e.id).map(|_| "제거했습니다".into()).unwrap_or_else(|er| format!("{er:#}"));
                        self.toast.show(&ctx, msg);
                    }
                    if ui.button("폴더 열기").clicked() {
                        let d = e.install_dir();
                        let _ = std::fs::create_dir_all(&d);
                        suite_ui::reveal(&d);
                    }
                });
            });
            ui.add_space(6.0);
        }
        for e in engines::ENGINES {
            ui.weak(format!("{}: {}", e.name, e.credit));
        }
    }

    fn basket_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.heading(format!("작업 바구니 ({}개)", self.basket.items.len()));
        ui.label("어느 모듈에서든 '바구니에 담기'로 모은 파일을 다른 모듈로 한꺼번에 넘깁니다.");
        ui.horizontal(|ui| {
            if ui.button("➕ 파일 담기").clicked() {
                let files = dialog::pick_files(&[]);
                let _ = Basket::add(&files, "hub");
                self.basket = Basket::load();
            }
            if ui.button("없는 파일 정리").clicked() {
                let n = Basket::prune_missing().unwrap_or(0);
                self.basket = Basket::load();
                self.toast.show(&ctx, format!("{n}개 정리"));
            }
            if ui.button("비우기").clicked() {
                let _ = Basket::clear();
                self.basket = Basket::load();
            }
            let paths = self.basket.paths();
            ui.menu_button("📤 전체 보내기", |ui| {
                if let Some(msg) = suite_ui::send_to_menu(ui, "hub", &paths, &[]) {
                    self.toast.show(&ctx, msg);
                }
            });
        });
        ui.separator();
        let mut remove = None;
        egui::Grid::new("basket").striped(true).num_columns(4).show(ui, |ui| {
            for (i, it) in self.basket.items.iter().enumerate() {
                if ui.small_button("✖").clicked() {
                    remove = Some(it.path.clone());
                }
                let exists = it.path.exists();
                let name = it.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                if exists { ui.label(name) } else { ui.colored_label(egui::Color32::LIGHT_RED, format!("{name} (없음)")) }
                    .on_hover_text(it.path.display().to_string());
                ui.weak(format!("{} · {}", it.source, it.added_at.get(..16).unwrap_or(&it.added_at).replace('T', " ")));
                ui.weak(if exists { std::fs::metadata(&it.path).map(|m| fsutil::human_size(m.len())).unwrap_or_default() } else { String::new() });
                ui.end_row();
                let _ = i;
            }
        });
        if let Some(p) = remove {
            let _ = Basket::remove(&[p]);
            self.basket = Basket::load();
        }
        if self.basket.items.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| ui.weak("파일을 이 창에 끌어다 놓아도 담깁니다"));
        }
    }

    fn sync_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.heading("비동기 동기화");
        ui.label("상주 프로그램 없이, 앱을 열고 닫을 때와 여기서 [지금 동기화]를 누를 때만 돕니다.");
        ui.weak("원격 폴더는 OneDrive·구글 드라이브·Dropbox·NAS·USB 등 아무 폴더나 됩니다. 실제 업로드는 그 클라우드 프로그램이 맡습니다.");
        ui.separator();
        let s = &mut self.sync_settings;
        let mut changed = false;
        egui::Grid::new("sync").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("원격 폴더");
            ui.horizontal(|ui| {
                let label = s.remote_root.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(설정 안 됨)".into());
                ui.monospace(label);
                if ui.button("선택…").clicked() {
                    if let Some(d) = dialog::pick_folder() {
                        s.remote_root = Some(d);
                        changed = true;
                    }
                }
                if s.remote_root.is_some() && ui.small_button("해제").clicked() {
                    s.remote_root = None;
                    changed = true;
                }
            });
            ui.end_row();
            ui.label("이 기기 이름");
            changed |= ui.text_edit_singleline(&mut s.device_name).on_hover_text("충돌 사본 이름에 붙습니다").changed();
            ui.end_row();
            ui.label("동기화 범위");
            ui.vertical(|ui| {
                for (id, label) in sync::SCOPES {
                    let mut on = s.scopes.iter().any(|x| x == id);
                    if ui.checkbox(&mut on, *label).changed() {
                        s.scopes.retain(|x| x != id);
                        if on {
                            s.scopes.push(id.to_string());
                        }
                        changed = true;
                    }
                }
            });
            ui.end_row();
            ui.label("최대 파일 크기");
            changed |= ui.add(egui::DragValue::new(&mut s.max_file_mb).range(1..=2048).suffix(" MB")).changed();
            ui.end_row();
            ui.label("제외 확장자");
            if ui.text_edit_singleline(&mut self.exclude_text).changed() {
                s.exclude_exts = self.exclude_text.split([',', ' ']).map(|e| e.trim().trim_start_matches('.').to_lowercase()).filter(|e| !e.is_empty()).collect();
                changed = true;
            }
            ui.end_row();
            ui.label("워크스페이스");
            ui.horizontal(|ui| {
                ui.monospace(SuitePaths::get().workspace_dir().display().to_string());
                if ui.small_button("변경…").clicked() {
                    if let Some(d) = dialog::pick_folder() {
                        let _ = SuitePaths::get().set_workspace_dir(&d);
                    }
                }
            });
            ui.end_row();
        });
        if changed {
            let _ = s.save();
        }
        ui.separator();
        let ready = self.sync_settings.is_configured();
        if ui.add_enabled(ready && self.task.is_none(), egui::Button::new("⟳ 지금 동기화")).clicked() {
            self.spawn(&ctx, "동기화", None, || {
                let reps = sync::run(None)?;
                Ok(reps.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n"))
            });
        }
        if !ready {
            ui.weak("원격 폴더를 먼저 선택하세요.");
        }
        ui.add_space(8.0);
        for l in self.log.iter().take(8) {
            ui.add(egui::Label::new(egui::RichText::new(l).small().monospace()).wrap());
        }
    }

    fn about(&mut self, ui: &mut egui::Ui) {
        let p = SuitePaths::get();
        ui.heading("정보");
        egui::Grid::new("about").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("버전");
            ui.label(suite_core::SUITE_VERSION);
            ui.end_row();
            ui.label("데이터 폴더");
            ui.horizontal(|ui| {
                ui.monospace(p.root.display().to_string());
                if ui.small_button("열기").clicked() {
                    suite_ui::reveal(&p.root);
                }
            });
            ui.end_row();
            ui.label("모드");
            ui.label(if p.portable { "포터블 (실행 폴더/data)" } else { "설치형" });
            ui.end_row();
            ui.label("실행 폴더");
            ui.monospace(p.exe_dir.display().to_string());
            ui.end_row();
        });
        ui.separator();
        ui.label("폴더 구성");
        ui.monospace("config/  presets/  workspace/   ← 동기화\nlocal/  engines/  modules/  trash/  basket.json   ← 이 기기 전용");
        let _: Option<PathBuf> = None;
    }
}
