//! 한글 뷰어 창: 쪽 보기(직접 그림) / 텍스트 보기(선택·복사), 찾기, 내보내기.

use crate::layout::{Item, Page};
use crate::{export, fonts, Loaded};
use egui::{pos2, vec2, Color32, FontFamily, FontId, Rect, Stroke};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use suite_core::settings;
use suite_ui::{dialog, egui, Toast};

const ID: &str = "hwp";
const GAP: f32 = 16.0;
const EXTS: &[&str] = &["hwp", "hwpx"];

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct HwpSettings {
    /// 1.0 = 100%(96DPI 화면 기준 실제 크기)
    zoom: f32,
    fit_width: bool,
    text_view: bool,
    png_dpi: u32,
    text_size: f32,
}

impl Default for HwpSettings {
    fn default() -> Self {
        HwpSettings { zoom: 1.0, fit_width: true, text_view: false, png_dpi: 150, text_size: 15.0 }
    }
}

struct Match {
    page: usize,
    /// pt 단위 (x, y, w, h)
    rect: [f32; 4],
}

pub struct App {
    settings: HwpSettings,
    cur: Option<Loaded>,
    loading: Option<(PathBuf, Receiver<anyhow::Result<Loaded>>)>,
    error: Option<String>,
    textures: HashMap<usize, Option<egui::TextureHandle>>,
    /// egui 글자 크기 보정(문서 글꼴 실제 폭에 맞춤). 0이면 아직 안 잼
    size_fix: f32,
    bold_font: bool,
    page: usize,
    goto: Option<usize>,
    search: String,
    searched: String,
    matches: Vec<Match>,
    match_idx: usize,
    focus_search: bool,
    job: Option<(String, Receiver<Result<String, String>>)>,
    toast: Toast,
}

impl App {
    pub fn new(ctx: &egui::Context, file: Option<PathBuf>) -> App {
        let mut defs = suite_ui::font_definitions();
        let mut bold_font = false;
        if let Some(f) = fonts::get() {
            let fallback = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
            let mut add = |name: &str, font: &fonts::DocFont| {
                let mut data = egui::FontData::from_static(font.data);
                data.index = font.index;
                defs.font_data.insert(name.into(), Arc::new(data));
                defs.families.insert(FontFamily::Name(name.into()), std::iter::once(name.to_string()).chain(fallback.iter().cloned()).collect());
            };
            add("doc", &f.regular);
            if !f.bold.synthetic_bold {
                add("doc-bold", &f.bold);
                bold_font = true;
            }
        }
        ctx.set_fonts(defs);
        // Ctrl +/-는 화면 전체가 아니라 문서 확대에 쓴다
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let mut app = App {
            settings: settings::load(ID),
            cur: None,
            loading: None,
            error: None,
            textures: HashMap::new(),
            size_fix: 0.0,
            bold_font,
            page: 0,
            goto: None,
            search: String::new(),
            searched: String::new(),
            matches: vec![],
            match_idx: 0,
            focus_search: false,
            job: None,
            toast: Toast::default(),
        };
        if let Some(f) = file {
            app.open(f);
        }
        app
    }

