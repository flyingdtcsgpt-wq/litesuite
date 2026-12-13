//! PDF 주석 화면: 도구 줄, 페이지 위에 그리기·고르기·옮기기, 글자 입력, 서명 고르기·그리기.
//! 주석은 [`Pick::uid`]별로 들고 있고, 저장할 때 `ops::compose_annotated`가 PDF에 넣는다.

use crate::annot::{self, Annot, CharBox, Mark, PageGeom, Rgb, P};
use crate::ops::Pick;
use crate::sign;
use egui::{pos2, vec2, Color32, CursorIcon, FontId, Key, Pos2, Rect, Sense, Stroke};
use pdfium_render::prelude::PdfDocument;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use suite_ui::{dialog, egui};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tool {
    /// 보기·고르기·옮기기
    Select,
    Highlight,
    Underline,
    StrikeOut,
    Pen,
    Rect,
    Ellipse,
    Arrow,
    Text,
    Sign,
}

impl Tool {
    const ALL: [Tool; 10] = [Tool::Select, Tool::Highlight, Tool::Underline, Tool::StrikeOut, Tool::Pen, Tool::Rect, Tool::Ellipse, Tool::Arrow, Tool::Text, Tool::Sign];
    fn label(self) -> &'static str {
        match self {
            Tool::Select => "↖ 고르기",
            Tool::Highlight => "형광펜",
            Tool::Underline => "밑줄",
            Tool::StrikeOut => "취소선",
            Tool::Pen => "펜",
            Tool::Rect => "사각형",
            Tool::Ellipse => "원",
            Tool::Arrow => "화살표",
            Tool::Text => "글자",
            Tool::Sign => "✍ 서명",
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Tool::Select => "주석을 눌러 고르고 끌어서 옮깁니다 · Del 지우기",
            Tool::Highlight | Tool::Underline | Tool::StrikeOut => "글자 위를 끌면 줄에 맞춰 칠합니다 · 글자 없는 곳은 사각형 영역",
            Tool::Pen => "끌어서 그립니다",
            Tool::Rect | Tool::Ellipse | Tool::Arrow => "끌어서 그립니다",
            Tool::Text => "누른 곳에 글자를 씁니다 · Enter 확정, Shift+Enter 줄바꿈 · 기존 글자를 누르면 고칩니다",
            Tool::Sign => "서명을 고른 뒤 페이지를 누르면 놓입니다 · 놓은 서명은 끌어서 옮기고 모서리로 크기 조절 · 저장할 때 페이지에 굳혀 넣습니다",
        }
    }
    fn mark(self) -> Option<Mark> {
        match self {
            Tool::Highlight => Some(Mark::Highlight),
            Tool::Underline => Some(Mark::Underline),
            Tool::StrikeOut => Some(Mark::StrikeOut),
            _ => None,
        }
    }
}

const COLORS: [Rgb; 7] = [[220, 30, 30], [240, 130, 0], [30, 150, 60], [30, 90, 220], [130, 50, 200], [20, 20, 20], [255, 255, 255]];
const HL_COLORS: [Rgb; 5] = [[255, 230, 0], [120, 230, 90], [255, 150, 200], [120, 200, 255], [255, 180, 80]];
const SIGN_COLORS: [Rgb; 2] = [[20, 20, 20], [20, 50, 170]];

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct AnnotSettings {
    pub tool: Tool,
    pub color: Rgb,
    pub hl_color: Rgb,
    pub width: f32,
    pub text_size: f32,
    pub flatten: bool,
    pub sign_color: Rgb,
}

impl Default for AnnotSettings {
    fn default() -> Self {
        AnnotSettings { tool: Tool::Select, color: COLORS[0], hl_color: HL_COLORS[0], width: 2.0, text_size: 14.0, flatten: false, sign_color: SIGN_COLORS[0] }
    }
}

type Map = HashMap<u32, Vec<Annot>>;

enum Drag {
    /// 새로 그리는 중
    Draw { start: P, cur: P, pts: Vec<P>, from_char: Option<usize> },
    Move { last: P },
    Resize,
}

struct TextInput {
    uid: u32,
    at: P,
    text: String,
    /// 기존 글자를 고치는 중이면 원래 것(취소하면 되돌림)
    original: Option<Annot>,
    focused: bool,
}

struct Sig {
    path: PathBuf,
    img: Arc<image::RgbaImage>,
    tex: Option<egui::TextureHandle>,
}

#[derive(Default)]
struct Pad {
    strokes: Vec<Vec<[f32; 2]>>,
}

