//! 메모에 무언가를 넣거나 치우는 일: 그림(파일·붙여 넣기·끌어 놓기), 스케치, 날짜, 계산기, 휴지통, 첨부 정리.

use crate::{Memo, SCRATCH};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use suite_core::{fsutil, textdoc::Doc, SuitePaths};
use suite_note::editor::Prefix;
use suite_note::grab::{self, Offer, Pixels, Plan};
use suite_note::{attach, calc, scan};
use suite_ui::{dialog, egui};

/// 뒤에서 내려받은 그림 한 장.
pub(crate) struct Fetched {
    /// 내려받기를 시작할 때 열려 있던 메모(그 메모의 첨부 폴더에 저장했다)
    note: PathBuf,
    url: String,
    source: Option<String>,
    saved: Result<PathBuf>,
}

impl Memo {
    // ───────────────────────── 넣기 ─────────────────────────

    /// 창의 끌어 놓기를 직접 받도록 단다(Windows). 브라우저에서 끌어 온 그림과 그 출처를 받으려면 필요하다.
    /// 다른 운영체제에서는 창 라이브러리가 주는 파일 끌어 놓기만 쓴다.
    pub(crate) fn watch_drops(&mut self, frame: &suite_ui::eframe::Frame) {
        #[cfg(windows)]
        if !std::mem::replace(&mut self.drops_tried, true) {
            let ctx = self.ctx.clone();
            self.drops = grab::Drops::install(frame, move || ctx.request_repaint());
        }
        #[cfg(not(windows))]
        let _ = frame;
    }

    /// 받을 수 있는 것을 창 위로 끌고 있는 중인가(안내 문구를 띄운다).
    pub(crate) fn drag_hovering(&self, ctx: &egui::Context) -> bool {
        #[cfg(windows)]
        if self.drops.as_ref().is_some_and(|d| d.hovering()) {
            return true;
        }
        suite_ui::is_hovering_files(ctx)
    }

    /// 끌어다 놓은 것: 메모 파일은 열고, 그림은(출처를 알면 출처와 함께) 이 메모에 넣는다.
    pub(crate) fn take_dropped(&mut self, ctx: &egui::Context) {
        let mut offers = vec![];
        let files = suite_ui::dropped_files(ctx);
        if !files.is_empty() {
            offers.push(Offer { files, ..Default::default() });
        }
        #[cfg(windows)]
        if let Some(drops) = &self.drops {
            offers.extend(drops.take());
        }
        for offer in offers {
            self.take_offer(offer);
        }
    }

    /// 끌어 놓은 것 한 덩어리를 메모에 넣는다.
    fn take_offer(&mut self, offer: Offer) {
        match offer.plan() {
            Plan::Files { files, source } => self.take_files(files, source),
            Plan::Bytes { bytes, source } => match attach::save_image_bytes(&self.doc.path, "그림", &bytes) {
                Ok(file) => self.insert_picture(&file, "그림", source.as_deref()),
                Err(e) => self.notify(format!("그림을 넣지 못했습니다: {e:#}")),
            },
            Plan::Pixels { pixels, source } => self.insert_pixels(&pixels, source.as_deref()),
            Plan::Download { url, source } => self.download(url, source),
            Plan::Text(text) => self.insert_text(&text),
            Plan::Nothing => self.notify("넣을 수 있는 것이 없습니다 — 그림, 글, 메모 파일(.md·.txt)을 받습니다"),
        }
    }

    /// 파일들: 메모는 열고, 그림은 이 메모에 넣는다.
    fn take_files(&mut self, files: Vec<PathBuf>, source: Option<String>) {
        let (mut pictures, mut sounds, mut others) = (vec![], vec![], 0);
        for f in files {
            match fsutil::ext_lower(&f).as_str() {
                "md" | "txt" => self.switch_to(&f),
                e if scan::IMAGE_EXTS.contains(&e) => pictures.push(f),
                e if scan::AUDIO_EXTS.contains(&e) => sounds.push(f),
                _ => others += 1,
            }
        }
        self.insert_image_files(&pictures, source.as_deref());
        self.insert_audio_files(&sounds);
        if others > 0 {
            self.notify(format!("메모(.md·.txt), 그림(PNG·JPG·GIF·WebP·BMP), 소리 파일만 받습니다 — {others}개는 건너뛰었습니다"));
        }
    }

