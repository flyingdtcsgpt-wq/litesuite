//! 마인드맵: `마인드맵/*.md` — `# 중심 주제` + 들여쓴 목록. 다른 편집기에서도 그대로 읽힌다.
//!
//! 단축키: Tab 하위 추가, Enter 형제 추가, F2·더블클릭 고치기, Delete 지우기, 방향키 이동,
//! Ctrl+↑↓ 순서 바꾸기, Ctrl+←→ 수준 올리기/내리기, Space 접기/펴기, Ctrl+Z 되돌리기,
//! 마우스 끌기 화면 이동, Ctrl+휠 확대.

use crate::store;
use std::path::{Path, PathBuf};
use std::time::Instant;
use suite_ui::egui::{self, Color32, Pos2, Rect, Vec2};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Node {
    pub text: String,
    pub note: Vec<String>,
    pub children: Vec<Node>,
    pub collapsed: bool,
}

impl Node {
    pub fn new(text: &str) -> Node {
        Node { text: text.to_string(), ..Default::default() }
    }
    pub fn get(&self, path: &[usize]) -> Option<&Node> {
        match path.split_first() {
            None => Some(self),
            Some((i, rest)) => self.children.get(*i)?.get(rest),
        }
    }
    pub fn get_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        match path.split_first() {
            None => Some(self),
            Some((i, rest)) => self.children.get_mut(*i)?.get_mut(rest),
        }
    }
    pub fn count(&self) -> usize {
        1 + self.children.iter().map(|c| c.count()).sum::<usize>()
    }
}

fn list_item(line: &str) -> Option<(usize, &str)> {
    let indent: usize = line.chars().take_while(|c| *c == ' ' || *c == '\t').map(|c| if c == '\t' { 4 } else { 1 }).sum();
    let t = line.trim_start();
    for b in ["- ", "* ", "+ "] {
        if let Some(r) = t.strip_prefix(b) {
            return Some((indent, r));
        }
    }
    // 1. 번호 목록
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        if let Some(r) = t[digits..].strip_prefix(". ") {
            return Some((indent, r));
        }
    }
    None
}

/// 마크다운 → 트리.
pub fn parse(text: &str, fallback_title: &str) -> Node {
    // (깊이, 글, 메모) 평면 목록을 먼저 만든다
    let mut flat: Vec<(usize, String, Vec<String>)> = vec![];
    let mut root = Node::new(fallback_title);
    let mut have_root = false;
    let mut heading_depth = 0usize;
    let mut levels: Vec<usize> = vec![];
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(h) = t.strip_prefix('#') {
            let n = 1 + h.chars().take_while(|c| *c == '#').count();
            let title = t[n..].trim();
            if n == 1 && !have_root && flat.is_empty() {
                root.text = title.to_string();
                have_root = true;
                heading_depth = 0;
            } else {
                heading_depth = n.saturating_sub(1).max(1);
                flat.push((heading_depth, title.to_string(), vec![]));
            }
            levels.clear();
            continue;
        }
        if let Some((indent, item)) = list_item(line) {
            while levels.last().is_some_and(|&l| l > indent) {
                levels.pop();
            }
            if levels.last() != Some(&indent) {
                levels.push(indent);
            }
            flat.push((heading_depth + levels.len(), item.trim().to_string(), vec![]));
            continue;
        }
        match flat.last_mut() {
            Some(last) => last.2.push(t.to_string()),
            None => root.note.push(t.to_string()),
        }
    }
    let mut i = 0;
    root.children = build(&flat, &mut i, 0);
    root
}

fn build(flat: &[(usize, String, Vec<String>)], i: &mut usize, parent_depth: usize) -> Vec<Node> {
    let mut out = vec![];
    while *i < flat.len() && flat[*i].0 > parent_depth {
        let (depth, text, note) = &flat[*i];
        *i += 1;
        let mut n = Node { text: text.clone(), note: note.clone(), ..Default::default() };
        n.children = build(flat, i, *depth);
        out.push(n);
    }
    out
}

/// 트리 → 마크다운.
pub fn to_markdown(root: &Node) -> String {
    let mut s = format!("# {}\n", root.text);
    for n in &root.note {
        s.push_str(n);
        s.push('\n');
    }
    s.push('\n');
    fn walk(s: &mut String, n: &Node, depth: usize) {
        let ind = "  ".repeat(depth);
        s.push_str(&format!("{ind}- {}\n", n.text));
        for line in &n.note {
            s.push_str(&format!("{ind}  {line}\n"));
        }
        for c in &n.children {
            walk(s, c, depth + 1);
        }
    }
    for c in &root.children {
        walk(&mut s, c, 0);
    }
    s
}

