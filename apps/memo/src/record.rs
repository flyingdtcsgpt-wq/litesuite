//! 녹음과 재생: 녹음 막대, 메모 속 재생 막대, 시각 표시(`[3:12]`).
//!
//! 녹음은 메모 옆 `첨부/녹음-….wav`로 쓰고, 메모에는 `[🎙 녹음 …](첨부/녹음-….wav)` 한 줄을 넣는다.
//! 녹음하는 동안 적는 줄 앞에 그때의 시각을 적어 두면, 나중에 그 표시를 눌러 그 대목부터 다시 들을 수 있다.

use crate::Memo;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use suite_note::audio::{self, Player, Recorder, Source, Wake};
use suite_note::{attach, editor, scan, wav};
use suite_ui::egui;

const RED: egui::Color32 = egui::Color32::from_rgb(232, 86, 86);

/// `3:12`, `1:02:03`
pub(crate) fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// 재생 막대에서 누른 것. 편집기를 다 그린 뒤에 처리한다.
pub(crate) enum Request {
    Toggle(PathBuf),
    Seek(PathBuf, f64),
    Organize(PathBuf),
}

/// 진행 중인 녹음.
pub(crate) struct Recording {
    recorder: Recorder,
    /// 녹음을 시작한 메모(시각 표시는 이 메모에만 적는다)
    pub(crate) note: PathBuf,
}

/// 녹음기와 재생기.
pub(crate) struct Deck {
    wake: Wake,
    pub(crate) recording: Option<Recording>,
    player: Option<Player>,
    /// 녹음 파일의 길이(초). 메모 안에서 들려주지 못하는 파일은 None
    lengths: HashMap<PathBuf, Option<f64>>,
    /// 재생 막대를 끌고 있는 동안의 자리
    scrub: Option<(PathBuf, f64)>,
    pub(crate) requests: Vec<Request>,
    /// 녹음할 수 있는 곳들(메뉴를 열 때 알아본다)
    sources: Option<(Instant, Vec<Source>)>,
}

impl Deck {
    pub(crate) fn new(ctx: &egui::Context) -> Deck {
        let ctx = ctx.clone();
        Deck { wake: std::sync::Arc::new(move || ctx.request_repaint()), recording: None, player: None, lengths: HashMap::new(), scrub: None, requests: vec![], sources: None }
    }

    /// 이 파일을 지금 녹음하고 있는가.
    fn is_recording(&self, file: &Path) -> bool {
        self.recording.as_ref().is_some_and(|r| r.recorder.path() == file)
    }

    /// 녹음 길이. 한 번 알아본 것은 기억해 둔다.
    fn length(&mut self, file: &Path) -> Option<f64> {
        if let Some(known) = self.lengths.get(file) {
            return *known;
        }
        let secs = wav::duration(file);
        self.lengths.insert(file.to_path_buf(), secs);
        secs
    }

    /// 녹음할 수 있는 곳들. 장치를 훑는 데 시간이 걸리므로 몇 초 동안은 알아 둔 것을 쓴다.
    fn sources(&mut self) -> &[Source] {
        if self.sources.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(4)) {
            self.sources = Some((Instant::now(), audio::sources()));
        }
        &self.sources.as_ref().expect("방금 채웠다").1
    }

    /// 지금 듣고 있는(또는 멈춰 둔) 녹음과 그 자리.
    pub(crate) fn listening(&self) -> Option<(&Path, f64)> {
        self.player.as_ref().map(|p| (p.path(), p.position()))
    }

    /// 재생을 멈추고 장치를 놓는다.
    pub(crate) fn stop_playing(&mut self) {
        self.player = None;
        self.scrub = None;
    }

    /// `file`을 `from`초부터 들려준다.
    fn play_from(&mut self, file: &Path, from: f64) -> anyhow::Result<()> {
        match &self.player {
            Some(p) if p.path() == file => p.seek(from),
            _ => {
                // 앞의 것을 먼저 놓아야 장치를 다시 열 수 있다
                self.player = None;
                self.player = Some(Player::open(file, from, self.wake.clone())?);
            }
        }
        if let Some(p) = &self.player {
            p.play();
        }
        Ok(())
    }

    /// 재생 단추: 듣는 중이면 멈추고, 아니면(이어서) 들려준다.
    fn toggle(&mut self, file: &Path) -> anyhow::Result<()> {
        match &self.player {
            Some(p) if p.path() == file && p.playing() => p.pause(),
            Some(p) if p.path() == file => p.play(),
            _ => self.play_from(file, 0.0)?,
        }
        Ok(())
    }
}