    /// 주소만 받은 그림을 뒤에서 내려받는다. 다 받으면 [`Memo::take_fetched`]가 메모에 넣는다.
    fn download(&mut self, url: String, source: Option<String>) {
        let (tx, ctx, note) = (self.fetched.0.clone(), self.ctx.clone(), self.doc.path.clone());
        self.notify("그림을 내려받는 중…");
        std::thread::spawn(move || {
            let saved = grab::fetch(&url).and_then(|bytes| attach::save_image_bytes(&note, "그림", &bytes));
            let _ = tx.send(Fetched { note, url, source, saved });
            ctx.request_repaint();
        });
    }

    /// 내려받기가 끝난 그림을 메모에 넣는다.
    pub(crate) fn take_fetched(&mut self) {
        while let Ok(f) = self.fetched.1.try_recv() {
            match f.saved {
                // 그사이 다른 폴더의 메모를 열었으면 링크가 맞지 않으므로 넣지 않는다
                Ok(file) if attach::dir_of(&f.note) == attach::dir_of(&self.doc.path) => self.insert_picture(&file, "그림", f.source.as_deref()),
                Ok(file) => self.notify(format!("그림은 받았지만 그사이 다른 폴더의 메모를 열어서 넣지 못했습니다 — {}", file.display())),
                Err(e) => {
                    // 그림 대신 주소라도 남긴다
                    self.insert_text(&f.url);
                    self.notify(format!("그림을 받지 못해 주소만 적었습니다 — {e:#}"));
                }
            }
        }
    }