// ---------- 배치 ----------

struct Laid {
    path: Vec<usize>,
    rect: Rect,
    depth: usize,
    branch: usize,
    hidden_children: usize,
}

const H_GAP: f32 = 48.0;
const V_GAP: f32 = 10.0;
const PALETTE: [Color32; 6] = [
    Color32::from_rgb(86, 156, 214),
    Color32::from_rgb(214, 132, 86),
    Color32::from_rgb(106, 176, 96),
    Color32::from_rgb(190, 110, 190),
    Color32::from_rgb(200, 170, 70),
    Color32::from_rgb(90, 180, 180),
];

fn font_for(depth: usize) -> egui::FontId {
    egui::FontId::proportional(match depth { 0 => 20.0, 1 => 16.0, _ => 14.0 })
}

fn node_size(ui: &egui::Ui, n: &Node, depth: usize) -> Vec2 {
    let text = if n.text.is_empty() { " " } else { n.text.as_str() };
    let g = ui.painter().layout(text.to_string(), font_for(depth), Color32::WHITE, 260.0);
    g.size() + egui::vec2(20.0, 12.0)
}

fn subtree_h(ui: &egui::Ui, n: &Node, depth: usize) -> f32 {
    let own = node_size(ui, n, depth).y;
    if n.collapsed || n.children.is_empty() {
        return own;
    }
    let kids: f32 = n.children.iter().map(|c| subtree_h(ui, c, depth + 1)).sum::<f32>() + V_GAP * (n.children.len() as f32 - 1.0);
    own.max(kids)
}

#[allow(clippy::too_many_arguments)] // 재귀로 내려가며 넘기는 값들이라 묶으면 오히려 읽기 어렵다
fn layout(ui: &egui::Ui, n: &Node, path: Vec<usize>, depth: usize, branch: usize, x: f32, y_center: f32, out: &mut Vec<Laid>) {
    let size = node_size(ui, n, depth);
    let rect = Rect::from_min_size(egui::pos2(x, y_center - size.y / 2.0), size);
    out.push(Laid { path: path.clone(), rect, depth, branch, hidden_children: if n.collapsed { n.count() - 1 } else { 0 } });
    if n.collapsed || n.children.is_empty() {
        return;
    }
    let heights: Vec<f32> = n.children.iter().map(|c| subtree_h(ui, c, depth + 1)).collect();
    let total: f32 = heights.iter().sum::<f32>() + V_GAP * (heights.len() as f32 - 1.0);
    let mut y = y_center - total / 2.0;
    for (i, c) in n.children.iter().enumerate() {
        let mut p = path.clone();
        p.push(i);
        let b = if depth == 0 { i } else { branch };
        layout(ui, c, p, depth + 1, b, rect.max.x + H_GAP, y + heights[i] / 2.0, out);
        y += heights[i] + V_GAP;
    }
}

// ---------- 화면 ----------

pub struct MindMapView {
    root_dir: PathBuf,
    maps: Vec<PathBuf>,
    path: Option<PathBuf>,
    tree: Node,
    mtime: Option<std::time::SystemTime>,
    selected: Vec<usize>,
    editing: Option<String>,
    pan: Vec2,
    zoom: f32,
    undo: Vec<String>,
    dirty_since: Option<Instant>,
    /// 바깥 변경을 마지막으로 확인한 때(프레임마다 디스크를 건드리지 않도록)
    last_check: Instant,
    text_mode: bool,
    text_buf: String,
    rename: Option<String>,
    msg: Option<String>,
    center_next: bool,
    /// 편집 칸에 포커스를 준 대상(한 번만 주기 위해)
    edit_focused_for: Option<Vec<usize>>,
}

impl MindMapView {
    pub fn new(root: &Path) -> MindMapView {
        let mut v = MindMapView {
            root_dir: root.to_path_buf(),
            maps: vec![],
            path: None,
            tree: Node::new("중심 주제"),
            mtime: None,
            selected: vec![],
            editing: None,
            pan: Vec2::ZERO,
            zoom: 1.0,
            undo: vec![],
            dirty_since: None,
            last_check: Instant::now(),
            text_mode: false,
            text_buf: String::new(),
            rename: None,
            msg: None,
            center_next: true,
            edit_focused_for: None,
        };
        v.refresh_list();
        if let Some(p) = v.maps.first().cloned() {
            v.open(&p);
        }
        v
    }