pub struct AnnotUi {
    pub s: AnnotSettings,
    pub annots: Map,
    undo: Vec<Map>,
    redo: Vec<Map>,
    drag: Option<Drag>,
    /// (uid, 목록 안 번호)
    sel: Option<(u32, usize)>,
    text: Option<TextInput>,
    chars: HashMap<(usize, u32), Arc<Vec<CharBox>>>,
    sigs: Option<Vec<Sig>>,
    sig_pick: Option<usize>,
    pad: Option<Pad>,
    tex: HashMap<usize, egui::TextureHandle>,
    /// 주석이 바뀌었음(앱이 "저장 안 됨" 표시)
    pub changed: bool,
    pub message: Option<String>,
}

impl AnnotUi {
    pub fn new() -> AnnotUi {
        let mut s: AnnotSettings = suite_core::settings::load("pdf-annot");
        s.tool = Tool::Select;
        AnnotUi {
            s,
            annots: HashMap::new(),
            undo: vec![],
            redo: vec![],
            drag: None,
            sel: None,
            text: None,
            chars: HashMap::new(),
            sigs: None,
            sig_pick: None,
            pad: None,
            tex: HashMap::new(),
            changed: false,
            message: None,
        }
    }

    pub fn save_settings(&self) {
        let _ = suite_core::settings::save("pdf-annot", &self.s);
    }

    pub fn count(&self) -> usize {
        self.annots.values().map(Vec::len).sum()
    }

    fn snapshot(&mut self) {
        self.undo.push(self.annots.clone());
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.changed = true;
    }

