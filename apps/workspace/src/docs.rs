//! 문서: 워크스페이스 폴더의 `.md`/`.txt` — 폴더 트리, 편집·미리보기, `[[위키 링크]]`, 되짚는 링크,
//! 할 일 모아보기. 메모장과 같은 파일을 쓰므로 바깥 변경을 2초마다 확인한다.

use crate::store;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use suite_core::textdoc::Doc;
use suite_ui::egui::{self, RichText};

#[derive(Default)]
struct Dir {
    dirs: BTreeMap<String, Dir>,
    files: Vec<PathBuf>,
}

fn is_text(p: &Path) -> bool {
    matches!(suite_core::fsutil::ext_lower(p).as_str(), "md" | "txt")
}

#[derive(Clone)]
struct Todo {
    title: String,
    path: PathBuf,
    line_no: usize,
    raw: String,
}

#[derive(PartialEq, Clone, Copy)]
enum Pane { Edit, Split, Preview }

pub struct DocsView {
    root: PathBuf,
    tree: Dir,
    all: Vec<PathBuf>,
    doc: Option<Doc>,
    last_edit: Option<Instant>,
    last_check: Instant,
    external_change: bool,
    pane: Pane,
    filter: String,
    rename: Option<String>,
    new_folder: Option<String>,
    show_todos: bool,
    todos: Vec<Todo>,
    backlinks: Vec<PathBuf>,
    msg: Option<String>,
    focus: bool,
}

impl DocsView {
    pub fn new(root: &Path) -> DocsView {
        let mut v = DocsView {
            root: root.to_path_buf(),
            tree: Dir::default(),
            all: vec![],
            doc: None,
            last_edit: None,
            last_check: Instant::now(),
            external_change: false,
            pane: Pane::Split,
            filter: String::new(),
            rename: None,
            new_folder: None,
            show_todos: false,
            todos: vec![],
            backlinks: vec![],
            msg: None,
            focus: false,
        };
        v.refresh();
        v
    }

    pub fn set_root(&mut self, root: &Path) {
        self.flush();
        *self = DocsView::new(root);
    }

    pub fn current(&self) -> Option<&Path> {
        self.doc.as_ref().map(|d| d.path.as_path())
    }