    pub fn set_root(&mut self, root: &Path) {
        self.flush();
        *self = MindMapView::new(root);
    }

    fn dir(&self) -> PathBuf {
        self.root_dir.join(store::MINDMAP)
    }

    pub fn refresh_list(&mut self) {
        let mut v = suite_core::fsutil::list_files_with_ext(&self.dir(), &["md"]);
        v.sort_by(|a, b| suite_core::fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        self.maps = v;
    }

    pub fn open(&mut self, p: &Path) {
        self.flush();
        let title = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let text = store::read_text(p).unwrap_or_default();
        self.tree = parse(&text, &title);
        self.path = Some(p.to_path_buf());
        self.mtime = store::mtime(p);
        self.selected = vec![];
        self.editing = None;
        self.undo.clear();
        self.center_next = true;
        self.text_buf = to_markdown(&self.tree);
    }

    fn new_map(&mut self) {
        let dir = self.dir();
        let _ = std::fs::create_dir_all(&dir);
        let p = suite_core::fsutil::unique_path(&dir.join("새 마인드맵.md"));
        let _ = store::write_text(&p, "# 중심 주제\n\n- 가지 1\n- 가지 2\n");
        self.refresh_list();
        self.open(&p);
        self.rename = Some(String::new());
    }

    /// 바뀐 내용이 있으면 바로 저장.
    pub fn flush(&mut self) {
        if self.dirty_since.take().is_some() {
            self.save();
        }
    }

    fn save(&mut self) {
        let Some(p) = self.path.clone() else { return };
        if store::mtime(&p) != self.mtime && p.exists() {
            // 다른 곳에서 바뀌었으면 덮어쓰지 않고 사본으로
            let copy = suite_core::fsutil::unique_path(&p.with_file_name(format!("{} (내 사본).md", p.file_stem().unwrap_or_default().to_string_lossy())));
            let _ = store::write_text(&copy, &to_markdown(&self.tree));
            self.msg = Some("다른 곳에서 바뀌어 내 편집을 사본으로 저장했습니다".into());
            self.refresh_list();
            self.open(&p);
            return;
        }
        match store::write_text(&p, &to_markdown(&self.tree)) {
            Ok(()) => self.mtime = store::mtime(&p),
            Err(e) => self.msg = Some(format!("저장 실패: {e:#}")),
        }
    }

    pub fn poll_disk(&mut self, ctx: &egui::Context) {
        if let Some(t) = self.dirty_since {
            if t.elapsed().as_millis() > 600 && self.editing.is_none() {
                self.flush();
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(300));
            }
            return;
        }
        // 네트워크·동기화 폴더에서는 파일 상태를 묻는 것도 느릴 수 있으므로 2초에 한 번만 본다
        if self.last_check.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        self.last_check = Instant::now();
        if let Some(p) = self.path.clone() {
            if p.exists() && store::mtime(&p) != self.mtime && self.editing.is_none() {
                let sel = self.selected.clone();
                self.open(&p);
                self.selected = sel;
                if self.tree.get(&self.selected).is_none() {
                    self.selected.clear();
                }
                self.center_next = false;
            }
        }
    }

    fn snapshot(&mut self) {
        self.undo.push(to_markdown(&self.tree));
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
    }

    fn changed(&mut self) {
        self.dirty_since = Some(Instant::now());
        self.text_buf = to_markdown(&self.tree);
    }

    fn add_child(&mut self) {
        self.snapshot();
        let sel = self.selected.clone();
        if let Some(n) = self.tree.get_mut(&sel) {
            n.collapsed = false;
            n.children.push(Node::new(""));
            let i = n.children.len() - 1;
            self.selected.push(i);
            self.editing = Some(String::new());
            self.changed();
        }
    }

    fn add_sibling(&mut self) {
        if self.selected.is_empty() {
            return self.add_child();
        }
        self.snapshot();
        let mut parent = self.selected.clone();
        let i = parent.pop().unwrap();
        if let Some(n) = self.tree.get_mut(&parent) {
            n.children.insert(i + 1, Node::new(""));
            parent.push(i + 1);
            self.selected = parent;
            self.editing = Some(String::new());
            self.changed();
        }
    }