    fn open(&mut self, path: PathBuf) {
        let (tx, rx) = channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::load(&p));
        });
        self.loading = Some((path, rx));
        self.error = None;
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some((path, rx)) = &self.loading {
            match rx.try_recv() {
                Ok(Ok(l)) => {
                    self.cur = Some(l);
                    self.textures.clear();
                    self.page = 0;
                    self.goto = Some(0);
                    self.searched.clear();
                    self.matches.clear();
                    self.loading = None;
                }
                Ok(Err(e)) => {
                    self.error = Some(format!("{}\n{e:#}", path.display()));
                    self.loading = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
                Err(_) => self.loading = None,
            }
        }
        if let Some((_, rx)) = &self.job {
            match rx.try_recv() {
                Ok(r) => {
                    self.toast.show(ctx, r.unwrap_or_else(|e| e));
                    self.job = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(80)),
                Err(_) => self.job = None,
            }
        }
    }

    fn calibrate(&mut self, ctx: &egui::Context) {
        if self.size_fix > 0.0 {
            return;
        }
        let Some(f) = fonts::get() else {
            self.size_fix = 1.0;
            return;
        };
        let w = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::new(100.0, FontFamily::Name("doc".into())), '가'));
        let want = f.regular.advance('가') * 100.0;
        self.size_fix = if w > 1.0 { (want / w).clamp(0.5, 2.0) } else { 1.0 };
    }

    fn scale(&self, avail_w: f32) -> f32 {
        let Some(cur) = &self.cur else { return 1.0 };
        if self.settings.fit_width {
            ((avail_w - 2.0 * GAP - 14.0) / cur.layout.width).clamp(0.2, 8.0)
        } else {
            self.settings.zoom * 96.0 / 72.0
        }
    }

    fn set_zoom(&mut self, z: f32, avail_w: f32) {
        if self.settings.fit_width {
            self.settings.zoom = self.scale(avail_w) * 72.0 / 96.0;
        }
        self.settings.fit_width = false;
        self.settings.zoom = z.clamp(0.25, 5.0);
        self.goto = Some(self.page);
    }

    fn run_search(&mut self) {
        self.matches.clear();
        self.match_idx = 0;
        self.searched = self.search.clone();
        let (Some(cur), Some(f)) = (&self.cur, fonts::get()) else { return };
        let q: Vec<char> = self.search.trim().chars().flat_map(|c| c.to_lowercase()).collect();
        if q.is_empty() {
            return;
        }
        for (pi, page) in cur.layout.pages.iter().enumerate() {
            for it in &page.items {
                let Item::Text { x, y, size, bold, text, .. } = it else { continue };
                let chars: Vec<char> = text.chars().collect();
                let lower: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
                let font = f.get(*bold);
                let mut i = 0;
                while i + q.len() <= lower.len() {
                    if lower[i..i + q.len()] == q[..] {
                        let x0: f32 = chars[..i].iter().map(|c| font.advance(*c) * size).sum();
                        let w: f32 = chars[i..i + q.len()].iter().map(|c| font.advance(*c) * size).sum();
                        self.matches.push(Match { page: pi, rect: [x + x0, y - size * 0.9, w, size * 1.15] });
                        i += q.len();
                    } else {
                        i += 1;
                    }
                }
            }
        }
        if let Some(i) = self.matches.iter().position(|m| m.page >= self.page) {
            self.match_idx = i;
        }
        if let Some(m) = self.matches.get(self.match_idx) {
            self.goto = Some(m.page);
        }
    }

    fn next_match(&mut self, step: isize) {
        if self.search != self.searched {
            self.run_search();
            return;
        }
        if self.matches.is_empty() {
            return;
        }
        let n = self.matches.len() as isize;
        self.match_idx = ((self.match_idx as isize + step).rem_euclid(n)) as usize;
        self.goto = Some(self.matches[self.match_idx].page);
    }

    fn pages(&self) -> usize {
        self.cur.as_ref().map(|c| c.layout.pages.len()).unwrap_or(0)
    }

    fn keys(&mut self, ctx: &egui::Context, avail_w: f32) {
        let typing = ctx.memory(|m| m.focused().is_some());
        let (open, find, f3, shift, zin, zout, zfit, pgup, pgdn, home, end) = ctx.input(|i| {
            use egui::Key;
            let cmd = |k| suite_ui::shortcut(i, true, false, k) || suite_ui::shortcut(i, true, true, k);
            (
                cmd(Key::O),
                cmd(Key::F),
                i.key_pressed(Key::F3),
                suite_ui::shortcut(i, false, true, Key::F3),
                cmd(Key::Plus) || cmd(Key::Equals),
                cmd(Key::Minus),
                cmd(Key::Num0),
                !typing && i.key_pressed(egui::Key::PageUp),
                !typing && i.key_pressed(egui::Key::PageDown),
                !typing && i.key_pressed(egui::Key::Home),
                !typing && i.key_pressed(egui::Key::End),
            )
        });
        if open {
            self.pick_open();
        }
        if find {
            self.focus_search = true;
        }
        if f3 {
            self.next_match(if shift { -1 } else { 1 });
        }
        if self.settings.text_view || self.cur.is_none() {
            return;
        }
        let cur_zoom = if self.settings.fit_width { self.scale(avail_w) * 72.0 / 96.0 } else { self.settings.zoom };
        if zin {
            self.set_zoom(cur_zoom * 1.2, avail_w);
        }
        if zout {
            self.set_zoom(cur_zoom / 1.2, avail_w);
        }
        if zfit {
            self.settings.fit_width = true;
            self.goto = Some(self.page);
        }
        let last = self.pages().saturating_sub(1);
        if pgup {
            self.goto = Some(self.page.saturating_sub(1));
        }
        if pgdn {
            self.goto = Some((self.page + 1).min(last));
        }
        if home {
            self.goto = Some(0);
        }
        if end {
            self.goto = Some(last);
        }
    }

    fn pick_open(&mut self) {
        if let Some(p) = dialog::pick_file(&[("한글 문서", EXTS)]) {
            self.open(p);
        }
    }

    fn stem(&self) -> String {
        self.cur.as_ref().and_then(|c| c.path.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "문서".into())
    }

    fn start_job(&mut self, label: &str, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        self.job = Some((label.to_string(), rx));
    }

    fn export_pdf(&mut self) {
        let Some(cur) = &self.cur else { return };
        let Some(out) = dialog::save_file(&format!("{}.pdf", self.stem()), &[("PDF", &["pdf"])]) else { return };
        let bytes = export::pdf_bytes(cur);
        self.start_job("PDF 저장 중", move || {
            let bytes = bytes.map_err(|e| format!("PDF 만들기 실패: {e:#}"))?;
            suite_core::fsutil::atomic_write(&out, &bytes).map_err(|e| format!("저장 실패: {e:#}"))?;
            suite_ui::reveal(&out);
            Ok(format!("저장: {}", out.display()))
        });
    }

    fn export_txt(&mut self) {
        let Some(cur) = &self.cur else { return };
        let Some(out) = dialog::save_file(&format!("{}.txt", self.stem()), &[("텍스트", &["txt"])]) else { return };
        match export::save_txt(&cur.text, &out) {
            Ok(()) => self.toast.show_text(format!("저장: {}", out.display())),
            Err(e) => self.toast.show_text(format!("저장 실패: {e:#}")),
        }
    }

    fn export_png(&mut self, ctx: &egui::Context) {
        if let Err(e) = export::engine() {
            let r = suite_core::handoff::launch("hub", &["engine".into(), "install".into(), "pdfium".into(), "--gui".into()]);
            self.toast.show(ctx, match r {
                Ok(()) => format!("{e:#} — 허브에서 설치한 뒤 다시 시도하세요."),
                Err(_) => format!("{e:#}"),
            });
            return;
        }
        if self.cur.is_none() {
            return;
        }
        let Some(dir) = dialog::pick_folder() else { return };
        let dpi = self.settings.png_dpi;
        // 배치 결과를 다른 스레드로 넘기기 위해 다시 읽지 않고 필요한 부분만 복제
        let cur = self.cur.as_ref().map(|c| Loaded { path: c.path.clone(), doc: c.doc.clone(), layout: c.layout.clone(), text: String::new() });
        self.start_job("PNG 저장 중", move || {
            let cur = cur.ok_or("문서 없음")?;
            let files = export::save_pngs(&cur, &dir, dpi).map_err(|e| format!("PNG 저장 실패: {e:#}"))?;
            if let Some(f) = files.first() {
                suite_ui::reveal(f);
            }
            Ok(format!("{}쪽을 PNG로 저장 ({dpi} DPI)", files.len()))
        });
    }

    fn send_to_pdf_tool(&mut self, ctx: &egui::Context) {
        let Some(cur) = &self.cur else { return };
        let dir = suite_core::paths::SuitePaths::get().local_dir().join("hwp");
        let out = dir.join(format!("{}.pdf", self.stem()));
        let r = std::fs::create_dir_all(&dir)
            .map_err(anyhow::Error::from)
            .and_then(|_| export::save_pdf(cur, &out))
            .and_then(|_| suite_core::handoff::send_files("pdf", ID, std::slice::from_ref(&out)));
        self.toast.show(ctx, match r {
            Ok(()) => "PDF 도구로 보냈습니다".to_string(),
            Err(e) => format!("보내기 실패: {e:#}"),
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, avail_w: f32) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("📂 열기").on_hover_text("Ctrl+O").clicked() {
                    self.pick_open();
                }
                ui.separator();
                let has = self.cur.is_some();
                ui.add_enabled_ui(has, |ui| {
                    ui.selectable_value(&mut self.settings.text_view, false, "쪽 보기");
                    ui.selectable_value(&mut self.settings.text_view, true, "텍스트");
                    ui.separator();
                    if !self.settings.text_view {
                        let n = self.pages();
                        if ui.small_button("◀").clicked() {
                            self.goto = Some(self.page.saturating_sub(1));
                        }
                        let mut p = self.page + 1;
                        let r = ui.add(egui::DragValue::new(&mut p).range(1..=n.max(1)).speed(0.1));
                        if r.changed() {
                            self.goto = Some(p.saturating_sub(1));
                        }
                        ui.label(format!("/ {n}"));
                        if ui.small_button("▶").clicked() {
                            self.goto = Some((self.page + 1).min(n.saturating_sub(1)));
                        }
                        ui.separator();
                        let z = if self.settings.fit_width { self.scale(avail_w) * 72.0 / 96.0 } else { self.settings.zoom };
                        if ui.small_button("－").on_hover_text("Ctrl+-").clicked() {
                            self.set_zoom(z / 1.2, avail_w);
                        }
                        ui.label(format!("{:.0}%", z * 100.0));
                        if ui.small_button("＋").on_hover_text("Ctrl++").clicked() {
                            self.set_zoom(z * 1.2, avail_w);
                        }
                        if ui.selectable_label(self.settings.fit_width, "폭 맞춤").on_hover_text("Ctrl+0").clicked() {
                            self.settings.fit_width = !self.settings.fit_width;
                            if !self.settings.fit_width {
                                self.settings.zoom = z;
                            }
                            self.goto = Some(self.page);
                        }
                    } else {
                        ui.label("글자");
                        ui.add(egui::DragValue::new(&mut self.settings.text_size).range(10.0..=32.0).speed(0.2));
                    }
                    ui.separator();
                    let r = ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("찾기 (Ctrl+F)").desired_width(140.0));
                    if self.focus_search {
                        r.request_focus();
                        self.focus_search = false;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let back = ui.input(|i| i.modifiers.shift);
                        self.next_match(if back { -1 } else { 1 });
                        r.request_focus();
                    }
                    if !self.searched.is_empty() && self.searched == self.search {
                        if self.matches.is_empty() {
                            ui.weak("없음");
                        } else {
                            if ui.small_button("▲").clicked() {
                                self.next_match(-1);
                            }
                            ui.label(format!("{}/{}", self.match_idx + 1, self.matches.len()));
                            if ui.small_button("▼").on_hover_text("F3").clicked() {
                                self.next_match(1);
                            }
                        }
                    }
                    ui.separator();
                    if ui.button("📋 전체 복사").on_hover_text("문서의 모든 글자를 클립보드로").clicked() {
                        if let Some(c) = &self.cur {
                            ctx.copy_text(c.text.clone());
                            self.toast.show(&ctx, format!("{}자를 복사했습니다", c.text.chars().count()));
                        }
                    }
                    ui.menu_button("💾 내보내기", |ui| {
                        if ui.button("PDF로 저장…").clicked() {
                            ui.close();
                            self.export_pdf();
                        }
                        if ui.button("PNG 이미지로 저장(쪽마다)…").clicked() {
                            ui.close();
                            self.export_png(&ctx);
                        }
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.weak("해상도");
                            for d in [96u32, 150, 300] {
                                ui.selectable_value(&mut self.settings.png_dpi, d, format!("{d}"));
                            }
                        });
                        if ui.button("텍스트로 저장…").clicked() {
                            ui.close();
                            self.export_txt();
                        }
                        ui.separator();
                        if ui.button("PDF 도구에서 열기").on_hover_text("PDF로 바꿔 PDF 도구로 넘깁니다(주석·서명 등)").clicked() {
                            ui.close();
                            self.send_to_pdf_tool(&ctx);
                        }
                    });
                });
                if let Some((label, _)) = &self.job {
                    ui.spinner();
                    ui.label(label);
                }
            });
        });
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        let Some(cur) = &self.cur else { return };
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(cur.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                ui.weak(format!("{} · {}쪽 · {}자", cur.doc.kind, cur.layout.pages.len(), cur.text.chars().count()));
                if !cur.doc.warnings.is_empty() {
                    ui.colored_label(Color32::from_rgb(220, 170, 60), format!("⚠ 일부 내용 생략 {}건", cur.doc.warnings.len()))
                        .on_hover_text(cur.doc.warnings.join("\n"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak("보기 전용 · 한글과 줄 바꿈 위치가 다를 수 있음");
                });
            });
        });
    }

    fn empty(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            if let Some((path, _)) = &self.loading {
                ui.spinner();
                ui.label(format!("여는 중… {}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                return;
            }
            if let Some(e) = &self.error {
                ui.colored_label(Color32::from_rgb(230, 110, 100), format!("열 수 없습니다\n{e}"));
                ui.add_space(12.0);
            }
            ui.heading("한글 문서(HWP·HWPX)를 끌어다 놓거나");
            ui.add_space(8.0);
            if ui.button("📂 파일 열기").clicked() {
                self.pick_open();
            }
        });
    }

    fn page_view(&mut self, ui: &mut egui::Ui) {
        let s = self.scale(ui.available_width());
        let Some(cur) = &self.cur else { return };
        let n = cur.layout.pages.len();
        let (pw, ph) = (cur.layout.width * s, cur.layout.height * s);
        let stride = ph + GAP;
        let total = vec2((pw + 2.0 * GAP).max(ui.available_width()), n as f32 * stride + GAP);
        let mut area = egui::ScrollArea::both().auto_shrink(false);
        if let Some(p) = self.goto.take() {
            let mut y = p as f32 * stride;
            // 찾은 글자가 보이도록
            if let Some(m) = self.matches.get(self.match_idx).filter(|m| m.page == p && self.searched == self.search) {
                y += (m.rect[1] * s - 120.0).max(0.0);
            }
            area = area.vertical_scroll_offset(y);
        }
        let fix = self.size_fix;
        let bold_font = self.bold_font;
        let textures = &mut self.textures;
        let current_match = self.matches.get(self.match_idx).map(|m| (m.page, m.rect));
        let matches = &self.matches;
        let mut page_now = self.page;
        area.show_viewport(ui, |ui, vp| {
            let (rect, _) = ui.allocate_exact_size(total, egui::Sense::hover());
            let x0 = rect.min.x + ((rect.width() - pw) / 2.0).max(GAP);
            page_now = (((vp.min.y + vp.height() * 0.3) - GAP) / stride).floor().clamp(0.0, (n.max(1) - 1) as f32) as usize;
            let first = ((vp.min.y - GAP) / stride).floor().max(0.0) as usize;
            let last = ((vp.max.y / stride).ceil() as usize + 1).min(n);
            for i in first..last {
                let top = rect.min.y + GAP + i as f32 * stride;
                let pr = Rect::from_min_size(pos2(x0, top), vec2(pw, ph));
                let painter = ui.painter();
                painter.rect_filled(pr.translate(vec2(3.0, 3.0)), 0.0, Color32::from_black_alpha(70));
                painter.rect_filled(pr, 0.0, Color32::WHITE);
                let painter = painter.with_clip_rect(pr.intersect(ui.clip_rect()));
                for m in matches.iter().filter(|m| m.page == i) {
                    let is_cur = current_match.is_some_and(|(p, r)| p == i && r == m.rect);
                    let r = Rect::from_min_size(pr.min + vec2(m.rect[0], m.rect[1]) * s, vec2(m.rect[2], m.rect[3]) * s);
                    painter.rect_filled(r, 1.0, if is_cur { Color32::from_rgb(255, 150, 50) } else { Color32::from_rgb(255, 235, 110) });
                }
                paint_page(&painter, ui.ctx(), &cur.layout.pages[i], &cur.doc, pr.min, s, fix, bold_font, textures);
            }
            // 화면에서 벗어난 쪽의 그림은 내린다. 그대로 두면 그림이 많은 문서를 넘기는 동안
            // 장당 최대 16MB짜리 텍스처가 문서 끝까지 계속 쌓인다.
            if textures.len() > 24 {
                let visible: std::collections::HashSet<usize> = (first..last)
                    .flat_map(|i| &cur.layout.pages[i].items)
                    .filter_map(|it| match it {
                        Item::Image { index, .. } => Some(*index),
                        _ => None,
                    })
                    .collect();
                textures.retain(|i, _| visible.contains(i));
            }
        });
        self.page = page_now;
    }

    fn text_view(&mut self, ui: &mut egui::Ui) {
        let Some(cur) = &self.cur else { return };
        let size = self.settings.text_size;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let w = ui.available_width().min(900.0);
            ui.horizontal(|ui| {
                ui.add_space(((ui.available_width() - w) / 2.0).max(8.0));
                let mut text = cur.text.as_str();
                ui.add(egui::TextEdit::multiline(&mut text).font(FontId::proportional(size)).desired_width(w).frame(egui::Frame::NONE));
            });
        });
    }
}

