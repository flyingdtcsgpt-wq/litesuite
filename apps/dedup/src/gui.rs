//! 중복·이름 정리 창: [중복 파일] [비슷한 이미지] [이름 바꾸기] 세 탭.
//! 지우기는 OS 휴지통으로만 보낸다. 묶음마다 적어도 하나는 남도록 선택을 막는다.

use crate::rename::{self, Case, Meta, Planned, Rules};
use crate::scan::{self, Group, Keep, Progress, ScanOpts};
use crate::similar::{self, ImgInfo};
use egui::{vec2, Color32, RichText};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use suite_core::catalog::{IMAGE_EXTS, MEDIA_EXTS};
use suite_core::fsutil::{self, human_size};
use suite_core::settings;
use suite_ui::{dialog, egui, Toast};

const ID: &str = "dedup";
const DOC_EXTS: &[&str] = &["pdf", "hwp", "hwpx", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "csv", "rtf", "odt"];
const MIN_SIZES: [(&str, u64); 5] = [("모든 크기", 1), ("1KB 이상", 1 << 10), ("100KB 이상", 100 << 10), ("1MB 이상", 1 << 20), ("10MB 이상", 10 << 20)];
const THUMB: f32 = 150.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tab {
    Dups,
    Similar,
    Rename,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Kind {
    All,
    Images,
    Media,
    Docs,
    Custom,
}

impl Kind {
    const ALL: [Kind; 5] = [Kind::All, Kind::Images, Kind::Media, Kind::Docs, Kind::Custom];
    fn label(self) -> &'static str {
        match self {
            Kind::All => "모든 파일",
            Kind::Images => "이미지",
            Kind::Media => "영상·음악",
            Kind::Docs => "문서",
            Kind::Custom => "직접 지정",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum SortBy {
    Name,
    Modified,
    Taken,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct DedupSettings {
    tab: Tab,
    roots: Vec<PathBuf>,
    min_size: usize,
    kind: Kind,
    custom_exts: String,
    include_hidden: bool,
    keep: Keep,
    prefer: Option<PathBuf>,
    threshold: u32,
    rules: Rules,
}

impl Default for DedupSettings {
    fn default() -> Self {
        DedupSettings {
            tab: Tab::Dups,
            roots: vec![],
            min_size: 1,
            kind: Kind::All,
            custom_exts: String::new(),
            include_hidden: false,
            keep: Keep::Oldest,
            prefer: None,
            threshold: 10,
            rules: Rules::default(),
        }
    }
}

impl DedupSettings {
    fn scan_opts(&self) -> ScanOpts {
        let exts: Vec<String> = match self.kind {
            Kind::All => vec![],
            Kind::Images => IMAGE_EXTS.iter().map(|s| s.to_string()).collect(),
            Kind::Media => MEDIA_EXTS.iter().map(|s| s.to_string()).collect(),
            Kind::Docs => DOC_EXTS.iter().map(|s| s.to_string()).collect(),
            Kind::Custom => self.custom_exts.split([',', ' ', ';']).map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_lowercase()).filter(|e| !e.is_empty()).collect(),
        };
        ScanOpts { min_size: MIN_SIZES.get(self.min_size).map(|m| m.1).unwrap_or(1), exts, include_hidden: self.include_hidden }
    }
}

enum Msg {
    Dups(Result<(Vec<Group>, usize), String>),
    Similar(Result<(Vec<Vec<ImgInfo>>, usize, usize), String>),
    /// 처리된 파일, 오류
    Removed(Vec<PathBuf>, Vec<String>),
    Thumb(PathBuf, Option<egui::ColorImage>),
}

#[derive(PartialEq)]
enum JobKind {
    Dups,
    Similar,
    Remove,
}

struct Job {
    kind: JobKind,
    progress: Arc<Progress>,
}

/// 묶음 + 파일마다 고름 여부
struct Picked<T> {
    groups: Vec<Vec<T>>,
    checked: Vec<Vec<bool>>,
    scanned: usize,
    failed: usize,
}

impl<T> Picked<T> {
    fn new(groups: Vec<Vec<T>>, scanned: usize, failed: usize) -> Self {
        let checked = groups.iter().map(|g| vec![false; g.len()]).collect();
        Picked { groups, checked, scanned, failed }
    }
    fn count(&self) -> usize {
        self.checked.iter().flatten().filter(|c| **c).count()
    }
    /// 고른 파일을 목록에서 빼고, 남은 게 하나뿐인 묶음은 없앤다.
    fn remove_paths(&mut self, done: &HashSet<PathBuf>, path: impl Fn(&T) -> &Path) {
        let groups = std::mem::take(&mut self.groups);
        let checked = std::mem::take(&mut self.checked);
        for (g, c) in groups.into_iter().zip(checked) {
            let (g, c): (Vec<T>, Vec<bool>) = g.into_iter().zip(c).filter(|(x, _)| !done.contains(path(x))).unzip();
            if g.len() > 1 {
                self.groups.push(g);
                self.checked.push(c);
            }
        }
    }
}

enum Pending {
    Trash(Vec<PathBuf>),
    Move(Vec<PathBuf>, PathBuf),
}

pub struct App {
    settings: DedupSettings,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    job: Option<Job>,
    dups: Option<Picked<scan::FileInfo>>,
    sim: Option<Picked<ImgInfo>>,
    confirm: Option<Pending>,
    thumbs: HashMap<PathBuf, Option<egui::TextureHandle>>,
    // 이름 바꾸기
    files: Vec<Meta>,
    plan: Result<Vec<Planned>, String>,
    planned_for: Option<(Rules, usize)>,
    preset_name: String,
    auto_scan: bool,
    last_history: Option<rename::HistoryEntry>,
    toast: Toast,
}

impl App {
    pub fn new(_ctx: &egui::Context, paths: Vec<PathBuf>, tab: Tab) -> App {
        let (tx, rx) = channel();
        let mut settings: DedupSettings = settings::load(ID);
        settings.tab = tab;
        let mut app = App {
            settings,
            tx,
            rx,
            job: None,
            dups: None,
            sim: None,
            confirm: None,
            thumbs: HashMap::new(),
            files: vec![],
            plan: Ok(vec![]),
            planned_for: None,
            preset_name: String::new(),
            auto_scan: false,
            last_history: rename::history().pop(),
            toast: Toast::default(),
        };
        if !paths.is_empty() {
            app.take_paths(paths);
            app.auto_scan = app.settings.tab != Tab::Rename;
        }
        app
    }

    /// 넘겨받거나 끌어 놓은 경로: 이름 바꾸기 탭이면 파일 목록에, 아니면 찾을 곳에.
    fn take_paths(&mut self, paths: Vec<PathBuf>) {
        let paths: Vec<PathBuf> = paths.into_iter().map(|p| std::path::absolute(&p).unwrap_or(p)).collect();
        if self.settings.tab == Tab::Rename {
            self.add_rename_files(paths);
        } else {
            self.settings.roots = paths;
            self.dups = None;
            self.sim = None;
        }
    }

    /// 첫 화면에서 넘겨받은 폴더가 있으면 바로 찾는다
    fn autostart(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.auto_scan) && !self.settings.roots.is_empty() {
            let kind = if self.settings.tab == Tab::Similar { JobKind::Similar } else { JobKind::Dups };
            self.start_scan(ctx, kind);
        }
    }

    fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn start_scan(&mut self, ctx: &egui::Context, kind: JobKind) {
        if self.busy() || self.settings.roots.is_empty() {
            return;
        }
        let progress = Arc::new(Progress::default());
        let (p, tx, ctx2) = (progress.clone(), self.tx.clone(), ctx.clone());
        let roots = self.settings.roots.clone();
        let opts = self.settings.scan_opts();
        let threshold = self.settings.threshold;
        let similar = kind == JobKind::Similar;
        std::thread::spawn(move || {
            let msg = if similar {
                let files = scan::list_files(&roots, &opts, Some(IMAGE_EXTS), &p);
                p.stage.store(scan::STAGE_HEAD, Ordering::Relaxed);
                let (imgs, failed) = similar::hash_images(files, &p);
                let n = imgs.len();
                if p.cancelled() {
                    Msg::Similar(Err("취소했습니다".into()))
                } else {
                    Msg::Similar(Ok((similar::group(imgs, threshold), n, failed)))
                }
            } else {
                let files = scan::list_files(&roots, &opts, None, &p);
                let n = files.len();
                Msg::Dups(scan::find_duplicates(files, &p).map(|g| (g, n)).map_err(|e| format!("{e:#}")))
            };
            let _ = tx.send(msg);
            ctx2.request_repaint();
        });
        // 진행 표시가 움직이도록
        ctx.request_repaint();
        self.job = Some(Job { kind, progress });
    }

    fn start_remove(&mut self, ctx: &egui::Context, pending: Pending) {
        let progress = Arc::new(Progress::default());
        let (p, tx, ctx2) = (progress.clone(), self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let (files, dest) = match pending {
                Pending::Trash(f) => (f, None),
                Pending::Move(f, d) => (f, Some(d)),
            };
            p.bytes_total.store(files.len() as u64, Ordering::Relaxed);
            let (mut done, mut errors) = (vec![], vec![]);
            for f in files {
                if p.cancelled() {
                    break;
                }
                let r = match &dest {
                    None => trash::delete(&f).map_err(|e| e.to_string()),
                    Some(d) => move_file(&f, d),
                };
                match r {
                    Ok(()) => done.push(f),
                    Err(e) => errors.push(format!("{}: {e}", f.display())),
                }
                p.bytes_done.fetch_add(1, Ordering::Relaxed);
                ctx2.request_repaint();
            }
            let _ = tx.send(Msg::Removed(done, errors));
            ctx2.request_repaint();
        });
        self.job = Some(Job { kind: JobKind::Remove, progress });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Dups(r) => {
                    self.job = None;
                    match r {
                        Ok((groups, n)) => {
                            let gs: Vec<Vec<scan::FileInfo>> = groups.into_iter().map(|g| g.files).collect();
                            let wasted: u64 = gs.iter().map(|g| g[0].size * (g.len() as u64 - 1)).sum();
                            self.toast.show(ctx, if gs.is_empty() { format!("파일 {n}개 중 중복이 없습니다") } else { format!("중복 묶음 {}개 · {} 확보 가능", gs.len(), human_size(wasted)) });
                            self.dups = Some(Picked::new(gs, n, 0));
                        }
                        Err(e) => self.toast.show(ctx, e),
                    }
                }
                Msg::Similar(r) => {
                    self.job = None;
                    match r {
                        Ok((groups, n, failed)) => {
                            self.toast.show(ctx, if groups.is_empty() { format!("이미지 {n}개 중 비슷한 것이 없습니다") } else { format!("비슷한 묶음 {}개", groups.len()) });
                            self.sim = Some(Picked::new(groups, n, failed));
                        }
                        Err(e) => self.toast.show(ctx, e),
                    }
                }
                Msg::Removed(done, errors) => {
                    self.job = None;
                    let set: HashSet<PathBuf> = done.iter().cloned().collect();
                    if let Some(d) = &mut self.dups {
                        d.remove_paths(&set, |f| &f.path);
                    }
                    if let Some(s) = &mut self.sim {
                        s.remove_paths(&set, |i| &i.file.path);
                    }
                    let msg = match errors.first() {
                        None => format!("{}개를 정리했습니다", done.len()),
                        Some(e) => format!("{}개 처리, {}개 실패: {e}", done.len(), errors.len()),
                    };
                    self.toast.show(ctx, msg);
                }
                Msg::Thumb(p, img) => {
                    let tex = img.map(|i| ctx.load_texture(p.to_string_lossy(), i, egui::TextureOptions::LINEAR));
                    self.thumbs.insert(p, tex);
                }
            }
        }
        if self.job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    fn thumb(&mut self, ctx: &egui::Context, path: &Path) -> Option<egui::TextureHandle> {
        if let Some(t) = self.thumbs.get(path) {
            return t.clone();
        }
        self.thumbs.insert(path.to_path_buf(), None);
        let (tx, ctx, p) = (self.tx.clone(), ctx.clone(), path.to_path_buf());
        rayon::spawn(move || {
            let img = image::ImageReader::open(&p).ok().and_then(|r| r.with_guessed_format().ok()).and_then(|r| r.decode().ok()).map(|i| {
                let t = i.thumbnail(THUMB as u32 * 2, THUMB as u32 * 2).to_rgba8();
                egui::ColorImage::from_rgba_unmultiplied([t.width() as usize, t.height() as usize], t.as_raw())
            });
            let _ = tx.send(Msg::Thumb(p, img));
            ctx.request_repaint();
        });
        None
    }

    // ───────── 공통: 찾을 곳·조건 ─────────

    fn roots_ui(&mut self, ui: &mut egui::Ui, images_only: bool) {
        ui.horizontal(|ui| {
            ui.strong("찾을 곳");
            if ui.button("➕ 폴더").clicked() {
                if let Some(d) = dialog::pick_folder() {
                    if !self.settings.roots.contains(&d) {
                        self.settings.roots.push(d);
                    }
                }
            }
            if !self.settings.roots.is_empty() && ui.button("비우기").clicked() {
                self.settings.roots.clear();
            }
        });
        if self.settings.roots.is_empty() {
            ui.weak("폴더를 더하거나 창에 끌어다 놓으세요");
        }
        let mut remove = None;
        for (i, r) in self.settings.roots.iter().enumerate() {
            ui.horizontal(|ui| {
                if ui.small_button("✖").clicked() {
                    remove = Some(i);
                }
                let name = r.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| r.display().to_string());
                ui.strong(name);
                ui.add(egui::Label::new(RichText::new(r.parent().map(|p| p.display().to_string()).unwrap_or_default()).weak()).truncate()).on_hover_text(r.display().to_string());
            });
        }
        if let Some(i) = remove {
            self.settings.roots.remove(i);
        }
        ui.separator();
        egui::Grid::new("cond").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            if !images_only {
                ui.label("종류");
                egui::ComboBox::from_id_salt("kind").selected_text(self.settings.kind.label()).show_ui(ui, |ui| {
                    for k in Kind::ALL {
                        ui.selectable_value(&mut self.settings.kind, k, k.label());
                    }
                });
                ui.end_row();
                if self.settings.kind == Kind::Custom {
                    ui.label("확장자");
                    ui.add(egui::TextEdit::singleline(&mut self.settings.custom_exts).hint_text("예: jpg, mp4, zip").desired_width(180.0));
                    ui.end_row();
                }
            }
            ui.label("크기");
            egui::ComboBox::from_id_salt("min").selected_text(MIN_SIZES[self.settings.min_size.min(MIN_SIZES.len() - 1)].0).show_ui(ui, |ui| {
                for (i, (l, _)) in MIN_SIZES.iter().enumerate() {
                    ui.selectable_value(&mut self.settings.min_size, i, *l);
                }
            });
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut self.settings.include_hidden, "숨김 파일·폴더도");
            ui.end_row();
            if images_only {
                ui.label("비슷한 정도");
                ui.horizontal(|ui| {
                    ui.weak("엄격");
                    ui.add(egui::Slider::new(&mut self.settings.threshold, 2..=24).show_value(false));
                    ui.weak("느슨");
                });
                ui.end_row();
            }
        });
    }

    fn progress_ui(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.job else { return };
        let p = &job.progress;
        let (done, total) = (p.bytes_done.load(Ordering::Relaxed), p.bytes_total.load(Ordering::Relaxed));
        let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
        let text = match (&job.kind, p.stage.load(Ordering::Relaxed)) {
            (JobKind::Remove, _) => format!("처리 중 {done}/{total}"),
            (_, scan::STAGE_LIST) => format!("파일 목록 만드는 중… {}개", p.files_seen.load(Ordering::Relaxed)),
            (JobKind::Similar, _) => format!("이미지 살펴보는 중 {done}/{total}"),
            (_, scan::STAGE_HEAD) => format!("앞부분 비교 중 {} / {}", human_size(done), human_size(total)),
            _ => format!("내용 전체 비교 중 {} / {}", human_size(done), human_size(total)),
        };
        if suite_ui::progress_ui(ui, frac, &text) {
            p.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn keep_ui(&mut self, ui: &mut egui::Ui) {
        ui.strong("자동 고르기");
        ui.horizontal(|ui| {
            ui.label("남길 파일:");
            egui::ComboBox::from_id_salt("keep").selected_text(self.settings.keep.label()).show_ui(ui, |ui| {
                for k in Keep::ALL {
                    ui.selectable_value(&mut self.settings.keep, k, k.label());
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("우선 남길 폴더:");
            let label = self.settings.prefer.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "없음".into());
            if ui.button(label).on_hover_text("이 폴더 안의 파일을 먼저 남깁니다").clicked() {
                self.settings.prefer = dialog::pick_folder();
            }
            if self.settings.prefer.is_some() && ui.small_button("✖").clicked() {
                self.settings.prefer = None;
            }
        });
    }

    fn actions_ui(&mut self, ui: &mut egui::Ui, files: Vec<PathBuf>, bytes: u64) {
        ui.add_enabled_ui(!files.is_empty() && !self.busy(), |ui| {
            ui.horizontal(|ui| {
                if ui.button(format!("🗑 휴지통으로 ({}개 · {})", files.len(), human_size(bytes))).clicked() {
                    self.confirm = Some(Pending::Trash(files.clone()));
                }
                if ui.button("옮기기…").on_hover_text("고른 파일을 다른 폴더로 옮깁니다").clicked() {
                    if let Some(d) = dialog::pick_folder() {
                        self.confirm = Some(Pending::Move(files.clone(), d));
                    }
                }
            });
        });
    }

    fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.confirm else { return };
        let text = match p {
            Pending::Trash(f) => format!("고른 파일 {}개를 휴지통으로 보낼까요?\n휴지통에서 되살릴 수 있습니다.", f.len()),
            Pending::Move(f, d) => format!("고른 파일 {}개를 옮길까요?\n→ {}", f.len(), d.display()),
        };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.label(text);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("예").clicked() {
                    answer = Some(true);
                }
                if ui.button("아니요").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    answer = Some(false);
                }
            });
        });
        match answer {
            Some(true) => {
                if let Some(p) = self.confirm.take() {
                    self.start_remove(ctx, p);
                }
            }
            Some(false) => self.confirm = None,
            None => {}
        }
    }

    // ───────── 중복 파일 ─────────

    fn dups_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("dup_opts").resizable(true).default_size(320.0).min_size(260.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(6.0);
                self.roots_ui(ui, false);
                ui.add_space(6.0);
                let can = !self.busy() && !self.settings.roots.is_empty();
                if ui.add_enabled(can, egui::Button::new(RichText::new("🔍 중복 찾기").size(16.0))).clicked() {
                    self.start_scan(&ctx, JobKind::Dups);
                }
                ui.weak("크기가 같은 파일만 골라 내용을 비교합니다. 이름·날짜가 달라도 내용이 같으면 중복입니다.");
                if self.job.as_ref().is_some_and(|j| j.kind != JobKind::Similar) {
                    ui.separator();
                    self.progress_ui(ui);
                }
                if self.dups.is_some() {
                    ui.separator();
                    self.keep_ui(ui);
                    ui.horizontal(|ui| {
                        if ui.button("각 묶음에서 하나만 남기고 고르기").clicked() {
                            let (rule, prefer) = (self.settings.keep, self.settings.prefer.clone());
                            if let Some(d) = &mut self.dups {
                                for (g, c) in d.groups.iter().zip(d.checked.iter_mut()) {
                                    let k = scan::pick_keep(g, rule, prefer.as_deref());
                                    for (i, x) in c.iter_mut().enumerate() {
                                        *x = i != k;
                                    }
                                }
                            }
                        }
                    });
                    if ui.button("고른 것 모두 풀기").clicked() {
                        if let Some(d) = &mut self.dups {
                            d.checked.iter_mut().flatten().for_each(|c| *c = false);
                        }
                    }
                    ui.separator();
                    let (files, bytes) = self.dups.as_ref().map(|d| {
                        let mut v = vec![];
                        let mut b = 0;
                        for (g, c) in d.groups.iter().zip(&d.checked) {
                            for (f, on) in g.iter().zip(c) {
                                if *on {
                                    v.push(f.path.clone());
                                    b += f.size;
                                }
                            }
                        }
                        (v, b)
                    }).unwrap_or_default();
                    self.actions_ui(ui, files, bytes);
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| self.dup_list(ui));
    }

    fn dup_list(&mut self, ui: &mut egui::Ui) {
        let roots = self.settings.roots.clone();
        let Some(d) = &mut self.dups else {
            ui.centered_and_justified(|ui| ui.weak("왼쪽에서 폴더를 고르고 [중복 찾기]를 누르세요"));
            return;
        };
        let wasted: u64 = d.groups.iter().map(|g| g[0].size * (g.len() as u64 - 1)).sum();
        ui.horizontal(|ui| {
            ui.strong(format!("파일 {}개 검사 · 중복 묶음 {}개 · 정리하면 {} 확보", d.scanned, d.groups.len(), human_size(wasted)));
            ui.weak(format!("· 고름 {}개", d.count()));
        });
        ui.separator();
        if d.groups.is_empty() {
            ui.weak("중복 파일이 없습니다");
            return;
        }
        // 묶음 머리 + 파일 줄을 한 목록으로 펼쳐 보이는 줄만 그린다
        let rows: Vec<(usize, Option<usize>)> = d.groups.iter().enumerate().flat_map(|(g, files)| std::iter::once((g, None)).chain((0..files.len()).map(move |i| (g, Some(i))))).collect();
        let h = ui.spacing().interact_size.y + 4.0;
        let mut toast = None;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, h, rows.len(), |ui, range| {
            for &(g, i) in &rows[range] {
                let files = &d.groups[g];
                match i {
                    None => {
                        ui.horizontal(|ui| {
                            ui.set_height(h);
                            ui.label(RichText::new(format!("묶음 {} · {} × {}개", g + 1, human_size(files[0].size), files.len())).strong().color(Color32::from_rgb(120, 170, 230)));
                        });
                    }
                    Some(i) => {
                        let f = &files[i];
                        ui.horizontal(|ui| {
                            ui.set_height(h);
                            ui.add_space(12.0);
                            let mut on = d.checked[g][i];
                            if ui.checkbox(&mut on, "").changed() {
                                if on && d.checked[g].iter().enumerate().all(|(j, c)| j == i || *c) {
                                    toast = Some("묶음마다 하나는 남겨야 합니다");
                                } else {
                                    d.checked[g][i] = on;
                                }
                            }
                            if ui.small_button("위치").on_hover_text("폴더에서 보기").clicked() {
                                suite_ui::reveal(&f.path);
                            }
                            let date = f.modified.map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
                            ui.monospace(RichText::new(date).weak());
                            let name = f.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            let name_color = if d.checked[g][i] { Color32::from_rgb(230, 120, 110) } else { ui.visuals().text_color() };
                            let r = ui
                                .allocate_ui_with_layout(vec2(260.0, h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(name).color(name_color)).truncate().sense(egui::Sense::click()))
                                })
                                .inner;
                            if r.on_hover_text("두 번 누르면 엽니다").double_clicked() {
                                suite_ui::open_default(&f.path);
                            }
                            let dir = f.path.parent().map(|p| short_dir(p, &roots)).unwrap_or_default();
                            ui.add(egui::Label::new(RichText::new(dir).weak()).truncate()).on_hover_text(f.path.display().to_string());
                        });
                    }
                }
            }
        });
        if let Some(t) = toast {
            self.toast.show(ui.ctx(), t);
        }
    }

    // ───────── 비슷한 이미지 ─────────

    fn similar_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("sim_opts").resizable(true).default_size(320.0).min_size(260.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(6.0);
                self.roots_ui(ui, true);
                ui.add_space(6.0);
                let can = !self.busy() && !self.settings.roots.is_empty();
                if ui.add_enabled(can, egui::Button::new(RichText::new("🔍 비슷한 이미지 찾기").size(16.0))).clicked() {
                    self.start_scan(&ctx, JobKind::Similar);
                }
                ui.weak("크기를 줄이거나 다시 저장한 사진, 연속 촬영처럼 거의 같은 사진을 묶습니다. 한 번 본 이미지는 기억해 두어 다음에는 빠릅니다.");
                if self.job.as_ref().is_some_and(|j| j.kind != JobKind::Dups) {
                    ui.separator();
                    self.progress_ui(ui);
                }
                if self.sim.is_some() {
                    ui.separator();
                    ui.strong("자동 고르기");
                    if ui.button("가장 큰 사진만 남기고 고르기").on_hover_text("화소 수가 가장 많은(같으면 파일이 큰) 사진을 남깁니다").clicked() {
                        if let Some(s) = &mut self.sim {
                            for c in &mut s.checked {
                                for (i, x) in c.iter_mut().enumerate() {
                                    *x = i != 0;
                                }
                            }
                        }
                    }
                    if ui.button("고른 것 모두 풀기").clicked() {
                        if let Some(s) = &mut self.sim {
                            s.checked.iter_mut().flatten().for_each(|c| *c = false);
                        }
                    }
                    ui.separator();
                    let (files, bytes) = self.sim.as_ref().map(|s| {
                        let mut v = vec![];
                        let mut b = 0;
                        for (g, c) in s.groups.iter().zip(&s.checked) {
                            for (f, on) in g.iter().zip(c) {
                                if *on {
                                    v.push(f.file.path.clone());
                                    b += f.file.size;
                                }
                            }
                        }
                        (v, b)
                    }).unwrap_or_default();
                    self.actions_ui(ui, files, bytes);
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| self.sim_list(ui));
    }

    fn sim_list(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(s) = &self.sim else {
            ui.centered_and_justified(|ui| ui.weak("왼쪽에서 폴더를 고르고 [비슷한 이미지 찾기]를 누르세요"));
            return;
        };
        ui.horizontal(|ui| {
            ui.strong(format!("이미지 {}개 검사 · 비슷한 묶음 {}개", s.scanned, s.groups.len()));
            if s.failed > 0 {
                ui.weak(format!("· 읽지 못한 파일 {}개", s.failed));
            }
            ui.weak(format!("· 고름 {}개", s.count()));
        });
        ui.separator();
        if s.groups.is_empty() {
            ui.weak("비슷한 이미지가 없습니다");
            return;
        }
        let n = s.groups.len();
        let row_h = THUMB + 74.0;
        let mut toggles: Vec<(usize, usize, bool)> = vec![];
        let mut want: Vec<PathBuf> = vec![];
        let mut visible: Vec<usize> = vec![];
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, row_h, n, |ui, range| {
            for g in range {
                visible.push(g);
                for img in &self.sim.as_ref().unwrap().groups[g] {
                    want.push(img.file.path.clone());
                }
            }
            // 썸네일 확보(빌림 문제로 먼저 모은다)
            let texs: HashMap<PathBuf, Option<egui::TextureHandle>> = want.iter().map(|p| (p.clone(), self.thumb(&ctx, p))).collect();
            // 화면 밖으로 나간 썸네일은 내린다. 그대로 두면 수천 장을 훑는 동안 장당 0.36MB씩 계속 쌓인다.
            if self.thumbs.len() > want.len() + 300 {
                self.thumbs.retain(|p, _| texs.contains_key(p));
            }
            let s = self.sim.as_ref().unwrap();
            for &g in &visible {
                ui.allocate_ui(vec2(ui.available_width(), row_h), |ui| {
                    ui.label(RichText::new(format!("묶음 {} · {}장", g + 1, s.groups[g].len())).strong().color(Color32::from_rgb(120, 170, 230)));
                    egui::ScrollArea::horizontal().id_salt(("simrow", g)).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (i, img) in s.groups[g].iter().enumerate() {
                                let on = s.checked[g][i];
                                let frame = egui::Frame::group(ui.style()).stroke(egui::Stroke::new(if on { 2.0 } else { 1.0 }, if on { Color32::from_rgb(230, 120, 110) } else { ui.visuals().widgets.noninteractive.bg_stroke.color }));
                                frame.show(ui, |ui| {
                                    ui.set_width(THUMB);
                                    ui.vertical(|ui| {
                                        let (rect, resp) = ui.allocate_exact_size(vec2(THUMB, THUMB), egui::Sense::click());
                                        match texs.get(&img.file.path).cloned().flatten() {
                                            Some(t) => {
                                                let sz = t.resolution_vec2();
                                                let scale = (THUMB / sz.x).min(THUMB / sz.y);
                                                let r = egui::Rect::from_center_size(rect.center(), sz * scale);
                                                ui.painter().image(t.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                                            }
                                            None => {
                                                ui.painter().rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
                                            }
                                        }
                                        if resp.clicked() {
                                            toggles.push((g, i, !on));
                                        }
                                        if resp.double_clicked() {
                                            suite_ui::open_default(&img.file.path);
                                        }
                                        let mut c = on;
                                        let label = format!("{}×{} · {}", img.width, img.height, human_size(img.file.size));
                                        if ui.checkbox(&mut c, label).changed() {
                                            toggles.push((g, i, c));
                                        }
                                        let name = img.file.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                        ui.add(egui::Label::new(RichText::new(name).small()).truncate()).on_hover_text(img.file.path.display().to_string());
                                    });
                                });
                            }
                        });
                    });
                });
            }
        });
        let mut blocked = false;
        if let Some(s) = &mut self.sim {
            for (g, i, on) in toggles {
                if on && s.checked[g].iter().enumerate().all(|(j, c)| j == i || *c) {
                    blocked = true;
                } else {
                    s.checked[g][i] = on;
                }
            }
        }
        if blocked {
            self.toast.show(&ctx, "묶음마다 하나는 남겨야 합니다");
        }
    }

    // ───────── 이름 바꾸기 ─────────

    fn add_rename_files(&mut self, paths: Vec<PathBuf>) {
        let mut have: HashSet<PathBuf> = self.files.iter().map(|m| m.path.clone()).collect();
        for p in paths {
            let p = std::path::absolute(&p).unwrap_or(p);
            let list = if p.is_dir() {
                let mut v: Vec<PathBuf> = std::fs::read_dir(&p).map(|rd| rd.flatten().map(|e| e.path()).filter(|x| x.is_file() && !scan::is_hidden(x)).collect()).unwrap_or_default();
                v.sort_by(|a, b| fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
                v
            } else if p.is_file() {
                vec![p]
            } else {
                vec![]
            };
            for f in list {
                if have.insert(f.clone()) {
                    self.files.push(Meta::read(&f));
                }
            }
        }
        self.planned_for = None;
    }

    fn sort_files(&mut self, by: SortBy) {
        let name = |m: &Meta| m.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match by {
            SortBy::Name => self.files.sort_by(|a, b| fsutil::natural_cmp(&name(a), &name(b))),
            SortBy::Modified => self.files.sort_by_key(|m| m.modified),
            SortBy::Taken => self.files.sort_by_key(|m| m.taken.or(m.modified)),
        }
        self.planned_for = None;
    }

    fn replan(&mut self) {
        let key = (self.settings.rules.clone(), self.files.len());
        if self.planned_for.as_ref() == Some(&key) {
            return;
        }
        self.plan = rename::plan(&self.files, &self.settings.rules).map_err(|e| format!("{e:#}"));
        self.planned_for = Some(key);
    }

    fn rename_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("rules").resizable(true).default_size(340.0).min_size(290.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(6.0);
                self.rules_ui(ui);
            });
        });
        self.replan();
        egui::Panel::bottom("ren_actions").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let (ok, bad) = match &self.plan {
                    Ok(p) => (p.iter().filter(|x| x.ok()).count(), p.iter().filter(|x| x.problem.is_some()).count()),
                    Err(_) => (0, 0),
                };
                if ui.add_enabled(ok > 0, egui::Button::new(RichText::new(format!("✏ 이름 바꾸기 ({ok}개)")).size(15.0))).clicked() {
                    if let Ok(p) = &self.plan {
                        match rename::apply(p) {
                            Ok(n) => {
                                // 목록을 새 이름으로 갱신
                                let moved: HashMap<PathBuf, PathBuf> = p.iter().filter(|x| x.ok()).map(|x| (x.from.clone(), x.to.clone())).collect();
                                for m in &mut self.files {
                                    if let Some(to) = moved.get(&m.path) {
                                        m.path = to.clone();
                                    }
                                }
                                self.planned_for = None;
                                self.last_history = rename::history().pop();
                                self.toast.show(&ctx, format!("{n}개 이름을 바꿨습니다"));
                            }
                            Err(e) => self.toast.show(&ctx, format!("바꾸지 못했습니다(모두 원래대로): {e:#}")),
                        }
                    }
                }
                if bad > 0 {
                    ui.colored_label(Color32::from_rgb(230, 120, 110), format!("문제 {bad}개는 건너뜁니다"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let last = self.last_history.clone();
                    let label = match &last {
                        Some(h) => format!("↶ 되돌리기 ({} · {}개)", h.when, h.moves.len()),
                        None => "↶ 되돌리기".into(),
                    };
                    if ui.add_enabled(last.is_some(), egui::Button::new(label)).clicked() {
                        match rename::undo_last() {
                            Ok(n) => {
                                if let Some(h) = &last {
                                    let back: HashMap<PathBuf, PathBuf> = h.moves.iter().cloned().collect();
                                    for m in &mut self.files {
                                        if let Some(orig) = back.get(&m.path) {
                                            m.path = orig.clone();
                                        }
                                    }
                                }
                                self.planned_for = None;
                                self.last_history = rename::history().pop();
                                self.toast.show(&ctx, format!("{n}개를 원래 이름으로 되돌렸습니다"));
                            }
                            Err(e) => {
                                self.last_history = rename::history().pop();
                                self.toast.show(&ctx, format!("{e:#}"));
                            }
                        }
                    }
                });
            });
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ui, |ui| self.rename_list(ui));
    }

    fn rules_ui(&mut self, ui: &mut egui::Ui) {
        let r = &mut self.settings.rules;
        ui.strong("새 이름 틀");
        ui.add(egui::TextEdit::singleline(&mut r.template).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
        ui.horizontal_wrapped(|ui| {
            for (tok, tip) in [
                ("{name}", "원래 이름"),
                ("{n}", "번호"),
                ("{date}", "수정한 날"),
                ("{time}", "수정한 시각"),
                ("{taken}", "찍은 날(사진 EXIF)"),
                ("{parent}", "폴더 이름"),
            ] {
                if ui.small_button(tok).on_hover_text(tip).clicked() {
                    r.template.push_str(tok);
                }
            }
        });
        ui.weak("날짜 형식: {date:%Y%m%d}, 번호 자릿수: {n:3}");
        ui.add_space(6.0);
        egui::Grid::new("num").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label("번호 시작");
            ui.add(egui::DragValue::new(&mut r.start).range(-99999..=999999));
            ui.end_row();
            ui.label("간격");
            ui.add(egui::DragValue::new(&mut r.step).range(-1000..=1000));
            ui.end_row();
            ui.label("자릿수");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut r.pad).range(0..=10));
                ui.weak(if r.pad == 0 { "(자동)" } else { "" });
            });
            ui.end_row();
        });
        ui.separator();
        ui.strong("찾아 바꾸기");
        egui::Grid::new("fr").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label("찾을 말");
            ui.add(egui::TextEdit::singleline(&mut r.find).desired_width(200.0));
            ui.end_row();
            ui.label("바꿀 말");
            ui.add(egui::TextEdit::singleline(&mut r.replace).desired_width(200.0));
            ui.end_row();
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut r.regex, "정규식").on_hover_text("바꿀 말에서 $1, $2로 묶은 부분을 씁니다");
            ui.checkbox(&mut r.ignore_case, "대소문자 무시");
        });
        if let Err(e) = rename::compile(r) {
            ui.colored_label(Color32::from_rgb(230, 120, 110), format!("{e:#}"));
        }
        ui.separator();
        egui::Grid::new("case").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label("이름 대소문자");
            case_combo(ui, "case", &mut r.case);
            ui.end_row();
            ui.label("확장자");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut r.new_ext).hint_text("그대로").desired_width(70.0));
                case_combo(ui, "extcase", &mut r.ext_case);
            });
            ui.end_row();
        });
        ui.checkbox(&mut r.tidy_spaces, "겹친 공백 하나로, 앞뒤 공백 없애기");
        if ui.button("틀 처음으로").clicked() {
            *r = Rules::default();
        }
        ui.separator();
        ui.strong("프리셋");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.preset_name).hint_text("이름").desired_width(140.0));
            if ui.add_enabled(!self.preset_name.trim().is_empty(), egui::Button::new("저장")).clicked() {
                let msg = match settings::save_preset(ID, self.preset_name.trim(), &self.settings.rules) {
                    Ok(()) => format!("프리셋 '{}' 저장", self.preset_name.trim()),
                    Err(e) => format!("저장 실패: {e:#}"),
                };
                self.toast.show(ui.ctx(), msg);
            }
        });
        ui.horizontal_wrapped(|ui| {
            for name in settings::list_presets(ID) {
                let resp = ui.button(&name).on_hover_text("불러오기 (오른쪽 단추: 지우기)");
                if resp.clicked() {
                    if let Ok(r) = settings::load_preset::<Rules>(ID, &name) {
                        self.settings.rules = r;
                        self.preset_name = name.clone();
                    }
                }
                if resp.secondary_clicked() {
                    let _ = settings::delete_preset(ID, &name);
                }
            }
        });
    }

    fn rename_list(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("➕ 파일").clicked() {
                let f = dialog::pick_files(&[]);
                self.add_rename_files(f);
            }
            if ui.button("➕ 폴더 안 파일").clicked() {
                if let Some(d) = dialog::pick_folder() {
                    self.add_rename_files(vec![d]);
                }
            }
            ui.separator();
            ui.label("정렬:");
            if ui.button("이름").clicked() {
                self.sort_files(SortBy::Name);
            }
            if ui.button("수정한 날").clicked() {
                self.sort_files(SortBy::Modified);
            }
            if ui.button("찍은 날").clicked() {
                self.sort_files(SortBy::Taken);
            }
            ui.separator();
            if !self.files.is_empty() && ui.button("목록 비우기").clicked() {
                self.files.clear();
                self.planned_for = None;
            }
            ui.weak(format!("{}개", self.files.len()));
        });
        ui.separator();
        if self.files.is_empty() {
            ui.centered_and_justified(|ui| ui.weak("바꿀 파일이나 폴더를 끌어다 놓으세요"));
            return;
        }
        let plan = match &self.plan {
            Ok(p) => p.clone(),
            Err(e) => {
                ui.colored_label(Color32::from_rgb(230, 120, 110), e);
                return;
            }
        };
        let h = ui.spacing().interact_size.y + 2.0;
        let mut action: Option<(usize, i32)> = None; // (줄, -1 위로 / 1 아래로 / 0 빼기)
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, h, plan.len(), |ui, range| {
            for i in range {
                let p = &plan[i];
                ui.horizontal(|ui| {
                    ui.set_height(h);
                    if ui.small_button("✖").on_hover_text("목록에서 빼기").clicked() {
                        action = Some((i, 0));
                    }
                    if ui.small_button("⏶").clicked() {
                        action = Some((i, -1));
                    }
                    if ui.small_button("⏷").clicked() {
                        action = Some((i, 1));
                    }
                    let from = p.from.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let to = p.to.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let half = ((ui.available_width() - 40.0) / 2.0).max(120.0);
                    ui.allocate_ui_with_layout(vec2(half, h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_min_width(half);
                        ui.add(egui::Label::new(from).truncate()).on_hover_text(p.from.display().to_string());
                    });
                    ui.label("→");
                    let (color, tip) = match &p.problem {
                        Some(e) => (Color32::from_rgb(230, 120, 110), Some(e.clone())),
                        None if p.changed() => (Color32::from_rgb(120, 200, 140), None),
                        None => (ui.visuals().weak_text_color(), Some("바뀌지 않음".to_string())),
                    };
                    let r = ui.add(egui::Label::new(RichText::new(to).color(color)).truncate());
                    if let Some(t) = tip {
                        r.on_hover_text(t);
                    }
                });
            }
        });
        if let Some((i, dir)) = action {
            match dir {
                0 => {
                    self.files.remove(i);
                }
                -1 if i > 0 => self.files.swap(i, i - 1),
                1 if i + 1 < self.files.len() => self.files.swap(i, i + 1),
                _ => {}
            }
            self.planned_for = None;
        }
    }
}