    fn delete(&mut self) {
        if self.selected.is_empty() {
            return;
        }
        self.snapshot();
        let mut parent = self.selected.clone();
        let i = parent.pop().unwrap();
        if let Some(n) = self.tree.get_mut(&parent) {
            n.children.remove(i);
            if n.children.is_empty() {
                self.selected = parent;
            } else {
                parent.push(i.min(n.children.len() - 1));
                self.selected = parent;
            }
            self.changed();
        }
    }

    fn move_sibling(&mut self, delta: i32) {
        if self.selected.is_empty() {
            return;
        }
        let mut parent = self.selected.clone();
        let i = parent.pop().unwrap();
        let len = self.tree.get(&parent).map(|n| n.children.len()).unwrap_or(0);
        let j = i as i32 + delta;
        if j < 0 || j as usize >= len {
            return;
        }
        self.snapshot();
        if let Some(n) = self.tree.get_mut(&parent) {
            n.children.swap(i, j as usize);
            parent.push(j as usize);
            self.selected = parent;
            self.changed();
        }
    }

    /// 수준 내리기: 바로 위 형제의 마지막 하위로.
    fn indent(&mut self) {
        let mut parent = self.selected.clone();
        let Some(i) = parent.pop() else { return };
        if i == 0 {
            return;
        }
        self.snapshot();
        let Some(p) = self.tree.get_mut(&parent) else { return };
        let node = p.children.remove(i);
        let prev = &mut p.children[i - 1];
        prev.collapsed = false;
        prev.children.push(node);
        let k = prev.children.len() - 1;
        parent.extend([i - 1, k]);
        self.selected = parent;
        self.changed();
    }

    /// 수준 올리기: 부모의 바로 다음 형제로.
    fn outdent(&mut self) {
        if self.selected.len() < 2 {
            return;
        }
        self.snapshot();
        let mut parent = self.selected.clone();
        let i = parent.pop().unwrap();
        let pi = *parent.last().unwrap();
        let node = self.tree.get_mut(&parent).map(|p| p.children.remove(i));
        parent.pop();
        if let (Some(node), Some(gp)) = (node, self.tree.get_mut(&parent)) {
            gp.children.insert(pi + 1, node);
            parent.push(pi + 1);
            self.selected = parent;
            self.changed();
        }
    }

    fn commit_edit(&mut self) {
        if let Some(text) = self.editing.take() {
            let sel = self.selected.clone();
            let text = text.trim().to_string();
            if let Some(n) = self.tree.get_mut(&sel) {
                if text.is_empty() && !sel.is_empty() && n.text.is_empty() {
                    // 새로 만들고 아무것도 안 쓴 가지는 지운다
                    self.delete();
                    return;
                }
                if !text.is_empty() && n.text != text {
                    n.text = text;
                }
                self.changed();
            }
        }
    }

    fn keys(&mut self, ui: &egui::Ui) {
        use egui::{Key, Modifiers};
        if self.editing.is_some() {
            return;
        }
        let pressed = |k: Key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        let ctrl = |k: Key| ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        if ctrl(Key::Z) {
            if let Some(prev) = self.undo.pop() {
                let title = self.tree.text.clone();
                self.tree = parse(&prev, &title);
                if self.tree.get(&self.selected).is_none() {
                    self.selected.clear();
                }
                self.changed();
            }
        } else if ctrl(Key::ArrowUp) {
            self.move_sibling(-1);
        } else if ctrl(Key::ArrowDown) {
            self.move_sibling(1);
        } else if ctrl(Key::ArrowRight) {
            self.indent();
        } else if ctrl(Key::ArrowLeft) {
            self.outdent();
        } else if pressed(Key::Tab) || pressed(Key::Insert) {
            self.add_child();
        } else if pressed(Key::Enter) {
            self.add_sibling();
        } else if pressed(Key::F2) {
            self.editing = self.tree.get(&self.selected).map(|n| n.text.clone());
        } else if pressed(Key::Delete) || pressed(Key::Backspace) {
            self.delete();
        } else if pressed(Key::Space) {
            let sel = self.selected.clone();
            if let Some(n) = self.tree.get_mut(&sel) {
                if !n.children.is_empty() {
                    n.collapsed = !n.collapsed;
                }
            }
        } else if pressed(Key::ArrowLeft) {
            self.selected.pop();
        } else if pressed(Key::ArrowRight) {
            let sel = self.selected.clone();
            if let Some(n) = self.tree.get_mut(&sel) {
                if !n.children.is_empty() {
                    n.collapsed = false;
                    self.selected.push(0);
                }
            }
        }
        // 위아래: 형제 사이 이동
        let up = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
        let down = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
        if (up || down) && !self.selected.is_empty() {
            let mut parent = self.selected.clone();
            let i = parent.pop().unwrap();
            let len = self.tree.get(&parent).map(|n| n.children.len()).unwrap_or(0);
            let j = if up { i.saturating_sub(1) } else { (i + 1).min(len.saturating_sub(1)) };
            parent.push(j);
            self.selected = parent;
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("mm_list").default_size(180.0).show(ui, |ui| {
            if ui.button("＋ 새 마인드맵").clicked() {
                self.new_map();
            }
            ui.separator();
            let mut open = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                for p in &self.maps {
                    let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    let cur = self.path.as_ref() == Some(p);
                    let label = if store::is_conflict_copy(p) { format!("⚠ {name}") } else { name };
                    if ui.selectable_label(cur, label).clicked() && !cur {
                        open = Some(p.clone());
                    }
                }
                if self.maps.is_empty() {
                    ui.weak("마인드맵이 없습니다");
                }
            });
            if let Some(p) = open {
                self.open(&p);
            }
        });