/// 편집기가 녹음 줄마다 부르는 재생 막대.
pub(crate) struct Strip<'a> {
    pub(crate) deck: &'a mut Deck,
}

impl editor::Host for Strip<'_> {
    fn audio(&mut self, ui: &mut egui::Ui, file: &Path, _label: &str) {
        let deck = &mut *self.deck;
        if deck.is_recording(file) {
            let secs = deck.recording.as_ref().map_or(0.0, |r| r.recorder.secs());
            ui.colored_label(RED, format!("● 녹음 중 {}", clock(secs)));
            return;
        }
        if !file.exists() {
            ui.weak("⚠ 녹음 파일이 없습니다").on_hover_text(file.display().to_string());
            return;
        }
        let Some(total) = deck.length(file) else {
            // WAV가 아닌 소리 파일은 다른 프로그램에 맡긴다
            if ui.button("▶ 열기").on_hover_text("기본 프로그램으로 엽니다").clicked() {
                suite_ui::open_default(file);
            }
            ui.weak(suite_core::fsutil::ext_lower(file).to_uppercase());
            return;
        };
        let active = deck.player.as_ref().filter(|p| p.path() == file);
        let playing = active.is_some_and(|p| p.playing());
        let scrubbed = deck.scrub.as_ref().filter(|(f, _)| f == file).map(|(_, at)| *at);
        let position = scrubbed.or(active.map(|p| p.position())).unwrap_or(0.0);

        if ui.add(egui::Button::new(if playing { "⏸" } else { "▶" }).min_size(egui::vec2(26.0, 22.0))).on_hover_text(if playing { "잠깐 멈춤" } else { "듣기" }).clicked() {
            deck.requests.push(Request::Toggle(file.to_path_buf()));
        }
        ui.label(egui::RichText::new(format!("{} / {}", clock(position), clock(total))).monospace().size(12.0));

        // 자리 막대: 누르거나 끌어서 옮긴다
        let width = (ui.available_width() - 34.0).max(40.0);
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 18.0), egui::Sense::click_and_drag());
        let track = egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width() - 8.0, 4.0));
        let fraction = if total > 0.0 { (position / total).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let knob = egui::pos2(track.left() + track.width() * fraction, track.center().y);
        let accent = ui.visuals().selection.bg_fill;
        ui.painter().rect_filled(track, 2.0, ui.visuals().widgets.inactive.bg_fill);
        ui.painter().rect_filled(egui::Rect::from_min_max(track.min, egui::pos2(knob.x, track.bottom())), 2.0, accent);
        ui.painter().circle_filled(knob, if resp.hovered() || resp.dragged() { 6.0 } else { 4.5 }, if active.is_some() { accent } else { ui.visuals().widgets.inactive.fg_stroke.color });
        if let Some(pointer) = resp.interact_pointer_pos() {
            let at = ((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * total;
            if resp.clicked() || resp.drag_stopped() {
                deck.scrub = None;
                deck.requests.push(Request::Seek(file.to_path_buf(), at));
            } else if resp.dragged() {
                deck.scrub = Some((file.to_path_buf(), at));
            }
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        ui.menu_button("⋯", |ui| {
            if ui.button("✨ AI로 정리…").on_hover_text("녹음을 받아쓰고 요약합니다(설정한 AI 서비스로 녹음을 보냅니다)").clicked() {
                deck.requests.push(Request::Organize(file.to_path_buf()));
                ui.close();
            }
            if ui.button("다른 프로그램으로 열기").clicked() {
                suite_ui::open_default(file);
                ui.close();
            }
            if ui.button("파일 위치 열기").clicked() {
                suite_ui::reveal(file);
                ui.close();
            }
        });
    }
}

impl Memo {
    // ───────────────────────── 녹음 ─────────────────────────

    /// 지금 열린 메모에 녹음하고 있는가.
    fn recording_here(&self) -> bool {
        self.deck.recording.as_ref().is_some_and(|r| r.note == self.doc.path)
    }

    /// 녹음을 시작한다: 첨부 폴더에 파일을 만들고 메모에 녹음 줄을 넣는다.
    pub(crate) fn start_recording(&mut self) {
        if self.deck.recording.is_some() {
            return;
        }
        // 듣던 것은 멈춘다(스피커 소리가 녹음에 섞이지 않게)
        self.deck.stop_playing();
        let started = attach::new_path(&self.doc.path, "녹음", "wav").and_then(|path| Ok((Recorder::start(&path, self.settings.mic.as_deref(), self.deck.wake.clone())?, path)));
        match started {
            Ok((recorder, path)) => {
                let label = chrono::Local::now().format("🎙 녹음 %Y-%m-%d %H:%M").to_string();
                let line = format!("[{label}]({})\n", attach::link_target(&self.doc.path, &path));
                self.editor.insert_block(&self.ctx, Self::editor_id(), &mut self.doc.text, &line);
                self.touched();
                self.focus_editor = true;
                self.deck.recording = Some(Recording { recorder, note: self.doc.path.clone() });
            }
            Err(e) => self.notify(format!("녹음을 시작하지 못했습니다 — {e:#}")),
        }
    }

    /// 녹음을 끝낸다.
    pub(crate) fn stop_recording(&mut self) {
        let Some(recording) = self.deck.recording.take() else { return };
        let file = recording.recorder.path().to_path_buf();
        self.deck.lengths.remove(&file);
        match recording.recorder.stop() {
            Ok(secs) => self.notify(format!("녹음을 마쳤습니다 ({})", clock(secs))),
            Err(e) => self.notify(format!("녹음을 마무리하지 못했습니다 — {e:#}")),
        }
    }

    /// 녹음·재생 상태를 살핀다(프레임마다).
    pub(crate) fn watch_audio(&mut self, ctx: &egui::Context) {
        if let Some(problem) = self.deck.recording.as_ref().and_then(|r| r.recorder.problem()) {
            self.stop_recording();
            self.notify(format!("녹음이 멈췄습니다 — {problem}"));
        }
        if let Some(problem) = self.deck.player.as_ref().and_then(|p| p.problem()) {
            self.deck.stop_playing();
            self.notify(problem);
        }
        // 끝까지 들었으면 장치를 놓는다
        if self.deck.player.as_ref().is_some_and(|p| p.finished()) {
            self.deck.stop_playing();
        }
        // 시간과 크기 표시가 움직이도록 다시 그린다
        if self.deck.recording.is_some() {
            ctx.request_repaint_after(Duration::from_millis(80));
        } else if self.deck.player.as_ref().is_some_and(|p| p.playing()) {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    /// 녹음하는 동안 도구 줄 아래에 보이는 막대.
    pub(crate) fn recording_bar(&mut self, ui: &mut egui::Ui) {
        let Some(recording) = &self.deck.recording else { return };
        let (secs, level, paused) = (recording.recorder.secs(), recording.recorder.level(), recording.recorder.paused());
        let here = recording.note == self.doc.path;
        let (mut stop, mut stamp, mut pause) = (false, false, None);
        egui::Frame::new().fill(RED.gamma_multiply(0.13)).corner_radius(6.0).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // 깜빡이는 점
                let on = paused || ui.input(|i| i.time) % 1.2 < 0.8;
                ui.colored_label(if on { RED } else { egui::Color32::TRANSPARENT }, "●");
                ui.label(egui::RichText::new(if paused { "잠깐 멈춤" } else { "녹음 중" }).strong());
                ui.label(egui::RichText::new(clock(secs)).monospace().strong());
                // 소리 크기
                let (meter, _) = ui.allocate_exact_size(egui::vec2(72.0, 8.0), egui::Sense::hover());
                ui.painter().rect_filled(meter, 3.0, ui.visuals().extreme_bg_color);
                let shown = level.sqrt().clamp(0.0, 1.0);
                let color = if level > 0.95 { RED } else { egui::Color32::from_rgb(96, 190, 110) };
                ui.painter().rect_filled(egui::Rect::from_min_size(meter.min, egui::vec2(meter.width() * shown, meter.height())), 3.0, color);

                if ui.button(if paused { "▶ 이어서" } else { "⏸ 잠깐 멈춤" }).clicked() {
                    pause = Some(!paused);
                }
                stop = ui.button("■ 끝내기").clicked();
                ui.separator();
                if here {
                    stamp = ui.button("＋ 시각 표시").on_hover_text("지금 시각을 커서 자리에 적습니다 (Ctrl+T)\n나중에 그 표시를 누르면 그 대목부터 들을 수 있습니다").clicked();
                    ui.checkbox(&mut self.settings.auto_stamp, "줄마다 시각").on_hover_text("Enter로 새 줄을 시작할 때마다 그때의 시각을 줄 앞에 적습니다");
                } else {
                    ui.weak(format!("'{}'에 녹음하고 있습니다", Memo::title_of(&recording.note)));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(recording.recorder.source()).weak().small()).truncate());
                });
            });
        });
        ui.add_space(2.0);
        if let (Some(paused), Some(r)) = (pause, &self.deck.recording) {
            r.recorder.set_paused(paused);
        }
        if stamp {
            self.insert_stamp();
        }
        if stop {
            self.stop_recording();
        }
    }

    /// "⋯" 메뉴의 녹음 장치 고르기.
    pub(crate) fn source_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("녹음 장치", |ui| {
            let mut picked = None;
            if ui.radio(self.settings.mic.is_none(), "기본 마이크").clicked() {
                picked = Some(None);
            }
            for s in self.deck.sources() {
                let name = if s.playback { format!("🔊 이 PC에서 나는 소리 — {}", s.name) } else { s.name.clone() };
                if ui.radio(self.settings.mic.as_deref() == Some(s.id.as_str()), name).clicked() {
                    picked = Some(Some(s.id.clone()));
                }
            }
            if let Some(mic) = picked {
                self.settings.mic = mic;
                ui.close();
            }
        });
    }

    // ───────────────────────── 시각 표시 ─────────────────────────

    /// 지금 녹음하는(또는 듣고 있는) 시각을 커서 자리에 적는다.
    pub(crate) fn insert_stamp(&mut self) {
        let secs = match (&self.deck.recording, self.deck.listening()) {
            (Some(r), _) if r.note == self.doc.path => r.recorder.secs(),
            (None, Some((_, at))) => at,
            _ => {
                self.notify("녹음하거나 녹음을 듣는 동안에 그때의 시각을 적을 수 있습니다");
                return;
            }
        };
        self.insert_text(&format!("[{}] ", clock(secs)));
    }

    /// 녹음 중에 Enter로 새 줄을 시작했으면 줄 앞에 시각을 적는다. 편집기를 그린 바로 뒤에 부른다.
    pub(crate) fn stamp_new_line(&mut self, cursor: Option<usize>) {
        let Some(chr) = cursor else { return };
        let Some(secs) = self.deck.recording.as_ref().filter(|r| r.note == self.doc.path).map(|r| r.recorder.secs()) else { return };
        if starts_fresh_line(&self.doc.text, chr) {
            self.insert_text(&format!("[{}] ", clock(secs)));
        }
    }

    /// 녹음 중이고 "줄마다 시각"이 켜져 있으며 이번 프레임에 Enter를 눌렀는가(편집기를 그리기 전에 본다).
    pub(crate) fn wants_line_stamp(&self, ui: &egui::Ui) -> bool {
        self.settings.auto_stamp
            && self.recording_here()
            && ui.input(|i| {
                // 한글을 조합하는 중의 Enter는 조합을 끝내는 것이다
                let composing = i.events.iter().any(|e| matches!(e, egui::Event::Ime(_)));
                !composing && i.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. } if modifiers.is_none()))
            })
    }

    // ───────────────────────── 재생 ─────────────────────────

    /// 재생 막대에서 누른 것들을 처리한다.
    pub(crate) fn take_audio_requests(&mut self) {
        for request in std::mem::take(&mut self.deck.requests) {
            let result = match &request {
                Request::Organize(file) => {
                    self.organize(file);
                    Ok(())
                }
                _ if self.deck.recording.is_some() => Err(anyhow::anyhow!("녹음하는 동안에는 다른 녹음을 듣지 않습니다")),
                Request::Toggle(file) => self.deck.toggle(file),
                Request::Seek(file, at) => match &self.deck.player {
                    // 듣고 있지 않은 녹음의 막대를 눌렀으면 거기서부터 들려준다
                    Some(p) if p.path() == file.as_path() => {
                        p.seek(*at);
                        Ok(())
                    }
                    _ => self.deck.play_from(file, *at),
                },
            };
            if let Err(e) = result {
                self.notify(format!("{e:#}"));
            }
        }
    }

    /// 녹음을 AI로 정리한다(받아쓰기와 요약).
    fn organize(&mut self, _file: &Path) {
        self.notify("AI 정리는 준비 중입니다");
    }

    /// `[3:12]`를 눌렀다: 그 위의 녹음을 그 시각부터 들려준다.
    pub(crate) fn seek_stamp(&mut self, audio: Option<PathBuf>, secs: u32) {
        let Some(file) = audio else {
            self.notify("이 시각 표시 위에 녹음이 없습니다");
            return;
        };
        if self.deck.recording.is_some() {
            self.notify("녹음하는 동안에는 다른 녹음을 듣지 않습니다");
        } else if !file.exists() {
            self.notify("녹음 파일이 없습니다");
        } else if self.deck.length(&file).is_none() {
            self.notify("이 소리 파일은 메모 안에서 들려주지 못합니다(WAV만 됩니다)");
        } else if let Err(e) = self.deck.play_from(&file, secs as f64) {
            self.notify(format!("{e:#}"));
        }
    }

    /// 소리 파일을 첨부 폴더로 가져와 녹음 줄로 넣는다(끌어다 놓은 파일).
    pub(crate) fn insert_audio_files(&mut self, files: &[PathBuf]) {
        for f in files {
            let ext = suite_core::fsutil::ext_lower(f);
            let copied = if f.parent().is_some_and(|d| d == attach::dir_of(&self.doc.path)) {
                Ok(f.clone())
            } else {
                attach::new_path(&self.doc.path, "소리", &ext).and_then(|to| {
                    std::fs::copy(f, &to)?;
                    Ok(to)
                })
            };
            match copied {
                Ok(file) => {
                    let name = f.file_stem().unwrap_or_default().to_string_lossy().replace(['[', ']'], " ");
                    let line = format!("[🎙 {name}]({})\n", attach::link_target(&self.doc.path, &file));
                    self.editor.insert_block(&self.ctx, Self::editor_id(), &mut self.doc.text, &line);
                    self.touched();
                    self.focus_editor = true;
                }
                Err(e) => self.notify(format!("소리 파일을 넣지 못했습니다 — {e:#}")),
            }
        }
    }
}

