//! 화면: 메모 목록, 상태 줄, 제목과 도구 줄, 글상자와 미리보기, 계산기 패널.

use crate::{count_matches, find_next, Memo, SyncState, SCRATCH};
use std::ops::Range;
use std::path::PathBuf;
use suite_core::textdoc as doc;
use suite_core::{fsutil, SuitePaths};
use suite_note::editor::{self, Event, Options, Prefix};
use suite_note::images::Slot;
use suite_note::{attach, calc, scan};
use suite_ui::{dialog, egui, markdown};

const HINT: &str = "여기에 적으세요.\n줄 끝에 = 를 치면 계산해 줍니다 (예: 1200*3 + 4500 =)\n그림은 붙여 넣거나(Ctrl+V) 끌어다 놓으면 됩니다.";

/// 글의 바이트 범위를 글자 범위로. 글이 그사이 바뀌어 범위가 맞지 않으면 None.
fn char_range(text: &str, bytes: &Range<usize>) -> Option<Range<usize>> {
    let start = text.get(..bytes.start)?.chars().count();
    Some(start..start + text.get(bytes.clone())?.chars().count())
}

impl Memo {
    // ───────────────────────── 메모 목록 ─────────────────────────

    pub(crate) fn sidebar(&mut self, ui: &mut egui::Ui, st: &SyncState) {
        egui::Panel::left("notes").default_size(230.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("＋ 새 메모").on_hover_text("Ctrl+N").clicked() {
                    self.new_note();
                }
                let syncing = matches!(st, SyncState::Running);
                if ui.add_enabled(!syncing, egui::Button::new("⟳ 동기화")).clicked() {
                    self.start_sync();
                }
            });
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("🔍 제목·내용 검색"));
            ui.separator();
            let shown = self.filtered_notes();
            let mut open = None;
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for p in &shown {
                    let title = Memo::title_of(p);
                    let current = *p == self.doc.path;
                    let label = if p.file_name().is_some_and(|n| n == SCRATCH) { format!("📌 {title}") } else { title };
                    if ui.selectable_label(current, label).clicked() && !current {
                        open = Some(p.clone());
                    }
                }
                if shown.is_empty() && !self.filter.is_empty() {
                    ui.weak("찾는 메모가 없습니다");
                }
            });
            if let Some(p) = open {
                self.switch_to(&p);
            }
        });
    }

    /// 검색어에 맞는 메모들. 내용까지 뒤지므로(작은 파일만) 검색어나 목록이 바뀔 때만 다시 찾는다.
    fn filtered_notes(&mut self) -> Vec<PathBuf> {
        let filter = self.filter.to_lowercase();
        if filter.is_empty() {
            return self.notes.clone();
        }
        if let Some((_, hits)) = self.filter_hits.as_ref().filter(|(f, _)| *f == filter) {
            return hits.clone();
        }
        let hits: Vec<PathBuf> = self
            .notes
            .iter()
            .filter(|p| {
                Memo::title_of(p).to_lowercase().contains(&filter)
                    || std::fs::metadata(p).map(|m| m.len() < 512 * 1024).unwrap_or(false)
                        && std::fs::read(p).map(|b| doc::decode(&b).0.to_lowercase().contains(&filter)).unwrap_or(false)
            })
            .cloned()
            .collect();
        self.filter_hits = Some((filter, hits.clone()));
        hits
    }

    // ───────────────────────── 상태 줄 ─────────────────────────

    pub(crate) fn status_bar(&mut self, ui: &mut egui::Ui, st: &SyncState) {
        let mut copied = None;
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                // 오른쪽 단추들을 먼저 놓고, 남은 자리에 상태를 적는다(자리가 모자라면 뒤쪽 것부터 잘린다)
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.checkbox(&mut self.settings.wrap, "줄바꿈");
                    ui.checkbox(&mut self.settings.autosave, "자동 저장");
                    ui.toggle_value(&mut self.settings.preview, "미리보기").on_hover_text("Ctrl+E");
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                        copied = self.status_text(ui, st);
                    });
                });
            });
        });
        if let Some(sum) = copied {
            self.ctx.copy_text(sum.clone());
            self.notify(format!("합계 {sum}을(를) 복사했습니다"));
        }
    }

    /// 상태 줄 왼쪽: 저장 여부, 글자 수, 고른 수들의 합계, 동기화 상태. 합계를 누르면 그 값을 돌려준다.
    fn status_text(&self, ui: &mut egui::Ui, st: &SyncState) -> Option<String> {
        let mut copied = None;
        ui.weak(if self.doc.dirty() { "● 편집 중" } else { "✔ 저장됨" });
        ui.weak(format!("· {}자 · {}줄", self.doc.text.chars().count(), self.doc.text.lines().count()));
        ui.weak(format!("· {}{}", self.doc.encoding.label(), if self.doc.crlf { " CRLF" } else { "" }));
        // 고른 글에 든 수의 합계와 평균
        let picked = editor::selection(ui.ctx(), Self::editor_id(), &self.doc.text);
        if !picked.is_empty() && picked.len() <= 200_000 {
            let numbers = calc::numbers_in(picked);
            if numbers.len() >= 2 {
                let sum: f64 = numbers.iter().sum();
                let (sum, average) = (calc::format(sum), calc::format(sum / numbers.len() as f64));
                ui.separator();
                if ui.link(format!("합계 {sum} · 평균 {average} · {}개", numbers.len())).on_hover_text("고른 글에 든 수들입니다. 누르면 합계를 복사합니다").clicked() {
                    copied = Some(sum);
                }
            }
        }
        ui.separator();
        let (text, color) = match st {
            SyncState::Off => ("동기화 꺼짐 (허브 → 동기화에서 설정)".to_string(), None),
            SyncState::Running => ("동기화 중…".to_string(), None),
            SyncState::Done(s) => (format!("동기화: {s}"), None),
            SyncState::Failed(e) => (format!("동기화 실패: {e}"), Some(egui::Color32::LIGHT_RED)),
        };
        let text = egui::RichText::new(text);
        ui.add(egui::Label::new(match color {
            Some(c) => text.color(c),
            None => text.weak(),
        }).truncate());
        copied
    }

    pub(crate) fn conflict_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("conflict").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(egui::Color32::from_rgb(240, 190, 80), "⚠ 이 메모가 다른 곳(동기화·다른 프로그램)에서 바뀌었습니다.");
                if ui.button("바뀐 내용 불러오기(내 편집 버림)").clicked() {
                    let _ = self.doc.reload();
                    self.external_change = false;
                }
                if ui.button("내 편집을 사본으로 저장").clicked() {
                    match self.doc.save_copy_and_reload() {
                        Ok(p) => self.notify(format!("사본: {}", Memo::title_of(&p))),
                        Err(e) => self.notify(format!("{e:#}")),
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

    // ───────────────────────── 계산기 ─────────────────────────

    pub(crate) fn calculator_panel(&mut self, ui: &mut egui::Ui) {
        let (mut close, mut to_note) = (false, None);
        egui::Panel::right("calculator").resizable(false).exact_size(236.0).show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.strong("계산기");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.small_button("✖").on_hover_text("계산기 닫기").clicked();
                });
            });
            to_note = self.calculator.ui(ui);
        });
        if let Some(text) = to_note {
            self.insert_text(&text);
        }
        if close {
            self.settings.calculator = false;
        }
    }

    // ───────────────────────── 가운데: 제목·도구·글 ─────────────────────────

    pub(crate) fn editor_area(&mut self, ui: &mut egui::Ui) {
        self.title_row(ui);
        // 도구 줄은 글상자보다 먼저 그린다: 글상자는 다른 곳을 누른 프레임에 초점을 잃으면서 고른 것을 풀어 버리므로,
        // 그 전에 눌린 단추가 고른 줄들을 볼 수 있어야 한다.
        self.toolbar(ui);
        self.recording_bar(ui);
        self.find_row(ui);
        ui.separator();

        if self.settings.preview {
            // 가운데 줄(구분선과 그 양옆 틈)을 뺀 나머지를 반씩 나눈다
            let gap = ui.spacing().item_spacing.x * 2.0 + 6.0;
            let half = egui::vec2(((ui.available_width() - gap) / 2.0).max(60.0), ui.available_height());
            ui.horizontal_top(|ui| {
                let down = egui::Layout::top_down(egui::Align::Min);
                ui.allocate_ui_with_layout(half, down, |ui| self.text_area(ui));
                ui.separator();
                ui.allocate_ui_with_layout(half, down, |ui| self.preview(ui));
            });
        } else {
            self.text_area(ui);
        }
    }

    /// 제목(파일 이름) 줄.
    fn title_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| match &mut self.rename {
            Some(name) => {
                let r = ui.add(egui::TextEdit::singleline(name).hint_text("새 제목 입력 후 Enter").desired_width(320.0));
                r.request_focus();
                if r.lost_focus() {
                    let name = suite_core::settings::sanitize_name(name);
                    let ext = self.doc.path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "md".into());
                    if !name.is_empty() && name != "이름없음" && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let target = fsutil::unique_path(&self.doc.path.with_file_name(format!("{name}.{ext}")));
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
                    ui.menu_button("⋯", |ui| self.menu(ui));
                });
            }
        });
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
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
        ui.separator();
        ui.checkbox(&mut self.settings.monospace, "고정폭 글꼴").on_hover_text("표나 코드를 줄 맞춰 쓸 때 켭니다");
        self.source_menu(ui);
        if ui.button("쓰지 않는 첨부 파일 정리…").on_hover_text("메모에서 지운 그림의 파일이 첨부 폴더에 남아 있으면 찾아 줍니다").clicked() {
            self.find_orphans();
            ui.close();
        }
        if !self.is_scratch() {
            ui.separator();
            if ui.button("🗑 이 메모 휴지통으로").clicked() {
                self.trash_note();
                ui.close();
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui.button("☑ 할 일").on_hover_text("체크 상자를 붙이거나 뗍니다 (Ctrl+L)\n여러 줄을 골라 한꺼번에 바꿀 수 있습니다").clicked() {
                self.toggle_prefix(Prefix::Check);
            }
            if ui.button("• 목록").on_hover_text("목록 표시를 붙이거나 뗍니다").clicked() {
                self.toggle_prefix(Prefix::Bullet);
            }
            if ui.button("H 제목").on_hover_text("누를 때마다 큰 제목 → 작은 제목 → 보통 글").clicked() {
                self.toggle_prefix(Prefix::Heading);
            }
            ui.separator();
            if ui.button("🖼 그림").on_hover_text("그림 파일을 골라 넣습니다\n붙여 넣기(Ctrl+V)나 끌어다 놓기로도 넣을 수 있습니다").clicked() {
                self.pick_images();
            }
            if ui.button("✏ 스케치").on_hover_text("손으로 그려서 넣습니다").clicked() {
                self.sketch_open = true;
            }
            if ui.button("📅 날짜").on_hover_text("오늘 날짜와 지금 시각을 적습니다").clicked() {
                self.insert_date();
            }
            if self.deck.recording.is_some() {
                if ui.button(egui::RichText::new("■ 녹음 끝").strong()).clicked() {
                    self.stop_recording();
                }
            } else if ui.button("🎙 녹음").on_hover_text("마이크로 녹음해 메모에 넣습니다\n녹음하면서 적은 줄에는 그때의 시각이 붙어, 나중에 눌러서 그 대목부터 들을 수 있습니다").clicked() {
                self.start_recording();
            }
            ui.separator();
            if ui.toggle_value(&mut self.settings.calculator, "🧮 계산기").on_hover_text("옆에 계산기를 엽니다\n메모 안에서는 줄 끝에 = 를 치면 바로 계산됩니다").clicked() && self.settings.calculator {
                self.calculator.focus = true;
            }
        });
    }

    /// 찾기 줄. 칠 때마다 바로 찾고, Enter로 다음 것으로 넘어간다. 닫으면 찾은 곳을 고른 채 글상자로 돌아간다.
    fn find_row(&mut self, ui: &mut egui::Ui) {
        let Some(mut q) = self.find.take() else { return };
        let (mut close, mut from) = (false, None);
        ui.horizontal(|ui| {
            let field = ui.add(egui::TextEdit::singleline(&mut q).hint_text("찾기 (Enter: 다음)").desired_width(220.0));
            if std::mem::take(&mut self.focus_find) {
                field.request_focus();
            }
            if field.changed() {
                // 치는 동안에는 지금 찾은 자리에서 다시 찾는다(글자를 더 쳐도 다음 것으로 건너뛰지 않게)
                from = Some(self.found.as_ref().map_or(0, |r| r.start));
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                from = Some(self.found.as_ref().map_or(0, |r| r.end));
                field.request_focus();
            }
            if ui.small_button("다음").clicked() {
                from = Some(self.found.as_ref().map_or(0, |r| r.end));
            }
            ui.weak(format!("{}개", count_matches(&self.doc.text, &q)));
            close = ui.small_button("✖").on_hover_text("닫기 (Esc)").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
        });
        if let Some(from) = from {
            self.found = find_next(&self.doc.text, &q, from);
            self.show_found();
        }
        if close {
            self.show_found();
            self.focus_editor = true;
        } else {
            self.find = Some(q);
        }
    }

    /// 찾은 곳을 글상자에서 고르고 보이게 한다.
    fn show_found(&mut self) {
        if let Some(chars) = self.found.as_ref().and_then(|bytes| char_range(&self.doc.text, bytes)) {
            self.editor.select(chars);
        }
    }

    fn text_area(&mut self, ui: &mut egui::Ui) {
        let font = if self.settings.monospace { egui::FontId::monospace(self.settings.font_size) } else { egui::FontId::proportional(self.settings.font_size) };
        let row_height = ui.fonts_mut(|f| f.row_height(&font));
        // 글이 짧아도 글상자가 보이는 자리를 다 차지하게 한다(빈 곳을 눌러도 커서가 놓이게)
        let min_rows = ((ui.available_height() - 4.0) / row_height).floor().max(3.0) as usize;
        // 제목을 고치는 동안에는 초점을 빼앗지 않는다
        let focus = self.rename.is_none() && std::mem::take(&mut self.focus_editor);
        let scroll = if self.settings.wrap { egui::ScrollArea::vertical() } else { egui::ScrollArea::both() };
        let (mut changed, mut events, mut cursor) = (false, vec![], None);
        // 녹음 중에 Enter로 새 줄을 시작하면 줄 앞에 시각을 적는다(편집기가 Enter를 가져가기 전에 봐 둔다)
        let stamp_line = self.wants_line_stamp(ui);
        scroll.id_salt(("edit_scroll", &self.doc.path)).auto_shrink(false).show(ui, |ui| {
            let opt = Options {
                id: Self::editor_id(),
                note: &self.doc.path,
                font_size: self.settings.font_size,
                monospace: self.settings.monospace,
                wrap: self.settings.wrap,
                focus,
                hint: HINT,
                text_color: None,
                min_rows,
            };
            let out = self.editor.show(ui, &mut self.doc.text, &opt, &mut crate::record::Strip { deck: &mut self.deck });
            changed = out.changed;
            events = out.events;
            cursor = out.cursor.filter(|c| c.is_empty()).map(|c| c.primary.index.0);
        });
        if changed {
            self.touched();
            if stamp_line {
                self.stamp_new_line(cursor);
            }
        }
        self.take_audio_requests();
        for event in events {
            match event {
                Event::OpenImage(file) => self.open_image(&file),
                Event::Seek { audio, secs } => self.seek_stamp(audio, secs),
            }
        }
    }

    /// 마크다운 미리보기. 그림은 글상자가 풀어 둔 것을 같이 쓴다.
    fn preview(&mut self, ui: &mut egui::Ui) {
        let mut clicked = None;
        egui::ScrollArea::vertical().id_salt("preview_scroll").auto_shrink(false).show(ui, |ui| {
            let (note, images) = (&self.doc.path, &mut self.editor.images);
            clicked = markdown::show_with(ui, &self.doc.text, self.settings.font_size, &mut |ui, url, _alt| {
                let file = attach::resolve(note, url);
                if !scan::is_local(url) || !scan::IMAGE_EXTS.contains(&fsutil::ext_lower(&file).as_str()) {
                    return false;
                }
                match images.get(ui.ctx(), &file) {
                    Slot::Ready { texture, size } => {
                        let natural = egui::vec2(size[0] as f32, size[1] as f32) / ui.ctx().pixels_per_point();
                        let scale = (ui.available_width() / natural.x).min(1.0);
                        ui.add(egui::Image::from_texture((texture.id(), natural * scale)).corner_radius(4.0));
                        true
                    }
                    Slot::Loading => {
                        ui.weak("그림 불러오는 중…");
                        true
                    }
                    Slot::Failed(_) => false,
                }
            });
        });
        if let Some(link) = clicked {
            self.follow_link(&link);
        }
    }

    /// 미리보기에서 누른 링크. `[[메모 이름]]`과 메모 파일은 그 메모를 열고, 그림·녹음은 기본 프로그램으로 연다.
    /// 그 밖의 파일은 실행하지 않고 폴더에서 보여 주기만 한다(받은 메모의 링크가 프로그램을 실행하지 못하게).
    fn follow_link(&mut self, link: &str) {
        if let Some(name) = link.strip_prefix("wiki:") {
            match self.notes.iter().find(|p| Memo::title_of(p) == name).cloned() {
                Some(p) => self.switch_to(&p),
                None => self.notify(format!("'{name}' 메모가 없습니다")),
            }
            return;
        }
        let file = attach::resolve(&self.doc.path, link);
        let ext = fsutil::ext_lower(&file);
        if !file.exists() {
            self.notify(format!("파일이 없습니다: {link}"));
        } else if matches!(ext.as_str(), "md" | "txt") {
            self.switch_to(&file);
        } else if scan::IMAGE_EXTS.contains(&ext.as_str()) || scan::AUDIO_EXTS.contains(&ext.as_str()) {
            suite_ui::open_default(&file);
        } else {
            suite_ui::reveal(&file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_ranges_become_character_ranges() {
        let text = "가나 abc 다";
        assert_eq!(char_range(text, &(0..6)), Some(0..2));
        assert_eq!(char_range(text, &(7..10)), Some(3..6));
        assert_eq!(char_range(text, &(1..3)), None, "글자 중간은 범위가 아니다");
        assert_eq!(char_range(text, &(7..99)), None, "글이 줄어 범위가 벗어났다");
    }
}