        let Some(path) = self.path.clone() else {
            ui.centered_and_justified(|ui| {
                if ui.button("＋ 첫 마인드맵 만들기").clicked() {
                    self.new_map();
                }
            });
            return;
        };

        ui.horizontal(|ui| {
            match &mut self.rename {
                Some(name) => {
                    let r = ui.add(egui::TextEdit::singleline(name).hint_text("이름 입력 후 Enter").desired_width(220.0));
                    r.request_focus();
                    if r.lost_focus() {
                        let n = store::clean_name(name);
                        if !n.is_empty() && n != "이름없음" && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            self.flush();
                            let target = suite_core::fsutil::unique_path(&path.with_file_name(format!("{n}.md")));
                            if std::fs::rename(&path, &target).is_ok() {
                                if self.tree.text == "중심 주제" {
                                    self.tree.text = n.clone();
                                    let _ = store::write_text(&target, &to_markdown(&self.tree));
                                }
                                self.refresh_list();
                                self.open(&target);
                            }
                        }
                        self.rename = None;
                    }
                }
                None => {
                    ui.heading(path.file_stem().unwrap_or_default().to_string_lossy());
                    if ui.small_button("✏").on_hover_text("이름 바꾸기").clicked() {
                        self.rename = Some(path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
                    }
                }
            }
            ui.separator();
            if ui.button("가운데로").clicked() {
                self.center_next = true;
                self.zoom = 1.0;
            }
            if ui.toggle_value(&mut self.text_mode, "글로 편집").on_hover_text("마크다운 목록으로 직접 고치기").changed() && self.text_mode {
                self.flush();
                self.text_buf = to_markdown(&self.tree);
            }
            if ui.button("🗑").on_hover_text("이 마인드맵을 보관함으로").clicked() {
                self.dirty_since = None;
                if store::move_to_trash(&path).is_ok() {
                    self.path = None;
                    self.refresh_list();
                    if let Some(p) = self.maps.first().cloned() {
                        self.open(&p);
                    }
                }
                return;
            }
            if store::is_conflict_copy(&path) && ui.button("원본에 합치기").clicked() {
                match store::resolve_by_merge(&path) {
                    Ok(orig) => {
                        self.path = None;
                        self.refresh_list();
                        self.open(&orig);
                    }
                    Err(e) => self.msg = Some(format!("{e:#}")),
                }
                return;
            }
            if let Some(m) = &self.msg {
                ui.weak(m);
            }
        });
        ui.weak("Tab 하위 · Enter 형제 · F2/더블클릭 고치기 · Del 지우기 · Ctrl+방향키 옮기기 · Space 접기 · Ctrl+Z 되돌리기");