    /// 붙여 넣은 그림(Ctrl+V). 브라우저에서 "이미지 복사"를 한 것이면 출처도 같이 적는다.
    pub(crate) fn take_pasted(&mut self, ctx: &egui::Context) {
        // 다른 글상자(찾기·제목·계산기)에서 붙여 넣은 것이면 메모에 넣지 않는다
        if ctx.memory(|m| m.focused()).is_some_and(|id| id != Self::editor_id()) {
            return;
        }
        let (mut images, mut texts) = (vec![], vec![]);
        ctx.input(|i| {
            for e in &i.events {
                match e {
                    egui::Event::PasteImage(img) => images.push(img.clone()),
                    egui::Event::Paste(text) => texts.push(text.clone()),
                    _ => {}
                }
            }
        });
        // 클립보드에 글 없이 그림만 있을 때(화면 캡처, 브라우저의 "이미지 복사")
        if !images.is_empty() {
            let source = grab::clipboard_source();
            for img in images {
                let [width, height] = img.resolution();
                let rgba = img.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
                self.insert_pixels(&Pixels { width: width as u32, height: height as u32, rgba }, source.as_deref());
            }
            return;
        }
        // 그림 주소를 글로도 같이 싣는 브라우저가 있다. 그때는 주소 글 대신 그림을 넣는다
        if let [text] = texts.as_slice() {
            if let Some((pixels, source)) = grab::clipboard_picture(text) {
                ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Paste(_))));
                self.insert_pixels(&pixels, source.as_deref());
            }
        }
    }

    /// 그림 파일을 골라 넣는다.
    pub(crate) fn pick_images(&mut self) {
        let files = dialog::pick_files(&[("그림", scan::IMAGE_EXTS)]);
        self.insert_image_files(&files, None);
    }

    /// 그림 파일들을 첨부 폴더로 복사해 커서 자리에 차례로 넣는다.
    /// 출처를 같이 받지 못했으면 파일에 적힌 것(내려받은 파일의 꼬리표)을 찾아 적는다.
    fn insert_image_files(&mut self, files: &[PathBuf], source: Option<&str>) {
        let mut failed = vec![];
        for f in files {
            match attach::import_image_file(&self.doc.path, f) {
                Ok(saved) => {
                    let source = source.map(str::to_string).or_else(|| attach::file_source(f));
                    self.insert_picture(&saved, "그림", source.as_deref());
                }
                Err(e) => failed.push(format!("{}: {e:#}", f.file_name().unwrap_or_default().to_string_lossy())),
            }
        }
        if let Some(first) = failed.first() {
            self.notify(if failed.len() == 1 { format!("넣지 못했습니다 — {first}") } else { format!("{}개를 넣지 못했습니다 — {first}", failed.len()) });
        }
    }

    /// 화소로 받은 그림을 PNG로 저장해 넣는다.
    fn insert_pixels(&mut self, pixels: &Pixels, source: Option<&str>) {
        match attach::save_rgba(&self.doc.path, "그림", pixels.width, pixels.height, &pixels.rgba) {
            Ok(file) => self.insert_picture(&file, "그림", source),
            Err(e) => self.notify(format!("그림을 넣지 못했습니다: {e:#}")),
        }
    }

    /// 첨부 폴더에 있는 그림을 커서 자리에 넣는다.
    fn insert_picture(&mut self, file: &Path, alt: &str, source: Option<&str>) {
        let block = attach::image_markdown(&attach::link_target(&self.doc.path, file), alt, source);
        self.editor.insert_block(&self.ctx, Self::editor_id(), &mut self.doc.text, &block);
        self.touched();
        self.focus_editor = true;
    }

    /// 오늘 날짜와 지금 시각을 커서 자리에 적는다.
    pub(crate) fn insert_date(&mut self) {
        let text = format!("{} ", date_stamp(chrono::Local::now().naive_local()));
        self.editor.insert(&self.ctx, Self::editor_id(), &mut self.doc.text, &text);
        self.touched();
        self.focus_editor = true;
    }

    /// 커서 자리에 글을 넣는다(계산기의 "메모에 넣기").
    pub(crate) fn insert_text(&mut self, text: &str) {
        self.editor.insert(&self.ctx, Self::editor_id(), &mut self.doc.text, text);
        self.touched();
        self.focus_editor = true;
    }

    /// 커서가 있는(또는 고른) 줄들에 체크 상자·목록 표시·제목 표시를 붙이거나 뗀다.
    pub(crate) fn toggle_prefix(&mut self, prefix: Prefix) {
        self.editor.toggle_prefix(&self.ctx, Self::editor_id(), &mut self.doc.text, prefix);
        self.touched();
        self.focus_editor = true;
    }

    /// 그림을 크게 본다: 이미지 뷰어가 있으면 그것으로, 없으면 기본 프로그램으로.
    pub(crate) fn open_image(&mut self, file: &Path) {
        if suite_core::handoff::send_files("view", "memo", &[file.to_path_buf()]).is_err() {
            suite_ui::open_default(file);
        }
    }

    // ───────────────────────── 스케치 ─────────────────────────

    pub(crate) fn sketch_window(&mut self, ctx: &egui::Context) {
        if !self.sketch_open {
            return;
        }
        let mut open = true;
        let mut insert = false;
        let center = ctx.content_rect().center();
        egui::Window::new("스케치").collapsible(false).resizable(true).default_size([744.0, 610.0]).min_size([360.0, 300.0]).pivot(egui::Align2::CENTER_CENTER).default_pos(center).open(&mut open).show(ctx, |ui| {
            let empty = self.sketch.is_empty();
            // 아래 단추 줄의 자리를 남기고 그 위에 종이를 둔다
            let paper = egui::vec2(ui.available_width(), (ui.available_height() - 38.0).max(120.0));
            ui.allocate_ui_with_layout(paper, egui::Layout::top_down(egui::Align::Min), |ui| self.sketch.ui(ui));
            ui.horizontal(|ui| {
                insert = ui.add_enabled(!empty, egui::Button::new("메모에 넣기")).clicked();
                ui.weak(if empty { "마우스나 펜으로 그리세요" } else { "창을 닫아도 그린 것은 남아 있습니다" });
            });
        });
        if insert {
            let (w, h, rgba) = self.sketch.render();
            match attach::save_rgba(&self.doc.path, "스케치", w, h, &rgba) {
                Ok(file) => {
                    self.insert_picture(&file, "스케치", None);
                    self.sketch = Default::default();
                    open = false;
                }
                Err(e) => self.notify(format!("스케치를 넣지 못했습니다: {e:#}")),
            }
        }
        self.sketch_open = open;
    }

    // ───────────────────────── 치우기 ─────────────────────────

    /// 이 메모와 첨부 폴더를 함께 쓸 수 있는 메모들: 워크스페이스의 메모와 같은 폴더의 메모.
    fn neighbours(&self) -> Vec<PathBuf> {
        let mut all = self.notes.clone();
        if let Some(dir) = self.doc.path.parent() {
            for p in fsutil::list_files_with_ext(dir, &["md", "txt"]) {
                if !all.contains(&p) {
                    all.push(p);
                }
            }
        }
        all
    }

    /// 이 메모를 휴지통으로 보낸다. 이 메모만 쓰던 그림·첨부도 함께 보낸다.
    pub(crate) fn trash_note(&mut self) {
        if self.deck.recording.as_ref().is_some_and(|r| r.note == self.doc.path) {
            self.stop_recording();
        }
        self.deck.stop_playing();
        if self.doc.dirty() {
            let _ = self.doc.save();
        }
        let trash = SuitePaths::get().trash_dir().join("memo");
        let attachments = attach::exclusive(&self.doc.path, &self.doc.text, &self.neighbours());
        if let Err(e) = move_into(&self.doc.path, &trash) {
            self.notify(format!("휴지통으로 보내지 못했습니다: {e:#}"));
            return;
        }
        let moved = attachments.iter().filter(|f| move_into(f, &trash.join(attach::DIR)).is_ok()).count();
        let scratch = self.workspace.join(SCRATCH);
        if !scratch.exists() {
            let _ = std::fs::write(&scratch, "");
        }
        match Doc::open(&scratch) {
            Ok(d) => self.show_doc(d),
            Err(e) => self.notify(format!("{e:#}")),
        }
        self.refresh_list();
        self.notify(if moved > 0 { format!("휴지통으로 보냈습니다 (그림·첨부 {moved}개 포함)") } else { "휴지통으로 보냈습니다".to_string() });
    }

    /// 어느 메모에도 나오지 않는 첨부 파일을 찾는다(그림 줄을 지운 뒤 남은 파일).
    pub(crate) fn find_orphans(&mut self) {
        let mut files = attach::orphans(&attach::dir_of(&self.doc.path), &self.neighbours());
        // 아직 저장하지 않은 글에 나오는 것도 쓰는 중이다
        files.retain(|f| !f.file_name().is_some_and(|n| self.doc.text.contains(n.to_string_lossy().as_ref())));
        if files.is_empty() {
            self.notify("쓰지 않는 첨부 파일이 없습니다");
        } else {
            self.cleanup = Some(files);
        }
    }

    pub(crate) fn cleanup_window(&mut self, ctx: &egui::Context) {
        let Some(files) = &self.cleanup else { return };
        let (mut open, mut go, mut keep) = (true, false, false);
        egui::Window::new("쓰지 않는 첨부 파일").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).open(&mut open).show(ctx, |ui| {
            let bytes: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
            ui.label(format!("어느 메모에도 나오지 않는 파일이 {}개 있습니다 ({}).", files.len(), fsutil::human_size(bytes)));
            egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                for f in files {
                    ui.weak(f.file_name().unwrap_or_default().to_string_lossy());
                }
            });
            ui.weak("LiteSuite 휴지통으로 옮깁니다. 허브의 저장 공간 화면에서 되찾거나 비울 수 있습니다.");
            ui.horizontal(|ui| {
                go = ui.button("휴지통으로 보내기").clicked();
                keep = ui.button("그대로 두기").clicked();
            });
        });
        if go {
            let trash = SuitePaths::get().trash_dir().join("memo").join(attach::DIR);
            let files = self.cleanup.take().unwrap_or_default();
            let moved = files.iter().filter(|f| move_into(f, &trash).is_ok()).count();
            self.notify(if moved == files.len() { format!("첨부 파일 {moved}개를 휴지통으로 보냈습니다") } else { format!("{}개 중 {moved}개만 옮겼습니다", files.len()) });
        } else if keep || !open {
            self.cleanup = None;
        }
    }
}