/// 찾을 곳 기준으로 줄인 폴더 표시: "사진/2024"
fn short_dir(dir: &Path, roots: &[PathBuf]) -> String {
    for r in roots {
        if let Ok(rel) = dir.strip_prefix(r) {
            let base = r.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| r.display().to_string());
            return if rel.as_os_str().is_empty() { base } else { format!("{base}/{}", rel.to_string_lossy().replace('\\', "/")) };
        }
    }
    dir.display().to_string()
}

fn case_combo(ui: &mut egui::Ui, id: &str, c: &mut Case) {
    egui::ComboBox::from_id_salt(id).selected_text(c.label()).show_ui(ui, |ui| {
        for k in Case::ALL {
            ui.selectable_value(c, k, k.label());
        }
    });
}

fn move_file(f: &Path, dir: &Path) -> Result<(), String> {
    let target = fsutil::unique_path(&dir.join(f.file_name().unwrap_or_default()));
    if std::fs::rename(f, &target).is_ok() {
        return Ok(());
    }
    // 다른 드라이브면 복사 후 지우기
    std::fs::copy(f, &target).map_err(|e| e.to_string())?;
    std::fs::remove_file(f).map_err(|e| e.to_string())
}

impl suite_ui::eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dropped = suite_ui::dropped_files(&ctx);
        if !dropped.is_empty() && !self.busy() {
            self.take_paths(dropped);
        }
        self.poll(&ctx);
        self.autostart(&ctx);
        egui::Panel::top("tabs").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                for (t, label) in [(Tab::Dups, "중복 파일"), (Tab::Similar, "비슷한 이미지"), (Tab::Rename, "이름 바꾸기")] {
                    ui.selectable_value(&mut self.settings.tab, t, RichText::new(label).size(15.0));
                }
            });
            ui.add_space(2.0);
        });
        match self.settings.tab {
            Tab::Dups => self.dups_tab(ui),
            Tab::Similar => self.similar_tab(ui),
            Tab::Rename => self.rename_tab(ui),
        }
        self.confirm_ui(&ctx);
        let hint = match self.settings.tab {
            Tab::Rename => "놓으면 이름 바꿀 목록에 추가",
            _ => "놓으면 찾을 곳으로",
        };
        suite_ui::drop_overlay(&ctx, hint);
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        if let Some(j) = &self.job {
            j.progress.cancel.store(true, Ordering::Relaxed);
        }
        let _ = settings::save(ID, &self.settings);
    }
}