    pub fn refresh(&mut self) {
        let mut all: Vec<PathBuf> = walkdir::WalkDir::new(&self.root)
            .max_depth(8)
            .into_iter()
            .filter_entry(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file() && is_text(e.path()))
            .map(|e| e.into_path())
            .collect();
        all.sort_by(|a, b| suite_core::fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        let mut tree = Dir::default();
        // 빈 폴더도 보이게
        for e in walkdir::WalkDir::new(&self.root).max_depth(8).into_iter().filter_entry(|e| !e.file_name().to_string_lossy().starts_with('.')).filter_map(|e| e.ok()) {
            if e.file_type().is_dir() && e.path() != self.root {
                let rel = e.path().strip_prefix(&self.root).unwrap_or(e.path());
                let mut d = &mut tree;
                for c in rel.components() {
                    d = d.dirs.entry(c.as_os_str().to_string_lossy().into_owned()).or_default();
                }
            }
        }
        for p in &all {
            let rel = p.strip_prefix(&self.root).unwrap_or(p);
            let mut d = &mut tree;
            if let Some(parent) = rel.parent() {
                for c in parent.components() {
                    d = d.dirs.entry(c.as_os_str().to_string_lossy().into_owned()).or_default();
                }
            }
            d.files.push(p.clone());
        }
        self.tree = tree;
        self.all = all;
        if self.show_todos {
            self.scan_todos();
        }
    }

    fn scan_todos(&mut self) {
        let mut v = vec![];
        for p in &self.all {
            if std::fs::metadata(p).map(|m| m.len() > 1 << 20).unwrap_or(true) {
                continue;
            }
            let Ok(text) = store::read_text(p) else { continue };
            for (i, line) in text.lines().enumerate() {
                let t = line.trim_start();
                if let Some(rest) = t.strip_prefix("- [ ] ").or_else(|| t.strip_prefix("* [ ] ")) {
                    v.push(Todo { title: rest.trim().to_string(), path: p.clone(), line_no: i, raw: line.to_string() });
                }
            }
        }
        self.todos = v;
    }

    fn find_backlinks(&mut self) {
        self.backlinks.clear();
        let Some(doc) = &self.doc else { return };
        let name = doc.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let needle = format!("[[{name}]]");
        for p in &self.all {
            if *p == doc.path {
                continue;
            }
            if store::read_text(p).is_ok_and(|t| t.contains(&needle)) {
                self.backlinks.push(p.clone());
            }
        }
    }

    pub fn open(&mut self, p: &Path) {
        if self.doc.as_ref().is_some_and(|d| d.path == p) {
            return;
        }
        self.flush();
        match Doc::open(p) {
            Ok(d) => {
                self.doc = Some(d);
                self.external_change = false;
                self.focus = true;
                self.find_backlinks();
                if !self.all.iter().any(|x| x == p) {
                    self.refresh();
                }
            }
            Err(e) => self.msg = Some(format!("{e:#}")),
        }
    }

    /// 편집 중인 내용 저장(바깥에서 바뀌었으면 저장하지 않고 충돌 표시).
    pub fn flush(&mut self) {
        let Some(doc) = &mut self.doc else { return };
        if !doc.dirty() {
            return;
        }
        if doc.changed_on_disk() {
            self.external_change = true;
            return;
        }
        match doc.save() {
            Ok(()) => self.last_edit = None,
            Err(e) => self.msg = Some(format!("저장 실패: {e:#}")),
        }
    }

    pub fn poll_disk(&mut self, ctx: &egui::Context) {
        if let Some(t) = self.last_edit {
            if t.elapsed() > Duration::from_millis(800) {
                self.flush();
            } else {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
        if self.last_check.elapsed() > Duration::from_secs(2) {
            self.last_check = Instant::now();
            if let Some(doc) = &mut self.doc {
                if !doc.path.exists() {
                    self.doc = None;
                    self.refresh();
                } else if !self.external_change && doc.changed_on_disk() {
                    if doc.dirty() {
                        self.external_change = true;
                    } else {
                        let _ = doc.reload();
                    }
                }
            }
        }
    }

    fn new_doc(&mut self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        let p = suite_core::fsutil::unique_path(&dir.join("새 문서.md"));
        if store::write_text(&p, "").is_ok() {
            self.refresh();
            self.open(&p);
            self.rename = Some(String::new());
        }
    }

    /// `wiki:이름` 또는 상대 경로 링크 열기. 없으면 새 문서를 만든다.
    fn follow(&mut self, url: &str) {
        if let Some(name) = url.strip_prefix("wiki:") {
            let found = self.all.iter().find(|p| p.file_stem().is_some_and(|s| s.to_string_lossy() == name)).cloned();
            match found {
                Some(p) => self.open(&p),
                None => {
                    let dir = self.doc.as_ref().and_then(|d| d.path.parent().map(Path::to_path_buf)).unwrap_or(self.root.clone());
                    let p = dir.join(format!("{}.md", store::clean_name(name)));
                    if store::write_text(&p, &format!("# {name}\n\n")).is_ok() {
                        self.refresh();
                        self.open(&p);
                        self.msg = Some(format!("새 문서 '{name}'을(를) 만들었습니다"));
                    }
                }
            }
        } else {
            let base = self.doc.as_ref().and_then(|d| d.path.parent().map(Path::to_path_buf)).unwrap_or(self.root.clone());
            let p = base.join(url);
            if p.is_file() && is_text(&p) {
                self.open(&p);
            } else if p.exists() {
                suite_ui::reveal(&p);
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, font_size: f32) {
        self.sidebar(ui);
        if self.show_todos {
            self.todo_panel(ui);
        }
        let Some(_) = &self.doc else {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(60.0);
                    ui.weak("왼쪽에서 문서를 고르거나 새로 만드세요");
                    if ui.button("＋ 새 문서").clicked() {
                        let r = self.root.clone();
                        self.new_doc(&r);
                    }
                });
            });
            return;
        };
        self.title_bar(ui);
        if self.external_change {
            self.conflict_bar(ui);
        }
        ui.separator();
        self.editor(ui, font_size);
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("docs_tree").default_size(240.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("＋ 새 문서").clicked() {
                    let dir = self.doc.as_ref().and_then(|d| d.path.parent().map(Path::to_path_buf)).filter(|d| d.starts_with(&self.root)).unwrap_or(self.root.clone());
                    self.new_doc(&dir);
                }
                if ui.button("＋ 폴더").clicked() {
                    self.new_folder = Some(String::new());
                }
                if ui.toggle_value(&mut self.show_todos, "☐ 할 일").on_hover_text("모든 문서의 할 일 모아보기").changed() && self.show_todos {
                    self.scan_todos();
                }
            });
            if let Some(name) = &mut self.new_folder {
                let r = ui.add(egui::TextEdit::singleline(name).hint_text("새 폴더 이름 + Enter"));
                r.request_focus();
                if r.lost_focus() {
                    let n = store::clean_name(name);
                    if !n.is_empty() && n != "이름없음" && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let _ = std::fs::create_dir_all(self.root.join(n));
                        self.refresh();
                    }
                    self.new_folder = None;
                }
            }
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("🔍 제목·내용 검색"));
            ui.separator();
            let mut open = None;
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                if self.filter.trim().is_empty() {
                    let cur = self.current().map(Path::to_path_buf);
                    show_dir(ui, &self.tree, &self.root, cur.as_deref(), &mut open, 0);
                } else {
                    let q = self.filter.to_lowercase();
                    for p in &self.all {
                        let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                        let hit_name = name.to_lowercase().contains(&q);
                        let hit_body = !hit_name
                            && std::fs::metadata(p).map(|m| m.len() < 512 * 1024).unwrap_or(false)
                            && store::read_text(p).is_ok_and(|t| t.to_lowercase().contains(&q));
                        if hit_name || hit_body {
                            let rel = p.strip_prefix(&self.root).unwrap_or(p).parent().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
                            let cur = self.current() == Some(p.as_path());
                            let r = ui.selectable_label(cur, &name);
                            if !rel.is_empty() {
                                ui.weak(format!("   {rel}"));
                            }
                            if r.clicked() {
                                open = Some(p.clone());
                            }
                        }
                    }
                }
            });
            if let Some(p) = open {
                self.open(&p);
            }
        });
    }

    fn todo_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("docs_todos").default_size(280.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong(format!("할 일 {}개", self.todos.len()));
                if ui.small_button("⟳").clicked() {
                    self.scan_todos();
                }
            });
            ui.weak("문서 속 `- [ ]` 줄을 모았습니다");
            ui.separator();
            let mut toggle = None;
            let mut open = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut last: Option<&PathBuf> = None;
                for (i, t) in self.todos.iter().enumerate() {
                    if last != Some(&t.path) {
                        ui.add_space(4.0);
                        let name = t.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                        if ui.link(RichText::new(format!("📄 {name}")).small()).clicked() {
                            open = Some(t.path.clone());
                        }
                        last = Some(&t.path);
                    }
                    ui.horizontal(|ui| {
                        let mut done = false;
                        if ui.checkbox(&mut done, "").changed() {
                            toggle = Some(i);
                        }
                        ui.add(egui::Label::new(&t.title).wrap());
                    });
                }
            });
            if let Some(i) = toggle {
                self.flush();
                let t = self.todos[i].clone();
                match store::toggle_task_line(&t.path, t.line_no, &t.raw) {
                    Ok(()) => {
                        if let Some(d) = &mut self.doc {
                            if d.path == t.path && !d.dirty() {
                                let _ = d.reload();
                            }
                        }
                    }
                    Err(e) => self.msg = Some(format!("{e:#}")),
                }
                self.scan_todos();
            }
            if let Some(p) = open {
                self.open(&p);
            }
        });
    }

    fn title_bar(&mut self, ui: &mut egui::Ui) {
        let path = self.doc.as_ref().unwrap().path.clone();
        ui.horizontal(|ui| {
            match &mut self.rename {
                Some(name) => {
                    let r = ui.add(egui::TextEdit::singleline(name).hint_text("제목 입력 후 Enter").desired_width(300.0));
                    r.request_focus();
                    if r.lost_focus() {
                        let n = store::clean_name(name);
                        if !n.is_empty() && n != "이름없음" && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            self.flush();
                            let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "md".into());
                            let target = suite_core::fsutil::unique_path(&path.with_file_name(format!("{n}.{ext}")));
                            if std::fs::rename(&path, &target).is_ok() {
                                if let Some(d) = &mut self.doc {
                                    d.path = target;
                                }
                                self.refresh();
                            }
                        }
                        self.rename = None;
                        self.focus = true;
                    }
                }
                None => {
                    ui.heading(path.file_stem().unwrap_or_default().to_string_lossy());
                    if ui.small_button("✏").on_hover_text("이름 바꾸기").clicked() {
                        self.rename = Some(path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
                    }
                    let rel = path.strip_prefix(&self.root).ok().and_then(|r| r.parent()).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
                    if !rel.is_empty() {
                        ui.weak(format!("📁 {rel}"));
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("⋯", |ui| {
                    if ui.button("파일 위치 열기").clicked() {
                        suite_ui::reveal(&path);
                        ui.close();
                    }
                    if ui.button("메모장으로 열기").clicked() {
                        self.flush();
                        let _ = suite_core::handoff::send_files("memo", "workspace", std::slice::from_ref(&path));
                        ui.close();
                    }
                    ui.menu_button("다른 폴더로 옮기기", |ui| {
                        let mut dirs: Vec<PathBuf> = vec![self.root.clone()];
                        collect_dirs(&self.tree, &self.root, &mut dirs);
                        for d in dirs {
                            let label = d.strip_prefix(&self.root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
                            let label = if label.is_empty() { "(맨 위)".to_string() } else { label };
                            if ui.button(label).clicked() {
                                self.flush();
                                let target = suite_core::fsutil::unique_path(&d.join(path.file_name().unwrap_or_default()));
                                if std::fs::rename(&path, &target).is_ok() {
                                    if let Some(doc) = &mut self.doc {
                                        doc.path = target;
                                    }
                                    self.refresh();
                                }
                                ui.close();
                            }
                        }
                    });
                    if ui.button("🗑 보관함으로").clicked() {
                        self.flush();
                        match store::move_to_trash(&path) {
                            Ok(()) => {
                                self.doc = None;
                                self.refresh();
                            }
                            Err(e) => self.msg = Some(format!("{e:#}")),
                        }
                        ui.close();
                    }
                });
                ui.selectable_value(&mut self.pane, Pane::Preview, "보기");
                ui.selectable_value(&mut self.pane, Pane::Split, "나란히");
                ui.selectable_value(&mut self.pane, Pane::Edit, "편집");
                if store::is_conflict_copy(&path) && ui.button("원본에 합치기").on_hover_text("두 쪽 줄을 모두 남깁니다").clicked() {
                    self.flush();
                    match store::resolve_by_merge(&path) {
                        Ok(orig) => {
                            self.doc = None;
                            self.refresh();
                            self.open(&orig);
                        }
                        Err(e) => self.msg = Some(format!("{e:#}")),
                    }
                }
                if let Some(m) = &self.msg {
                    ui.weak(m);
                }
            });
        });
    }

    fn conflict_bar(&mut self, ui: &mut egui::Ui) {
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(egui::Color32::from_rgb(240, 190, 80), "⚠ 이 문서가 다른 곳(메모장·동기화)에서 바뀌었습니다.");
            let Some(doc) = &mut self.doc else { return };
            if ui.button("바뀐 내용 불러오기").clicked() {
                let _ = doc.reload();
                self.external_change = false;
            }
            if ui.button("내 편집을 사본으로").clicked() {
                if let Ok(p) = doc.save_copy_and_reload() {
                    self.msg = Some(format!("사본: {}", p.file_stem().unwrap_or_default().to_string_lossy()));
                }
                self.external_change = false;
                self.last_check = Instant::now() - Duration::from_secs(60);
                refresh = true;
            }
            if ui.button("내 편집으로 덮어쓰기").clicked() {
                let _ = doc.save();
                self.external_change = false;
            }
        });
        if refresh {
            self.refresh();
        }
    }

    fn editor(&mut self, ui: &mut egui::Ui, font_size: f32) {
        let pane = self.pane;
        let mut changed = false;
        let mut follow = None;
        let focus = std::mem::take(&mut self.focus);
        let backlinks = self.backlinks.clone();
        let root = self.root.clone();
        let doc = self.doc.as_mut().unwrap();
        let mut edit = |ui: &mut egui::Ui, doc: &mut Doc| {
            egui::ScrollArea::vertical().id_salt("ws_edit").auto_shrink(false).show(ui, |ui| {
                let r = ui.add(
                    egui::TextEdit::multiline(&mut doc.text)
                        .font(egui::FontId::monospace(font_size))
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .desired_rows(30)
                        .lock_focus(true),
                );
                if focus && pane != Pane::Preview {
                    r.request_focus();
                }
                if r.changed() {
                    changed = true;
                }
            });
        };
        let mut preview = |ui: &mut egui::Ui, doc: &Doc| {
            egui::ScrollArea::vertical().id_salt("ws_preview").auto_shrink(false).show(ui, |ui| {
                if let Some(u) = suite_ui::markdown::show_links(ui, &doc.text, font_size) {
                    follow = Some(u);
                }
                if !backlinks.is_empty() {
                    ui.add_space(16.0);
                    ui.separator();
                    ui.weak("이 문서를 가리키는 문서");
                    for b in &backlinks {
                        let name = b.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                        let rel = b.strip_prefix(&root).map(|r| r.to_string_lossy().into_owned()).unwrap_or(name.clone());
                        if ui.link(format!("← {name}")).on_hover_text(rel).clicked() {
                            follow = Some(format!("wiki:{name}"));
                        }
                    }
                }
            });
        };
        match pane {
            Pane::Edit => edit(ui, doc),
            Pane::Preview => preview(ui, doc),
            Pane::Split => {
                let w = ui.available_width() / 2.0;
                let h = ui.available_height();
                ui.horizontal_top(|ui| {
                    let down = egui::Layout::top_down(egui::Align::Min);
                    ui.allocate_ui_with_layout(egui::vec2(w - 6.0, h), down, |ui| edit(ui, doc));
                    ui.separator();
                    ui.allocate_ui_with_layout(egui::vec2(w - 6.0, h), down, |ui| preview(ui, doc));
                });
            }
        }
        if changed {
            self.last_edit = Some(Instant::now());
        }
        if let Some(u) = follow {
            self.follow(&u);
        }
    }
}