    pub fn undo(&mut self) -> bool {
        self.commit_text();
        let Some(m) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(&mut self.annots, m));
        self.sel = None;
        self.changed = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(m) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(&mut self.annots, m));
        self.sel = None;
        self.changed = true;
        true
    }

    fn add(&mut self, uid: u32, a: Annot) -> usize {
        self.snapshot();
        let list = self.annots.entry(uid).or_default();
        list.push(a);
        list.len() - 1
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some((uid, i)) = self.sel.take() else { return false };
        if self.annots.get(&uid).is_some_and(|l| i < l.len()) {
            self.snapshot();
            self.annots.get_mut(&uid).unwrap().remove(i);
            return true;
        }
        false
    }

    /// 앱의 키 처리 앞에서 부른다. 처리했으면 true.
    pub fn key(&mut self, key: Key, mods: egui::Modifiers) -> bool {
        match key {
            Key::Z if mods.command && !mods.shift => self.undo(),
            Key::Y if mods.command => self.redo(),
            Key::Z if mods.command && mods.shift => self.redo(),
            Key::Delete | Key::Backspace if self.sel.is_some() => self.delete_selected(),
            Key::Escape => {
                if self.drag.take().is_some() || self.text.is_some() {
                    self.cancel_text();
                    true
                } else if self.sel.take().is_some() {
                    true
                } else if self.s.tool != Tool::Select {
                    self.s.tool = Tool::Select;
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// 페이지를 넘기거나 저장하기 전에: 쓰던 글자 확정
    pub fn commit_text(&mut self) {
        let Some(t) = self.text.take() else { return };
        let text = t.text.trim_end().to_string();
        if text.trim().is_empty() {
            if t.original.is_some() {
                // 고치던 글자를 모두 지웠으면 지운 것으로
                self.changed = true;
            }
            return;
        }
        let size = match &t.original {
            Some(Annot::Text { size, .. }) => *size,
            _ => self.s.text_size,
        };
        let color = match &t.original {
            Some(Annot::Text { color, .. }) => *color,
            _ => self.s.color,
        };
        if t.original.is_some() {
            // 고칠 때는 이미 목록에서 빼 두었으므로 되돌리기 기록 없이 넣는다
            self.annots.entry(t.uid).or_default().push(Annot::Text { at: t.at, text, color, size });
            self.changed = true;
        } else {
            self.add(t.uid, Annot::Text { at: t.at, text, color, size });
        }
    }

    fn cancel_text(&mut self) {
        if let Some(t) = self.text.take() {
            if let Some(o) = t.original {
                self.annots.entry(t.uid).or_default().push(o);
            }
        }
    }

    fn chars_for(&mut self, src: usize, page: u32, view: Option<&PdfDocument<'static>>) -> Arc<Vec<CharBox>> {
        self.chars
            .entry((src, page))
            .or_insert_with(|| Arc::new(view.map(|d| crate::render::page_chars(d, page - 1)).unwrap_or_default()))
            .clone()
    }

    // ───────── 도구 줄 ─────────

    pub fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            for t in Tool::ALL {
                if ui.selectable_label(self.s.tool == t, t.label()).on_hover_text(t.hint()).clicked() {
                    self.commit_text();
                    self.s.tool = t;
                    self.drag = None;
                }
            }
            ui.separator();
            let tool = self.s.tool;
            let (palette, cur): (&[Rgb], &mut Rgb) = match tool {
                Tool::Highlight => (&HL_COLORS, &mut self.s.hl_color),
                Tool::Sign => (&SIGN_COLORS, &mut self.s.sign_color),
                _ => (&COLORS, &mut self.s.color),
            };
            if tool != Tool::Select {
                for c in palette {
                    let (rect, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
                    ui.painter().rect_filled(rect, 3.0, Color32::from_rgb(c[0], c[1], c[2]));
                    if cur == c {
                        ui.painter().rect_stroke(rect.expand(2.0), 4.0, Stroke::new(2.0, ui.visuals().strong_text_color()), egui::StrokeKind::Outside);
                    }
                    if resp.clicked() {
                        *cur = *c;
                    }
                }
            }
            match tool {
                Tool::Pen | Tool::Rect | Tool::Ellipse | Tool::Arrow => {
                    ui.label("굵기");
                    ui.add(egui::DragValue::new(&mut self.s.width).range(0.5..=20.0).speed(0.1).suffix("pt"));
                }
                Tool::Text => {
                    ui.label("크기");
                    ui.add(egui::DragValue::new(&mut self.s.text_size).range(6.0..=96.0).speed(0.2).suffix("pt"));
                }
                _ => {}
            }
            ui.separator();
            if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("↶")).on_hover_text("주석 되돌리기 (Ctrl+Z)").clicked() {
                self.undo();
            }
            if ui.add_enabled(!self.redo.is_empty(), egui::Button::new("↷")).on_hover_text("다시 하기 (Ctrl+Y)").clicked() {
                self.redo();
            }
            ui.checkbox(&mut self.s.flatten, "굳혀 저장")
                .on_hover_text("저장할 때 주석을 페이지 내용에 굳혀 넣습니다.\n켜면 주석이 페이지 내용이 되어 다른 프로그램에서 고치거나 지울 수 없습니다.\n끄면 표준 PDF 주석으로 저장됩니다(서명은 늘 굳힘).");
            if let Some((uid, i)) = self.sel {
                if let Some(a) = self.annots.get(&uid).and_then(|l| l.get(i)) {
                    ui.separator();
                    ui.weak(format!("선택: {}", a.label()));
                    if ui.small_button("지우기").clicked() {
                        self.delete_selected();
                    }
                }
            }
        });
    }

    // ───────── 페이지 위 ─────────

    /// 페이지 그림 위에서 주석을 보여 주고 다룬다. `rect`는 화면의 페이지 자리.
    pub fn overlay(&mut self, ui: &mut egui::Ui, rect: Rect, resp: &egui::Response, pick: Pick, g: PageGeom, view: Option<&PdfDocument<'static>>) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect);
        let (dw, _) = g.display_size();
        let k = rect.width() / dw; // 화면 점 / pt
        let to_scr = |p: P| {
            let (u, v) = g.to_display(p);
            pos2(rect.min.x + u * rect.width(), rect.min.y + v * rect.height())
        };
        let to_pdf = |p: Pos2| g.to_user(((p.x - rect.min.x) / rect.width()).clamp(0.0, 1.0), ((p.y - rect.min.y) / rect.height()).clamp(0.0, 1.0));
        let uid = pick.uid;
        let tool = self.s.tool;
        let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
        let press = ctx.input(|i| i.pointer.press_origin()).filter(|p| rect.contains(*p));

        // 이미 있는 주석 그리기
        let list = self.annots.get(&uid).cloned().unwrap_or_default();
        for (i, a) in list.iter().enumerate() {
            self.paint(&ctx, &painter, a, &g, k, &to_scr);
            if self.sel == Some((uid, i)) {
                let b = a.bounds(&g);
                let r = Rect::from_two_pos(to_scr([b[0], b[1]]), to_scr([b[2], b[3]])).expand(3.0);
                painter.rect_stroke(r, 2.0, Stroke::new(1.5, Color32::from_rgb(40, 140, 255)), egui::StrokeKind::Outside);
                if let Annot::Image { at, w, h, .. } = a {
                    let c = to_scr(g.display_box(*at, *w, *h)[3]);
                    painter.rect_filled(Rect::from_center_size(c, vec2(10.0, 10.0)), 2.0, Color32::from_rgb(40, 140, 255));
                }
            }
        }

        // 마우스 모양
        if resp.hovered() {
            let icon = match tool {
                Tool::Select => {
                    let over = pointer.map(to_pdf).and_then(|p| self.hit(uid, &g, p, 4.0 / k));
                    if over.is_some() { CursorIcon::Grab } else { CursorIcon::Default }
                }
                Tool::Text => CursorIcon::Text,
                Tool::Sign => {
                    let over = pointer.map(to_pdf).and_then(|p| self.hit(uid, &g, p, 4.0 / k));
                    if over.is_some() { CursorIcon::Grab } else { CursorIcon::Copy }
                }
                _ => CursorIcon::Crosshair,
            };
            ctx.set_cursor_icon(icon);
        }

        // 서명 미리 보기(마우스 따라다님)
        if tool == Tool::Sign {
            let over = resp.hover_pos().map(to_pdf).and_then(|p| self.hit(uid, &g, p, 4.0 / k)).is_some();
            if let (Some(i), Some(p), false, None) = (self.sig_pick, resp.hover_pos(), over, &self.drag) {
                if let Some(sig) = self.sigs.as_ref().and_then(|s| s.get(i)) {
                    let (w, h) = sign_size(&sig.img);
                    let r = Rect::from_center_size(p, vec2(w * k, h * k));
                    if let Some(t) = &sig.tex {
                        painter.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(160));
                    }
                }
            }
        }

        // 누르기·끌기
        if resp.drag_started() || (resp.clicked() && self.drag.is_none()) {
            let start = press.or(pointer).map(to_pdf);
            if let Some(start) = start {
                self.begin(uid, pick, start, &g, k, resp.drag_started(), view);
            }
        }
        if resp.dragged() {
            if let Some(cur) = pointer.map(to_pdf) {
                self.drag_to(uid, cur, &g);
            }
        }
        if resp.drag_stopped() {
            self.finish_drag(uid, pick, view);
        }

        // 그리는 중인 모양
        let drawing = match &self.drag {
            Some(Drag::Draw { start, cur, pts, from_char, .. }) => Some((*start, *cur, pts.clone(), *from_char)),
            _ => None,
        };
        if let Some((start, cur, pts, from_char)) = drawing {
            let preview = self.draft(tool, start, cur, &pts, from_char, pick, view);
            if let Some(a) = preview {
                self.paint(&ctx, &painter, &a, &g, k, &to_scr);
            }
        }

        // 글자 입력 상자
        self.text_input(&ctx, uid, &g, k, &to_scr);
    }

    /// 사용자 공간 점 `p`에 있는 주석(위에 있는 것 먼저)
    fn hit(&self, uid: u32, g: &PageGeom, p: P, tol: f32) -> Option<usize> {
        let list = self.annots.get(&uid)?;
        list.iter().enumerate().rev().find_map(|(i, a)| {
            let b = a.bounds(g);
            (p[0] >= b[0] - tol && p[0] <= b[2] + tol && p[1] >= b[1] - tol && p[1] <= b[3] + tol).then_some(i)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn begin(&mut self, uid: u32, pick: Pick, start: P, g: &PageGeom, k: f32, is_drag: bool, view: Option<&PdfDocument<'static>>) {
        let tool = self.s.tool;
        if self.text.is_some() {
            self.commit_text();
            if tool == Tool::Text && !is_drag {
                return; // 바깥을 누른 것은 확정만
            }
        }
        match tool {
            Tool::Select => {
                if !self.try_select(uid, g, start, k, is_drag) {
                    self.sel = None;
                }
            }
            Tool::Text => {
                if is_drag {
                    return;
                }
                // 기존 글자를 누르면 고치기
                let hit = self.hit(uid, g, start, 2.0 / k).filter(|&i| matches!(self.annots[&uid][i], Annot::Text { .. }));
                if let Some(i) = hit {
                    self.snapshot();
                    let a = self.annots.get_mut(&uid).unwrap().remove(i);
                    if let Annot::Text { at, text, .. } = &a {
                        self.text = Some(TextInput { uid, at: *at, text: text.clone(), original: Some(a.clone()), focused: false });
                    }
                    self.sel = None;
                } else {
                    // 누른 곳이 첫 줄 가운데쯤 오도록 위로 조금 올린다
                    let up = annot::line_height(self.s.text_size) * 0.5;
                    let d = g.down();
                    let at = [start[0] - d[0] * up, start[1] - d[1] * up];
                    self.text = Some(TextInput { uid, at, text: String::new(), original: None, focused: false });
                }
            }
            Tool::Sign => {
                // 이미 놓은 것을 누르면 고르기·옮기기·크기 바꾸기
                if self.try_select(uid, g, start, k, is_drag) || is_drag {
                    return;
                }
                let Some(sig) = self.sig_pick.and_then(|i| self.sigs.as_ref()?.get(i)) else {
                    self.message = Some("오른쪽에서 서명을 먼저 고르거나 새로 그리세요".into());
                    return;
                };
                let img = sig.img.clone();
                let (w, h) = sign_size(&img);
                // 누른 곳이 서명 가운데
                let (r, d) = (g.right(), g.down());
                let at = [start[0] - r[0] * w / 2.0 - d[0] * h / 2.0, start[1] - r[1] * w / 2.0 - d[1] * h / 2.0];
                let i = self.add(uid, Annot::Image { at, w, h, img });
                self.sel = Some((uid, i));
            }
            _ => {
                if !is_drag {
                    return;
                }
                let from_char = if tool.mark().is_some() {
                    let chars = self.chars_for(pick.src, pick.page, view);
                    annot::char_near(&chars, start, 3.0)
                } else {
                    None
                };
                self.sel = None;
                self.drag = Some(Drag::Draw { start, cur: start, pts: vec![start], from_char });
            }
        }
    }

    /// 누른 곳의 주석을 고른다(끌면 옮기기, 서명 손잡이면 크기 바꾸기). 골랐으면 true.
    fn try_select(&mut self, uid: u32, g: &PageGeom, start: P, k: f32, is_drag: bool) -> bool {
        if let Some((su, si)) = self.sel.filter(|s| s.0 == uid) {
            if let Some(Annot::Image { at, w, h, .. }) = self.annots.get(&su).and_then(|l| l.get(si)) {
                let c = g.display_box(*at, *w, *h)[3];
                if is_drag && (c[0] - start[0]).hypot(c[1] - start[1]) < 8.0 / k {
                    self.snapshot();
                    self.drag = Some(Drag::Resize);
                    return true;
                }
            }
        }
        let Some(i) = self.hit(uid, g, start, 4.0 / k) else { return false };
        self.sel = Some((uid, i));
        if is_drag {
            self.snapshot();
            self.drag = Some(Drag::Move { last: start });
        }
        true
    }

    fn drag_to(&mut self, uid: u32, cur: P, g: &PageGeom) {
        match &mut self.drag {
            Some(Drag::Draw { cur: c, pts, .. }) => {
                *c = cur;
                if pts.last().is_none_or(|l| (l[0] - cur[0]).hypot(l[1] - cur[1]) > 0.7) {
                    pts.push(cur);
                }
            }
            Some(Drag::Move { last }) => {
                let (dx, dy) = (cur[0] - last[0], cur[1] - last[1]);
                *last = cur;
                if let Some((su, si)) = self.sel {
                    if su == uid {
                        if let Some(a) = self.annots.get_mut(&su).and_then(|l| l.get_mut(si)) {
                            a.translate(dx, dy);
                        }
                    }
                }
            }
            Some(Drag::Resize) => {
                if let Some((su, si)) = self.sel {
                    if let Some(Annot::Image { at, w, h, .. }) = self.annots.get_mut(&su).and_then(|l| l.get_mut(si)) {
                        let r = g.right();
                        let along = (cur[0] - at[0]) * r[0] + (cur[1] - at[1]) * r[1];
                        let aspect = *h / w.max(0.1);
                        *w = along.max(16.0);
                        *h = *w * aspect;
                    }
                }
            }
            None => {}
        }
    }

    fn finish_drag(&mut self, uid: u32, pick: Pick, view: Option<&PdfDocument<'static>>) {
        let Some(d) = self.drag.take() else { return };
        if let Drag::Draw { start, cur, pts, from_char, .. } = d {
            if let Some(a) = self.draft(self.s.tool, start, cur, &pts, from_char, pick, view) {
                let tiny = {
                    let b = [start[0].min(cur[0]), start[1].min(cur[1]), start[0].max(cur[0]), start[1].max(cur[1])];
                    b[2] - b[0] < 2.0 && b[3] - b[1] < 2.0
                };
                if !tiny || matches!(a, Annot::Mark { .. }) {
                    self.add(uid, a);
                }
            }
        }
    }

    /// 끌기 상태에서 만들어질 주석
    #[allow(clippy::too_many_arguments)]
    fn draft(&mut self, tool: Tool, start: P, cur: P, pts: &[P], from_char: Option<usize>, pick: Pick, view: Option<&PdfDocument<'static>>) -> Option<Annot> {
        let (color, width) = (self.s.color, self.s.width);
        Some(match tool {
            Tool::Highlight | Tool::Underline | Tool::StrikeOut => {
                let kind = tool.mark()?;
                let color = if kind == Mark::Highlight { self.s.hl_color } else { color };
                let quads = match from_char {
                    Some(i0) => {
                        let chars = self.chars_for(pick.src, pick.page, view);
                        let i1 = annot::char_near(&chars, cur, f32::MAX)?;
                        annot::line_rects(&chars, i0, i1)
                    }
                    None => {
                        let b = [start[0].min(cur[0]), start[1].min(cur[1]), start[0].max(cur[0]), start[1].max(cur[1])];
                        if b[2] - b[0] < 2.0 || b[3] - b[1] < 2.0 {
                            return None;
                        }
                        vec![b]
                    }
                };
                if quads.is_empty() {
                    return None;
                }
                Annot::Mark { kind, quads, color }
            }
            Tool::Pen => Annot::Ink { strokes: vec![pts.to_vec()], color, width },
            Tool::Rect => Annot::Rect { a: start, b: cur, color, width },
            Tool::Ellipse => Annot::Ellipse { a: start, b: cur, color, width },
            Tool::Arrow => Annot::Arrow { a: start, b: cur, color, width },
            _ => return None,
        })
    }

    fn texture_for(&mut self, ctx: &egui::Context, img: &Arc<image::RgbaImage>) -> egui::TextureHandle {
        let key = Arc::as_ptr(img) as usize;
        self.tex
            .entry(key)
            .or_insert_with(|| {
                let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
                ctx.load_texture("sig", ci, egui::TextureOptions::LINEAR)
            })
            .clone()
    }

    /// 주석을 화면에 그린다(저장되는 모양과 같게 그리려 함)
    fn paint(&mut self, ctx: &egui::Context, p: &egui::Painter, a: &Annot, g: &PageGeom, k: f32, to_scr: &dyn Fn(P) -> Pos2) {
        let col = |c: Rgb| Color32::from_rgb(c[0], c[1], c[2]);
        match a {
            Annot::Mark { kind, quads, color } => {
                for q in quads {
                    let r = Rect::from_two_pos(to_scr([q[0], q[1]]), to_scr([q[2], q[3]]));
                    // 화면에서 본 줄 높이 방향(회전한 페이지는 가로가 높이)
                    let h = q[3] - q[1];
                    let band = |from: f32, thick: f32| Rect::from_two_pos(to_scr([q[0], q[1] + h * from]), to_scr([q[2], q[1] + h * from + thick]));
                    match kind {
                        Mark::Highlight => {
                            p.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(color[0], color[1], color[2], 150));
                        }
                        Mark::Underline => {
                            p.rect_filled(band(0.12, (h * 0.07).max(0.6)), 0.0, col(*color));
                        }
                        Mark::StrikeOut => {
                            p.rect_filled(band(0.42, (h * 0.07).max(0.6)), 0.0, col(*color));
                        }
                    }
                }
            }
            Annot::Ink { strokes, color, width } => {
                for s in strokes {
                    p.add(egui::Shape::line(s.iter().map(|q| to_scr(*q)).collect(), Stroke::new(width * k, col(*color))));
                }
            }
            Annot::Rect { a, b, color, width } => {
                p.rect_stroke(Rect::from_two_pos(to_scr(*a), to_scr(*b)), 0.0, Stroke::new(width * k, col(*color)), egui::StrokeKind::Middle);
            }
            Annot::Ellipse { a, b, color, width } => {
                let r = Rect::from_two_pos(to_scr(*a), to_scr(*b));
                let pts: Vec<Pos2> = (0..=64)
                    .map(|i| {
                        let t = i as f32 / 64.0 * std::f32::consts::TAU;
                        pos2(r.center().x + r.width() / 2.0 * t.cos(), r.center().y + r.height() / 2.0 * t.sin())
                    })
                    .collect();
                p.add(egui::Shape::line(pts, Stroke::new(width * k, col(*color))));
            }
            Annot::Arrow { a, b, color, width } => {
                let h = annot::arrow_head(*a, *b, *width);
                let base = [(h[1][0] + h[2][0]) / 2.0, (h[1][1] + h[2][1]) / 2.0];
                p.line_segment([to_scr(*a), to_scr(base)], Stroke::new(width * k, col(*color)));
                p.add(egui::Shape::convex_polygon(h.iter().map(|q| to_scr(*q)).collect(), col(*color), Stroke::NONE));
            }
            Annot::Text { at, text, color, size } => {
                let lh = annot::line_height(*size) * k;
                let origin = to_scr(*at);
                for (i, line) in text.split('\n').enumerate() {
                    p.text(origin + vec2(0.0, lh * i as f32), egui::Align2::LEFT_TOP, line, FontId::proportional(size * k), col(*color));
                }
            }
            Annot::Image { at, w, h, img } => {
                let t = self.texture_for(ctx, img);
                let corners = g.display_box(*at, *w, *h);
                let r = Rect::from_two_pos(to_scr(corners[0]), to_scr(corners[3]));
                p.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
        }
    }

    fn text_input(&mut self, ctx: &egui::Context, uid: u32, g: &PageGeom, k: f32, to_scr: &dyn Fn(P) -> Pos2) {
        let Some(t) = self.text.as_mut().filter(|t| t.uid == uid) else { return };
        let size = match &t.original {
            Some(Annot::Text { size, .. }) => *size,
            _ => self.s.text_size,
        };
        let color = match &t.original {
            Some(Annot::Text { color, .. }) => *color,
            _ => self.s.color,
        };
        let _ = g;
        let at = to_scr(t.at);
        let (mut done, mut cancel) = (false, false);
        egui::Area::new(egui::Id::unique("pdf_text_input")).fixed_pos(at).order(egui::Order::Foreground).show(ctx, |ui| {
            let te = egui::TextEdit::multiline(&mut t.text)
                .font(FontId::proportional((size * k).max(6.0)))
                .text_color(Color32::from_rgb(color[0], color[1], color[2]))
                .background_color(Color32::from_white_alpha(200))
                .desired_rows(1)
                .desired_width((size * k * 14.0).max(160.0))
                .hint_text("글자 입력 · Enter 확정");
            let r = ui.add(te);
            // 새 영역은 첫 프레임에 보이지 않아 포커스 요청이 안 먹을 수 있으므로, 실제로 잡힐 때까지 요청
            if !t.focused {
                if r.has_focus() {
                    t.focused = true;
                } else {
                    r.request_focus();
                }
            }
            if r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
                done = true;
            }
            if ui.input(|i| i.key_pressed(Key::Escape)) {
                cancel = true;
            }
        });
        if done {
            // Enter로 들어간 줄바꿈 하나는 버린다
            if let Some(t) = self.text.as_mut() {
                if t.text.ends_with('\n') {
                    t.text.pop();
                }
            }
            self.commit_text();
        } else if cancel {
            self.cancel_text();
        }
    }

    // ───────── 서명 ─────────

    fn load_sigs(&mut self, ctx: &egui::Context) {
        if self.sigs.is_some() {
            return;
        }
        let mut v = vec![];
        for path in sign::list() {
            if let Ok(img) = sign::load(&path) {
                v.push(Sig { path, img: Arc::new(img), tex: None });
            }
        }
        for s in &mut v {
            let ci = egui::ColorImage::from_rgba_unmultiplied([s.img.width() as usize, s.img.height() as usize], s.img.as_raw());
            s.tex = Some(ctx.load_texture("sigthumb", ci, egui::TextureOptions::LINEAR));
        }
        if self.sig_pick.is_none() && !v.is_empty() {
            self.sig_pick = Some(0);
        }
        self.sigs = Some(v);
    }

    fn added_sig(&mut self, path: PathBuf) {
        self.sigs = None;
        self.sig_pick = None;
        // 다시 읽은 뒤 방금 것을 고른다(최근 것이 맨 앞)
        let _ = path;
    }

    /// 다른 페이지로 가면 쓰던 글자를 확정하고 선택을 푼다
    pub fn on_page(&mut self, uid: u32) {
        if self.text.as_ref().is_some_and(|t| t.uid != uid) {
            self.commit_text();
        }
        if self.sel.is_some_and(|s| s.0 != uid) {
            self.sel = None;
        }
    }

    pub fn active_sign_panel(&self) -> bool {
        self.s.tool == Tool::Sign
    }

    pub fn sign_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.load_sigs(&ctx);
        ui.add_space(6.0);
        ui.strong("서명");
        ui.horizontal(|ui| {
            if ui.button("✍ 새로 그리기").clicked() {
                self.pad = Some(Pad::default());
            }
            if ui.button("🖼 이미지에서…").on_hover_text("종이에 쓴 서명 사진·스캔이나 도장 이미지(흰 바탕은 투명하게 바꿉니다)").clicked() {
                if let Some(p) = dialog::pick_file(&[("이미지", suite_core::catalog::IMAGE_EXTS)]) {
                    let r = image::open(&p).map_err(anyhow::Error::from).and_then(|img| {
                        let img = sign::from_image(img).ok_or_else(|| anyhow::anyhow!("이미지에서 서명을 찾지 못했습니다"))?;
                        sign::save_new(&img)
                    });
                    match r {
                        Ok(path) => self.added_sig(path),
                        Err(e) => self.message = Some(format!("{e:#}")),
                    }
                }
            }
        });
        ui.weak("고른 뒤 페이지를 누르면 놓입니다. 놓은 서명은 끌어서 옮기고, 오른쪽 아래 손잡이로 크기를 바꿉니다.");
        ui.separator();
        let mut remove = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            let sigs = self.sigs.as_ref().map(|s| s.len()).unwrap_or(0);
            if sigs == 0 {
                ui.weak("저장된 서명이 없습니다");
            }
            for i in 0..sigs {
                let sig = &self.sigs.as_ref().unwrap()[i];
                let picked = self.sig_pick == Some(i);
                let frame = egui::Frame::new()
                    .inner_margin(6.0)
                    .corner_radius(4.0)
                    .fill(Color32::WHITE)
                    .stroke(if picked { Stroke::new(2.5, Color32::from_rgb(40, 140, 255)) } else { Stroke::new(1.0, Color32::from_gray(150)) });
                let resp = frame
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width() - 12.0);
                        if let Some(t) = &sig.tex {
                            let s = t.resolution_vec2();
                            let scale = ((ui.available_width()) / s.x).min(60.0 / s.y);
                            ui.vertical_centered(|ui| ui.image((t.id(), s * scale)));
                        }
                    })
                    .response
                    .interact(Sense::click());
                if resp.clicked() {
                    self.sig_pick = Some(i);
                }
                resp.context_menu(|ui| {
                    if ui.button("이 서명 지우기").clicked() {
                        remove = Some(i);
                        ui.close();
                    }
                });
                ui.add_space(4.0);
            }
        });
        if let Some(i) = remove {
            if let Some(s) = self.sigs.as_ref().and_then(|v| v.get(i)) {
                let _ = std::fs::remove_file(&s.path);
            }
            self.sigs = None;
            self.sig_pick = None;
        }
        self.pad_modal(&ctx);
    }

    fn pad_modal(&mut self, ctx: &egui::Context) {
        let Some(pad) = &mut self.pad else { return };
        let (mut save, mut close) = (false, false);
        let color = self.s.sign_color;
        egui::Modal::new(egui::Id::unique("sign_pad")).show(ctx, |ui| {
            ui.heading("서명 그리기");
            ui.weak("마우스나 펜으로 쓰세요");
            let (rect, resp) = ui.allocate_exact_size(vec2(520.0, 200.0), Sense::drag());
            let p = ui.painter_at(rect);
            p.rect_filled(rect, 4.0, Color32::WHITE);
            p.line_segment([pos2(rect.min.x + 30.0, rect.max.y - 45.0), pos2(rect.max.x - 30.0, rect.max.y - 45.0)], Stroke::new(1.0, Color32::from_gray(210)));
            if resp.drag_started() {
                if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                    pad.strokes.push(vec![[o.x - rect.min.x, o.y - rect.min.y]]);
                }
            }
            if resp.dragged() {
                if let (Some(pos), Some(s)) = (resp.interact_pointer_pos(), pad.strokes.last_mut()) {
                    let q = [(pos.x - rect.min.x).clamp(0.0, rect.width()), (pos.y - rect.min.y).clamp(0.0, rect.height())];
                    if s.last().is_none_or(|l| (l[0] - q[0]).hypot(l[1] - q[1]) > 0.8) {
                        s.push(q);
                    }
                }
            }
            let c = Color32::from_rgb(color[0], color[1], color[2]);
            for s in &pad.strokes {
                let pts: Vec<Pos2> = s.iter().map(|q| rect.min + vec2(q[0], q[1])).collect();
                if pts.len() == 1 {
                    p.circle_filled(pts[0], 1.6, c);
                } else {
                    p.add(egui::Shape::line(pts, Stroke::new(3.2, c)));
                }
            }
            ui.horizontal(|ui| {
                for sc in SIGN_COLORS {
                    if ui.selectable_label(self.s.sign_color == sc, if sc == SIGN_COLORS[0] { "검정" } else { "파랑" }).clicked() {
                        self.s.sign_color = sc;
                    }
                }
                ui.separator();
                if ui.button("다시 쓰기").clicked() {
                    pad.strokes.clear();
                }
                if ui.add_enabled(!pad.strokes.is_empty(), egui::Button::new("저장")).clicked() {
                    save = true;
                }
                if ui.button("취소").clicked() {
                    close = true;
                }
            });
        });
        if save {
            let strokes = std::mem::take(&mut pad.strokes);
            match sign::rasterize(&strokes, color, 3.2, 3.0).map(|img| sign::save_new(&img)) {
                Some(Ok(path)) => self.added_sig(path),
                Some(Err(e)) => self.message = Some(format!("{e:#}")),
                None => {}
            }
            self.pad = None;
        } else if close {
            self.pad = None;
        }
    }
}

/// 처음 놓을 서명 크기(pt): 너비 140pt 기준, 너무 높으면 높이 60pt로
fn sign_size(img: &image::RgbaImage) -> (f32, f32) {
    let aspect = img.height() as f32 / img.width().max(1) as f32;
    let (mut w, mut h) = (140.0, 140.0 * aspect);
    if h > 60.0 {
        h = 60.0;
        w = h / aspect.max(0.01);
    }
    (w, h)
}