fn c32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

#[allow(clippy::too_many_arguments)]
fn paint_page(painter: &egui::Painter, ctx: &egui::Context, page: &Page, doc: &crate::model::Document, origin: egui::Pos2, s: f32, fix: f32, bold_font: bool, textures: &mut HashMap<usize, Option<egui::TextureHandle>>) {
    let at = |x: f32, y: f32| origin + vec2(x, y) * s;
    for it in &page.items {
        match it {
            Item::Fill { x, y, w, h, color } => {
                painter.rect_filled(Rect::from_min_size(at(*x, *y), vec2(*w, *h) * s), 0.0, c32(*color));
            }
            Item::Line { x1, y1, x2, y2, width, color } => {
                painter.line_segment([at(*x1, *y1), at(*x2, *y2)], Stroke::new((width * s).max(0.8), c32(*color)));
            }
            Item::Text { x, y, size, bold, color, text, .. } => {
                let px = size * s;
                if px < 2.0 {
                    continue;
                }
                let family = if *bold && bold_font { "doc-bold" } else { "doc" };
                let galley = painter.layout_no_wrap(text.clone(), FontId::new(px * fix, FontFamily::Name(family.into())), c32(*color));
                let base = galley.rows.first().map(|r| r.pos.y + r.glyphs.first().map(|g| g.pos.y).unwrap_or(r.height() * 0.8)).unwrap_or(0.0);
                let p = at(*x, *y) - vec2(0.0, base);
                if *bold && !bold_font {
                    painter.galley(p + vec2((px * 0.03).max(0.5), 0.0), galley.clone(), c32(*color));
                }
                painter.galley(p, galley, c32(*color));
            }
            Item::Image { x, y, w, h, index } => {
                let r = Rect::from_min_size(at(*x, *y), vec2(*w, *h) * s);
                let tex = textures.entry(*index).or_insert_with(|| {
                    let data = doc.images.get(*index)?;
                    let img = image::load_from_memory(&data.bytes).ok()?;
                    let img = if img.width().max(img.height()) > 2048 { img.thumbnail(2048, 2048) } else { img };
                    let rgba = img.to_rgba8();
                    Some(suite_ui::texture_from_rgba(ctx, &format!("hwp-img-{index}"), rgba.width(), rgba.height(), rgba.as_raw()))
                });
                match tex {
                    Some(t) => {
                        painter.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    None => {
                        painter.rect(r, 0.0, Color32::from_gray(235), Stroke::new(1.0, Color32::from_gray(170)), egui::StrokeKind::Inside);
                        painter.text(r.center(), egui::Align2::CENTER_CENTER, "그림", FontId::proportional((12.0 * s).clamp(8.0, 18.0)), Color32::GRAY);
                    }
                }
            }
        }
    }
}

trait ToastText {
    fn show_text(&mut self, text: String);
}

impl ToastText for Toast {
    fn show_text(&mut self, text: String) {
        PENDING.with(|p| p.borrow_mut().push(text));
    }
}

thread_local! {
    static PENDING: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl suite_ui::eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(msg) = PENDING.with(|p| p.borrow_mut().pop()) {
            self.toast.show(&ctx, msg);
        }
        self.calibrate(&ctx);
        self.poll(&ctx);
        if let Some(f) = suite_ui::dropped_files(&ctx).into_iter().find(|f| EXTS.contains(&suite_core::fsutil::ext_lower(f).as_str())) {
            self.open(f);
        }
        let avail_w = ui.available_width();
        self.keys(&ctx, avail_w);
        let title = match &self.cur {
            Some(c) => format!("{} — LiteSuite 한글 뷰어", c.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            None => "LiteSuite 한글 뷰어".into(),
        };
        suite_ui::set_title(&ctx, &title);

        self.toolbar(ui, avail_w);
        self.status(ui);
        let bg = if self.settings.text_view && self.cur.is_some() { ctx.global_style().visuals.panel_fill } else { Color32::from_gray(70) };
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| {
            if self.cur.is_none() || self.loading.is_some() && self.cur.is_none() {
                self.empty(ui);
            } else if self.settings.text_view {
                self.text_view(ui);
            } else {
                self.page_view(ui);
            }
            if self.loading.is_some() && self.cur.is_some() {
                ui.ctx().request_repaint();
            }
        });
        suite_ui::drop_overlay(&ctx, "놓으면 이 문서를 엽니다 (HWP·HWPX)");
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        let _ = settings::save(ID, &self.settings);
    }
}