fn collect_dirs(d: &Dir, base: &Path, out: &mut Vec<PathBuf>) {
    for (name, sub) in &d.dirs {
        let p = base.join(name);
        out.push(p.clone());
        collect_dirs(sub, &p, out);
    }
}

fn show_dir(ui: &mut egui::Ui, d: &Dir, base: &Path, cur: Option<&Path>, open: &mut Option<PathBuf>, depth: usize) {
    for (name, sub) in &d.dirs {
        let p = base.join(name);
        let special = depth == 0 && store::SPECIAL.contains(&name.as_str());
        let icon = if special { "📌" } else { "📁" };
        let id = ui.make_persistent_id(("dir", p.to_string_lossy().into_owned()));
        let default_open = cur.is_some_and(|c| c.starts_with(&p));
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, default_open)
            .show_header(ui, |ui| {
                ui.label(format!("{icon} {name}"));
            })
            .body(|ui| show_dir(ui, sub, &p, cur, open, depth + 1));
    }
    let mut files = d.files.clone();
    files.sort_by(|a, b| suite_core::fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    // 일기는 최신이 위로
    if base.file_name().is_some_and(|n| n.to_string_lossy().chars().all(|c| c.is_ascii_digit())) {
        files.reverse();
    }
    for p in files {
        let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let label = if store::is_conflict_copy(&p) { format!("⚠ {name}") } else { name };
        let selected = cur == Some(p.as_path());
        if ui.selectable_label(selected, label).clicked() && !selected {
            *open = Some(p.clone());
        }
    }
}