/// `2026-12-13 (일) 14:05`
fn date_stamp(now: chrono::NaiveDateTime) -> String {
    use chrono::Datelike;
    let day = ["월", "화", "수", "목", "금", "토", "일"][now.weekday().num_days_from_monday() as usize];
    format!("{} ({day}) {}", now.format("%Y-%m-%d"), now.format("%H:%M"))
}

/// 파일을 `dir` 폴더로 옮긴다(같은 이름이 있으면 번호를 붙인다). 다른 드라이브면 복사한 뒤 지운다.
fn move_into(file: &Path, dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("폴더를 만들지 못했습니다: {}", dir.display()))?;
    let dst = fsutil::unique_path(&dir.join(file.file_name().context("파일 이름이 없습니다")?));
    if std::fs::rename(file, &dst).is_err() {
        std::fs::copy(file, &dst).with_context(|| format!("옮기지 못했습니다: {}", file.display()))?;
        std::fs::remove_file(file)?;
    }
    Ok(dst)
}

// ───────────────────────── 계산기 ─────────────────────────

/// 옆 패널의 계산기. 식을 글로 적어 계산하고(메모 속 계산과 같은 문법), 한 것들을 아래에 쌓아 둔다.
#[derive(Default)]
pub(crate) struct Calculator {
    input: String,
    /// (식, 답). 새것이 뒤
    history: Vec<(String, String)>,
    /// 다음에 그릴 때 입력 칸으로 초점을 옮긴다
    pub(crate) focus: bool,
}