        if self.text_mode {
            egui::Panel::right("mm_text").default_size(320.0).show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let r = ui.add(egui::TextEdit::multiline(&mut self.text_buf).code_editor().desired_width(f32::INFINITY).desired_rows(30));
                    if r.changed() {
                        let title = self.tree.text.clone();
                        self.snapshot();
                        self.tree = parse(&self.text_buf, &title);
                        if self.tree.get(&self.selected).is_none() {
                            self.selected.clear();
                        }
                        self.dirty_since = Some(Instant::now());
                    }
                });
            });
        }
        self.canvas(ui);
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let rect = Rect::from_min_size(ui.cursor().min, ui.available_size());
        let id = ui.scope_id().with("mm_canvas");
        // 캔버스가 포커스를 가졌거나 아무것도 포커스가 없을 때만 단축키 처리
        let focused = ui.memory(|m| m.focused());
        if focused.is_none() || focused == Some(id) {
            self.keys(ui);
        }
        let resp = ui.interact(rect, id, egui::Sense::click_and_drag());
        ui.advance_cursor_after_rect(rect);
        if resp.clicked() || resp.drag_started() || (focused.is_none() && self.editing.is_none() && resp.hovered()) {
            resp.request_focus();
        }
        if ui.memory(|m| m.has_focus(id)) {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false })
            });
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);

        let mut laid = vec![];
        layout(ui, &self.tree, vec![], 0, 0, 0.0, 0.0, &mut laid);
        if self.center_next {
            let bb = laid.iter().fold(Rect::NOTHING, |a, l| a.union(l.rect));
            self.pan = rect.center().to_vec2() - bb.center().to_vec2() * self.zoom - rect.min.to_vec2();
            if bb.width() * self.zoom > rect.width() {
                self.pan.x = 20.0 - bb.min.x * self.zoom;
            }
            self.center_next = false;
        }

        // 화면 이동·확대
        if resp.dragged() {
            self.pan += resp.drag_delta();
        }
        if resp.hovered() {
            let (zoom, scroll) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta));
            if zoom != 1.0 {
                if let Some(pos) = resp.hover_pos() {
                    let before = (pos - rect.min - self.pan) / self.zoom;
                    self.zoom = (self.zoom * zoom).clamp(0.3, 3.0);
                    self.pan = pos - rect.min - before * self.zoom;
                }
            } else {
                self.pan += scroll;
            }
        }
        let to_screen = |p: Pos2| rect.min + self.pan + p.to_vec2() * self.zoom;
        let tr = |r: Rect| Rect::from_min_max(to_screen(r.min), to_screen(r.max));

        // 연결선
        let vis = ui.visuals().clone();
        for l in &laid {
            if l.path.is_empty() {
                continue;
            }
            let parent = &l.path[..l.path.len() - 1];
            if let Some(pl) = laid.iter().find(|x| x.path == parent) {
                let a = to_screen(egui::pos2(pl.rect.max.x, pl.rect.center().y));
                let b = to_screen(egui::pos2(l.rect.min.x, l.rect.center().y));
                let c = PALETTE[l.branch % PALETTE.len()];
                let dx = (b.x - a.x) * 0.5;
                let curve = egui::epaint::CubicBezierShape::from_points_stroke(
                    [a, a + egui::vec2(dx, 0.0), b - egui::vec2(dx, 0.0), b],
                    false,
                    Color32::TRANSPARENT,
                    egui::Stroke::new(if l.depth == 1 { 2.5 } else { 1.5 } * self.zoom.max(0.5), c),
                );
                painter.add(curve);
            }
        }

        // 노드
        let mut clicked: Option<Vec<usize>> = None;
        let mut dbl = false;
        let pointer = resp.interact_pointer_pos();
        for l in &laid {
            let r = tr(l.rect);
            let node = self.tree.get(&l.path).unwrap();
            let sel = l.path == self.selected;
            let c = PALETTE[l.branch % PALETTE.len()];
            let (fill, text_color) = match l.depth {
                0 => (Color32::from_rgb(60, 90, 140), Color32::WHITE),
                1 => (c.gamma_multiply(0.85), Color32::WHITE),
                _ => (vis.panel_fill, vis.text_color()),
            };
            painter.rect_filled(r, 6.0 * self.zoom, fill);
            if l.depth >= 2 {
                painter.rect_stroke(r, 6.0 * self.zoom, egui::Stroke::new(1.0, c.gamma_multiply(0.7)), egui::StrokeKind::Inside);
            }
            if sel {
                painter.rect_stroke(r.expand(2.0), 7.0 * self.zoom, egui::Stroke::new(2.0, vis.selection.stroke.color), egui::StrokeKind::Outside);
            }
            let editing_this = sel && self.editing.is_some();
            if !editing_this {
                let font = egui::FontId::proportional(font_for(l.depth).size * self.zoom);
                let text = if node.text.is_empty() { "(빈 가지)".to_string() } else { node.text.clone() };
                let g = painter.layout(text, font, text_color, 260.0 * self.zoom);
                painter.galley(r.center() - g.size() / 2.0, g, text_color);
            }
            if !node.note.is_empty() {
                painter.circle_filled(r.right_top() + egui::vec2(-4.0, 4.0), 3.0, Color32::from_rgb(230, 190, 80));
            }
            if l.hidden_children > 0 {
                let cpos = egui::pos2(r.max.x + 10.0, r.center().y);
                painter.circle_filled(cpos, 9.0 * self.zoom.max(0.7), c);
                painter.text(cpos, egui::Align2::CENTER_CENTER, l.hidden_children.to_string(), egui::FontId::proportional(10.0 * self.zoom.max(0.8)), Color32::WHITE);
            }
            if let Some(pos) = pointer {
                if r.contains(pos) && (resp.clicked() || resp.double_clicked()) {
                    clicked = Some(l.path.clone());
                    dbl = resp.double_clicked();
                }
            }
            if !node.note.is_empty() && resp.hover_pos().is_some_and(|p| r.contains(p)) {
                resp.clone().on_hover_text(node.note.join("\n"));
            }
        }

        // 편집 칸
        if self.editing.is_none() {
            self.edit_focused_for = None;
        }
        if self.editing.is_some() {
            if let Some(l) = laid.iter().find(|l| l.path == self.selected) {
                let r = tr(l.rect).expand(2.0);
                let w = r.width().max(160.0);
                let mut text = self.editing.take().unwrap();
                let te = ui.put(
                    Rect::from_min_size(r.min, egui::vec2(w, r.height().max(24.0))),
                    egui::TextEdit::singleline(&mut text).font(egui::FontId::proportional(font_for(l.depth).size * self.zoom.max(0.8))).id(egui::Id::unique("mm_edit")),
                );
                if self.edit_focused_for.as_ref() != Some(&self.selected) {
                    te.request_focus();
                    self.edit_focused_for = Some(self.selected.clone());
                }
                let done = te.lost_focus();
                let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let tab = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab));
                self.editing = Some(text);
                if done || tab {
                    if esc {
                        let sel = self.selected.clone();
                        let empty = self.tree.get(&sel).is_some_and(|n| n.text.is_empty());
                        self.editing = None;
                        if empty && !sel.is_empty() {
                            self.delete();
                        }
                    } else {
                        self.commit_edit();
                        if enter && !self.selected.is_empty() {
                            // 연달아 형제 추가(마인드맵 앱처럼)
                            self.add_sibling();
                        } else if tab {
                            self.add_child();
                        }
                    }
                }
            } else {
                self.editing = None;
            }
        }

        if let Some(p) = clicked {
            if self.editing.is_some() {
                self.commit_edit();
            }
            self.selected = p;
            if dbl {
                self.editing = self.tree.get(&self.selected).map(|n| n.text.clone());
            }
            ui.ctx().memory_mut(|m| m.surrender_focus(egui::Id::unique("mm_edit")));
        } else if resp.clicked() && self.editing.is_some() {
            self.commit_edit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_write() {
        let md = "# 여행 계획\n\n- 교통\n  - 기차\n  - 버스\n    메모 한 줄\n- 숙소\n";
        let t = parse(md, "x");
        assert_eq!(t.text, "여행 계획");
        assert_eq!(t.children.len(), 2);
        assert_eq!(t.children[0].children.len(), 2);
        assert_eq!(t.children[0].children[1].note, vec!["메모 한 줄"]);
        assert_eq!(to_markdown(&t), md);
    }

    #[test]
    fn headings_and_tabs() {
        let md = "# 중심\n## 가지 A\n- 잎 1\n\t- 잎 1-1\n## 가지 B\n1. 하나\n2. 둘\n";
        let t = parse(md, "x");
        assert_eq!(t.children.len(), 2);
        assert_eq!(t.children[0].text, "가지 A");
        assert_eq!(t.children[0].children[0].children[0].text, "잎 1-1");
        assert_eq!(t.children[1].children.len(), 2);
        // 제목 없는 글
        let t = parse("- a\n- b\n", "파일이름");
        assert_eq!(t.text, "파일이름");
        assert_eq!(t.children.len(), 2);
    }
}