/// 커서(글자 번호)가 방금 시작한 빈 줄에 있는가: 줄에 아무것도 없거나 목록 말머리뿐이고, 커서가 줄 끝에 있다.
/// 글의 첫 줄은 Enter로 시작한 줄이 아니다.
fn starts_fresh_line(text: &str, chr: usize) -> bool {
    let caret = text.char_indices().nth(chr).map_or(text.len(), |(i, _)| i);
    let start = text[..caret].rfind('\n').map_or(0, |i| i + 1);
    let end = text[caret..].find('\n').map_or(text.len(), |i| caret + i);
    if start == 0 || caret != end {
        return false;
    }
    let line = &text[start..end];
    line.trim().is_empty() || scan::continuation(line).is_some_and(|c| c.empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_like_a_clock() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(59.9), "0:59");
        assert_eq!(clock(192.0), "3:12");
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(clock(-5.0), "0:00");
        // 적은 표시는 편집기가 다시 읽을 수 있어야 한다
        for secs in [0u32, 59, 192, 3723] {
            let stamp = format!("[{}] 말", clock(secs as f64));
            assert_eq!(scan::timestamps(&stamp), [(0..stamp.find(']').unwrap() + 1, secs)]);
        }
    }

    #[test]
    fn only_a_line_just_started_gets_a_time() {
        let at = |text: &str| text.chars().count();
        assert!(starts_fresh_line("첫 줄\n", at("첫 줄\n")));
        assert!(starts_fresh_line("- 하나\n- ", at("- 하나\n- ")), "목록을 이어 가는 줄");
        assert!(starts_fresh_line("- [ ] 하나\n- [ ] ", at("- [ ] 하나\n- [ ] ")));
        assert!(!starts_fresh_line("", 0), "글의 첫 줄은 아니다");
        assert!(!starts_fresh_line("첫 줄\n둘째", at("첫 줄\n둘째")), "이미 글이 있는 줄");
        assert!(starts_fresh_line("첫 줄\n\n셋째", at("첫 줄\n")), "글 가운데에 새로 연 빈 줄");
        // 줄 가운데에서 Enter를 쳐 뒤쪽 글이 내려온 경우는 적지 않는다
        assert!(!starts_fresh_line("앞\n뒤", at("앞\n")));
    }
}