const KEYS: [[&str; 4]; 5] = [["C", "(", ")", "⌫"], ["7", "8", "9", "÷"], ["4", "5", "6", "×"], ["1", "2", "3", "−"], ["0", ".", "%", "+"]];
const HISTORY_MAX: usize = 50;

impl Calculator {
    /// 식의 값. 수 하나만 적은 것도 값으로 친다.
    fn value(input: &str) -> Option<f64> {
        let input = input.trim().trim_end_matches('=').trim();
        if input.is_empty() {
            return None;
        }
        calc::eval(input).or_else(|| calc::eval(&format!("({input})")))
    }

    fn press(&mut self, key: &str) {
        match key {
            "C" => self.input.clear(),
            "⌫" => {
                self.input.pop();
            }
            "=" => self.equals(),
            k => self.input.push_str(k),
        }
    }

    /// 답을 내고 기록에 쌓는다. 답이 입력 칸에 남아 이어서 계산할 수 있다.
    fn equals(&mut self) {
        let expr = self.input.trim().trim_end_matches('=').trim().to_string();
        let Some(v) = Self::value(&expr) else { return };
        let answer = calc::format(v);
        if expr != answer {
            self.history.push((expr, answer.clone()));
            if self.history.len() > HISTORY_MAX {
                self.history.remove(0);
            }
        }
        self.input = answer;
    }

    /// 계산기를 그린다. 메모에 넣을 글이 생기면 돌려준다.
    pub(crate) fn ui(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let mut to_note = None;
        let field = ui.add(egui::TextEdit::singleline(&mut self.input).hint_text("예: 1200*3 + 4500").desired_width(f32::INFINITY).font(egui::FontId::monospace(16.0)));
        if std::mem::take(&mut self.focus) {
            field.request_focus();
        }
        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.equals();
            field.request_focus();
        }
        // 치는 동안 답을 미리 보여 준다
        let live = Self::value(&self.input);
        ui.horizontal(|ui| {
            match live {
                Some(v) => ui.label(egui::RichText::new(format!("= {}", calc::format(v))).size(19.0).strong()),
                None if self.input.trim().is_empty() => ui.label(egui::RichText::new("=").size(19.0).weak()),
                None => ui.label(egui::RichText::new("= ?").size(19.0).weak()).on_hover_text("아직 계산할 수 없는 식입니다"),
            };
        });

        let gap = 4.0;
        let key_width = ((ui.available_width() - gap * 3.0) / 4.0).floor().max(24.0);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
            for row in KEYS {
                ui.horizontal(|ui| {
                    for key in row {
                        let label = egui::RichText::new(key).size(16.0);
                        if ui.add_sized([key_width, 32.0], egui::Button::new(label)).clicked() {
                            self.press(key);
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                let wide = key_width * 2.0 + gap;
                if ui.add_sized([wide, 32.0], egui::Button::new(egui::RichText::new("=").size(16.0).strong())).clicked() {
                    self.equals();
                }
                let ready = live.is_some();
                if ui.add_enabled(ready, egui::Button::new("메모에 넣기").min_size(egui::vec2(wide, 32.0))).on_hover_text("식과 답을 메모의 커서 자리에 적습니다").clicked() {
                    if let Some(v) = live {
                        let expr = self.input.trim().trim_end_matches('=').trim();
                        let answer = calc::format(v);
                        to_note = Some(if expr == answer { answer } else { format!("{expr} = {answer}") });
                    }
                }
            });
        });

        ui.separator();
        ui.horizontal(|ui| {
            ui.weak("계산한 것");
            if !self.history.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("비우기").clicked() {
                        self.history.clear();
                    }
                });
            }
        });
        let mut reuse = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if self.history.is_empty() {
                ui.weak("메모에서도 줄 끝에 = 를 치면\n바로 계산됩니다.");
            }
            for (expr, answer) in self.history.iter().rev() {
                ui.horizontal(|ui| {
                    if ui.small_button("↵").on_hover_text("메모에 넣기").clicked() {
                        to_note = Some(format!("{expr} = {answer}"));
                    }
                    let line = egui::Label::new(format!("{expr} = {answer}")).truncate().sense(egui::Sense::click());
                    if ui.add(line).on_hover_text("누르면 이 답으로 이어서 계산합니다").clicked() {
                        reuse = Some(answer.clone());
                    }
                });
            }
        });
        if let Some(answer) = reuse {
            self.input = answer;
            self.focus = true;
        }
        to_note
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calculator_keeps_the_answer_and_remembers_what_it_did() {
        let mut c = Calculator::default();
        for key in ["1", "2", "0", "0", "×", "3", "+", "5", "0", "0", "="] {
            c.press(key);
        }
        assert_eq!(c.input, "4,100");
        assert_eq!(c.history, [("1200×3+500".to_string(), "4,100".to_string())]);
        // 답에 이어서 계산한다(쉼표가 든 답도 다시 읽힌다)
        for key in ["−", "1", "0", "%", "="] {
            c.press(key);
        }
        assert_eq!(c.input, "3,690");
        assert_eq!(c.history.len(), 2);
        // 수 하나만 있으면 답은 그대로이고 기록하지 않는다
        c.press("=");
        assert_eq!((c.input.as_str(), c.history.len()), ("3,690", 2));
        c.press("⌫");
        assert_eq!(c.input, "3,69");
        c.press("C");
        assert_eq!(c.input, "");
        // 계산할 수 없는 식은 그대로 둔다
        c.input = "2 + * 3".into();
        c.press("=");
        assert_eq!((c.input.as_str(), c.history.len()), ("2 + * 3", 2));
        assert_eq!(Calculator::value("15"), Some(15.0));
        assert_eq!(Calculator::value("1+2 ="), Some(3.0));
        assert_eq!(Calculator::value(""), None);
        assert_eq!(Calculator::value("글자"), None);
    }

    #[test]
    fn the_date_stamp_names_the_day_in_korean() {
        let at = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(9, 5, 0).unwrap();
        assert_eq!(date_stamp(at(2026, 12, 13)), "2026-12-13 (일) 09:05");
        assert_eq!(date_stamp(at(2026, 12, 14)), "2026-12-14 (월) 09:05");
    }

    #[test]
    fn files_are_moved_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("lite-memo-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("a/그림.png"), b"1").unwrap();
        let first = move_into(&dir.join("a/그림.png"), &dir.join("휴지통/첨부")).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"1");
        assert!(!dir.join("a/그림.png").exists());
        std::fs::write(dir.join("a/그림.png"), b"2").unwrap();
        let second = move_into(&dir.join("a/그림.png"), &dir.join("휴지통/첨부")).unwrap();
        assert_ne!(first, second, "같은 이름이 있으면 덮어쓰지 않는다");
        assert_eq!(std::fs::read(&first).unwrap(), b"1");
        assert_eq!(std::fs::read(&second).unwrap(), b"2");
        assert!(move_into(&dir.join("a/없음.png"), &dir.join("휴지통")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
