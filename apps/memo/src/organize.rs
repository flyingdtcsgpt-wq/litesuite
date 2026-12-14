//! AI로 정리: 녹음을 받아써서 요약하고, 결과를 녹음 줄 아래(녹음하며 적은 메모 뒤)에 넣는다.
//!
//! 고른 사람만 쓰는 기능이다. 서비스(받아쓰기·정리)와 키는 이 창에서 정하고 이 PC에만 둔다.
//! 통신은 허브(`lite-hub ai organize`)가 맡는다: 메모장은 허브를 띄워 진행 줄을 읽고, 끝나면 결과 파일을 넣는다.

use crate::Memo;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use suite_core::ai::{self, AiSettings, SummaryKind};
use suite_note::{attach, scan};
use suite_ui::egui;

/// 정리할 녹음.
#[derive(Clone)]
pub(crate) struct Target {
    recording: PathBuf,
    /// 녹음 줄이 있는 메모
    note: PathBuf,
    /// 녹음 줄의 이름
    label: String,
}

/// 허브가 일하는 중.
struct Job {
    target: Target,
    child: Child,
    started: Instant,
    /// 허브가 알려 온 마지막 진행 줄
    progress: Arc<Mutex<String>>,
    /// 허브가 끝나며 남긴 말(오류)
    errors: Arc<Mutex<String>>,
    /// 진행 줄을 다 읽었는가(허브가 끝났다)
    drained: Arc<std::sync::atomic::AtomicBool>,
    out: PathBuf,
    notes: Option<PathBuf>,
}

impl Job {
    fn clean(&self) {
        let _ = std::fs::remove_file(&self.out);
        if let Some(n) = &self.notes {
            let _ = std::fs::remove_file(n);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // 창을 닫으면 허브도 그만둔다
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.clean();
    }
}

#[derive(Default)]
pub(crate) struct Organizer {
    /// 창이 열려 있으면 정리할 녹음
    target: Option<Target>,
    settings: Option<AiSettings>,
    show_keys: bool,
    job: Option<Job>,
    /// 지난번 실패의 까닭(창 안에 보여 준다)
    failed: Option<String>,
}

impl Organizer {
    pub(crate) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// 그만둔다(창을 닫거나 메모장을 끌 때).
    pub(crate) fn cancel(&mut self) {
        self.job = None;
    }
}

impl Memo {
    /// 재생 막대의 "AI로 정리"를 눌렀다: 창을 연다.
    pub(crate) fn organize(&mut self, file: &Path) {
        if let Some(running) = self.organizer.job.as_ref().map(|j| j.target.clone()) {
            if running.recording != file {
                self.notify("다른 녹음을 정리하고 있습니다. 끝난 뒤에 하세요");
            }
            self.organizer.target = Some(running);
            return;
        }
        let label = find_recording(&self.doc.text, &self.doc.path, file).map(|(label, _)| label).unwrap_or_else(|| Memo::title_of(file));
        self.organizer.target = Some(Target { recording: file.to_path_buf(), note: self.doc.path.clone(), label });
        self.organizer.settings = Some(AiSettings::load());
        self.organizer.failed = None;
    }

    /// 허브의 일을 살핀다(프레임마다). 끝났으면 결과를 넣는다.
    pub(crate) fn watch_organize(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.organizer.job else { return };
        let exited = match job.child.try_wait() {
            Ok(Some(status)) => Some(status.success()),
            Ok(None) => None,
            Err(_) => Some(false),
        };
        let Some(ok) = exited.filter(|_| job.drained.load(std::sync::atomic::Ordering::Acquire)) else {
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        };
        let job = self.organizer.job.take().expect("위에서 보았다");
        let result = if ok {
            std::fs::read_to_string(&job.out).map_err(|e| format!("결과를 읽지 못했습니다 — {e}"))
        } else {
            let errors = job.errors.lock().unwrap().clone();
            // 허브는 "오류: …" 한 줄을 남긴다
            let why = errors.lines().rev().find_map(|l| l.strip_prefix("오류: ")).map(str::to_string).unwrap_or_else(|| errors.trim().to_string());
            Err(if why.is_empty() { "허브가 정리를 마치지 못했습니다".into() } else { why })
        };
        match result {
            Ok(block) => {
                self.place_summary(&job.target, &block);
                // 끝났으면 창도 닫는다
                if self.organizer.target.as_ref().is_some_and(|t| t.recording == job.target.recording) {
                    self.organizer.target = None;
                }
            }
            Err(why) => {
                self.notify("AI 정리를 하지 못했습니다");
                self.organizer.failed = Some(why);
                if self.organizer.target.is_none() {
                    self.organizer.target = Some(job.target.clone());
                }
            }
        }
    }

    /// 정리한 글을 녹음 아래(녹음하며 적은 메모 뒤)에 넣는다. 메모를 바꿨으면 그 메모 파일을 고친다.
    fn place_summary(&mut self, target: &Target, block: &str) {
        if target.note == self.doc.path {
            let at = find_recording(&self.doc.text, &target.note, &target.recording).map_or(self.doc.text.len(), |(_, range)| range.end);
            let what = padded(&self.doc.text, at, block);
            self.editor.insert_at(&self.ctx, Memo::editor_id(), &mut self.doc.text, at, &what);
            self.touched();
            self.notify("AI 정리를 녹음 아래에 넣었습니다");
            return;
        }
        let written = std::fs::read_to_string(&target.note).map_err(anyhow::Error::from).and_then(|mut text| {
            let at = find_recording(&text, &target.note, &target.recording).map_or(text.len(), |(_, range)| range.end);
            let what = padded(&text, at, block);
            text.insert_str(at, &what);
            suite_core::fsutil::atomic_write(&target.note, text.as_bytes())
        });
        match written {
            Ok(()) => self.notify(format!("AI 정리를 '{}'에 넣었습니다", Memo::title_of(&target.note))),
            Err(_) => {
                // 메모가 없어졌으면 잃지 않게 클립보드에 둔다
                self.ctx.copy_text(block.to_string());
                self.notify("녹음이 있던 메모를 찾지 못해 정리한 글을 클립보드에 복사했습니다");
            }
        }
    }

    fn start_organize(&mut self, target: Target) -> anyhow::Result<()> {
        let settings = self.organizer.settings.clone().unwrap_or_default();
        settings.check()?;
        settings.save()?;
        let hub = ai::hub_exe()?;
        // 녹음하며 적은 메모를 함께 보낸다(무엇이 중요했는지 알려 준다)
        let notes_text = if target.note == self.doc.path { section_notes(&self.doc.text, &target.note, &target.recording) } else { String::new() };
        let stamp = format!("{}-{}", std::process::id(), chrono::Local::now().format("%H%M%S%3f"));
        let tmp = std::env::temp_dir();
        let out = tmp.join(format!("litesuite-ai-{stamp}.md"));
        let notes = if notes_text.trim().is_empty() {
            None
        } else {
            let p = tmp.join(format!("litesuite-ai-notes-{stamp}.txt"));
            std::fs::write(&p, &notes_text)?;
            Some(p)
        };
        let mut child = Command::new(&hub)
            .args(ai::organize_args(&target.recording, &out, notes.as_deref(), &target.label))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| anyhow::anyhow!("허브를 띄우지 못했습니다 — {e}"))?;
        let progress = Arc::new(Mutex::new("시작하는 중".to_string()));
        let errors = Arc::new(Mutex::new(String::new()));
        let drained = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        {
            let (progress, errors, drained, ctx) = (progress.clone(), errors.clone(), drained.clone(), self.ctx.clone());
            std::thread::Builder::new().name("AI 정리".into()).spawn(move || {
                if let Some(stdout) = stdout {
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                        if let Some(p) = line.strip_prefix(ai::PROGRESS) {
                            *progress.lock().unwrap() = p.to_string();
                            ctx.request_repaint();
                        }
                    }
                }
                if let Some(mut stderr) = stderr {
                    let mut s = String::new();
                    let _ = stderr.read_to_string(&mut s);
                    *errors.lock().unwrap() = s;
                }
                drained.store(true, std::sync::atomic::Ordering::Release);
                ctx.request_repaint();
            })?;
        }
        self.organizer.job = Some(Job { target, child, started: Instant::now(), progress, errors, drained, out, notes });
        self.organizer.failed = None;
        Ok(())
    }

    /// "AI로 정리" 창.
    pub(crate) fn organize_window(&mut self, ctx: &egui::Context) {
        let Some(target) = self.organizer.target.clone() else { return };
        let mut open = true;
        let (mut start, mut stop, mut close) = (false, false, false);
        let running = self.organizer.job.as_ref().map(|j| (j.progress.lock().unwrap().clone(), j.started.elapsed()));
        let length = self.deck.length(&target.recording);
        egui::Window::new("✨ AI로 정리").collapsible(false).resizable(false).default_width(460.0).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).open(&mut open).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&target.label).strong());
                if let Some(secs) = length {
                    ui.weak(crate::record::clock(secs));
                }
            });
            ui.weak("녹음을 받아쓰고, 중요한 것·정한 것·할 일로 정리해 녹음 아래에 넣습니다. 녹음하며 적은 메모도 함께 참고합니다.");
            ui.add_space(4.0);

            if let Some((progress, elapsed)) = &running {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(progress_text(progress));
                    ui.weak(crate::record::clock(elapsed.as_secs_f64()));
                });
                ui.weak("창을 닫아도 그만둡니다. 메모는 계속 쓸 수 있습니다.");
                stop = ui.button("그만두기").clicked();
                return;
            }

            let settings = self.organizer.settings.get_or_insert_with(AiSettings::load);
            let problem = settings.check().err().map(|e| e.to_string());
            egui::CollapsingHeader::new("서비스 설정").default_open(problem.is_some()).show(ui, |ui| {
                service_settings(ui, settings, &mut self.organizer.show_keys);
            });
            ui.add_space(4.0);
            if problem.is_none() {
                ui.weak(format!("보내는 곳: {} (녹음과 받아쓴 글)", settings.destinations().join(", ")));
            }
            if let Some(why) = self.organizer.failed.as_ref().or(problem.as_ref()) {
                ui.colored_label(ui.visuals().warn_fg_color, why);
            }
            ui.horizontal(|ui| {
                start = ui.add_enabled(problem.is_none(), egui::Button::new("✨ 정리 시작")).clicked();
                close = ui.button("닫기").clicked();
            });
        });
        if stop {
            self.organizer.cancel();
            self.notify("AI 정리를 그만두었습니다");
        }
        if start {
            if let Err(e) = self.start_organize(target) {
                self.organizer.failed = Some(format!("{e:#}"));
            }
        }
        if close || !open {
            if self.organizer.busy() && !open {
                self.organizer.cancel();
                self.notify("AI 정리를 그만두었습니다");
            }
            // 고친 설정은 정리를 시작할 때 저장한다. 닫기만 해도 남기고 싶은 것(키)이 있으니 여기서도 저장한다
            if let Some(s) = &self.organizer.settings {
                let _ = s.save();
            }
            self.organizer.target = None;
        }
    }
}

fn progress_text(p: &str) -> String {
    match p {
        "정리" => "받아쓴 글을 정리하는 중…".into(),
        "끝" => "마무리하는 중…".into(),
        p if p.starts_with("받아쓰기") => format!("{p} 받아쓰는 중…").replacen("받아쓰기 ", "", 1),
        p => format!("{p}…"),
    }
}

/// 서비스 고르기와 주소·모델·키 칸.
fn service_settings(ui: &mut egui::Ui, s: &mut AiSettings, show_keys: &mut bool) {
    egui::Grid::new("ai_services").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
        ui.label("받아쓰기");
        let current = ai::TRANSCRIBE_PRESETS.iter().find(|p| p.1 == s.transcribe.base_url.trim()).map_or("직접 입력", |p| p.0);
        egui::ComboBox::from_id_salt("ai_transcribe").selected_text(current).show_ui(ui, |ui| {
            for (name, url, model, _) in ai::TRANSCRIBE_PRESETS {
                if ui.selectable_label(current == *name, *name).clicked() {
                    s.transcribe.base_url = url.to_string();
                    s.transcribe.model = model.to_string();
                }
            }
            let _ = ui.selectable_label(current == "직접 입력", "직접 입력(OpenAI 호환)");
        });
        ui.end_row();
        endpoint(ui, &mut s.transcribe.base_url, &mut s.transcribe.model, &mut s.transcribe.key, show_keys);

        ui.label("정리");
        let current = match s.summarize.kind {
            SummaryKind::Off => "하지 않음 (받아쓰기만)",
            SummaryKind::Claude => "Claude",
            kind => ai::SUMMARY_PRESETS.iter().find(|p| p.1 == kind && p.2 == s.summarize.base_url.trim()).map_or("직접 입력", |p| p.0),
        };
        egui::ComboBox::from_id_salt("ai_summarize").selected_text(current).show_ui(ui, |ui| {
            for (name, kind, url, model) in ai::SUMMARY_PRESETS {
                if ui.selectable_label(current == *name, *name).clicked() {
                    s.summarize.kind = *kind;
                    s.summarize.base_url = url.to_string();
                    s.summarize.model = model.to_string();
                }
            }
            if ui.selectable_label(current == "직접 입력", "직접 입력(OpenAI 호환)").clicked() && s.summarize.kind == SummaryKind::Off {
                s.summarize.kind = SummaryKind::OpenAi;
            }
            if ui.selectable_label(s.summarize.kind == SummaryKind::Off, "하지 않음 (받아쓰기만)").clicked() {
                s.summarize.kind = SummaryKind::Off;
            }
        });
        ui.end_row();
        if s.summarize.kind != SummaryKind::Off {
            endpoint(ui, &mut s.summarize.base_url, &mut s.summarize.model, &mut s.summarize.key, show_keys);
        }

        ui.label("언어");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut s.language).desired_width(48.0).hint_text("자동"));
            ui.weak("ko, en, ja … (비우면 알아서)");
        });
        ui.end_row();
        ui.label("덧붙일 말");
        ui.add(egui::TextEdit::singleline(&mut s.instructions).desired_width(300.0).hint_text("예: 회의록 꼴로, 용어는 영어 그대로"));
        ui.end_row();
    });
    ui.weak(if cfg!(windows) { "키는 이 PC에만, 이 사용자 계정으로 암호화해 둡니다(동기화되지 않습니다)." } else { "키는 이 PC에만, 나만 읽을 수 있는 파일에 둡니다(동기화되지 않습니다)." });
}

fn endpoint(ui: &mut egui::Ui, url: &mut String, model: &mut String, key: &mut ai::Secret, show_keys: &mut bool) {
    ui.weak("  주소");
    ui.add(egui::TextEdit::singleline(url).desired_width(300.0));
    ui.end_row();
    ui.weak("  모델");
    ui.add(egui::TextEdit::singleline(model).desired_width(300.0));
    ui.end_row();
    ui.weak("  키");
    ui.horizontal(|ui| {
        let hint = if ai::is_local(url) { "이 PC의 서버는 없어도 됩니다" } else { "서비스에서 받은 API 키" };
        ui.add(egui::TextEdit::singleline(&mut key.0).password(!*show_keys).desired_width(264.0).hint_text(hint));
        if ui.selectable_label(*show_keys, "👁").on_hover_text("키 보이기").clicked() {
            *show_keys = !*show_keys;
        }
    });
    ui.end_row();
}

// ───────────────────────── 메모 속 자리 ─────────────────────────

/// 녹음 줄을 찾는다: (녹음 줄의 이름, 녹음 줄 다음부터 그 녹음의 구역 끝까지의 바이트 범위).
/// 구역은 다음 녹음 줄이나 앞서 넣은 AI 정리 앞에서 끝난다.
fn find_recording(text: &str, note: &Path, recording: &Path) -> Option<(String, std::ops::Range<usize>)> {
    let lines = scan::lines(text);
    let at = lines.iter().position(|l| matches!(l.kind, scan::Kind::Audio { target, .. } if attach::resolve(note, target) == recording))?;
    let label = match lines[at].kind {
        scan::Kind::Audio { label, .. } => label.trim_start_matches('🎙').trim().to_string(),
        _ => unreachable!(),
    };
    let from = (lines[at].end() + 1).min(text.len());
    let end = lines[at + 1..]
        .iter()
        .find(|l| matches!(l.kind, scan::Kind::Audio { .. }) || (matches!(l.kind, scan::Kind::Heading(_)) && l.text.contains("✨ AI 정리")))
        .map_or(text.len(), |l| l.start);
    Some((label, from..end.max(from)))
}

/// 녹음하며 적은 메모(녹음 줄 아래 그 녹음의 구역).
fn section_notes(text: &str, note: &Path, recording: &Path) -> String {
    let Some((_, range)) = find_recording(text, note, recording) else { return String::new() };
    let notes = text[range].trim();
    // 아주 긴 메모는 앞쪽만(정리에 쓰는 참고일 뿐이다)
    notes.chars().take(20_000).collect()
}

/// `at` 자리에 넣을 글: 앞뒤 글과 빈 줄 하나로 떨어지게 한다.
fn padded(text: &str, at: usize, block: &str) -> String {
    let before = &text[..at];
    let lead = if before.is_empty() || before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let mut out = format!("{lead}{}\n", block.trim_end());
    if at < text.len() {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_goes_after_what_was_written_during_the_recording() {
        let note = Path::new("/w/메모.md");
        let rec = Path::new("/w/첨부/녹음-1.wav");
        let text = "회의\n[🎙 녹음 2026-12-14 10:00](첨부/녹음-1.wav)\n[0:00] 예산 중요\n[0:30] 일정\n[🎙 다른 녹음](첨부/녹음-2.wav)\n끝";
        let (label, range) = find_recording(text, note, rec).unwrap();
        assert_eq!(label, "녹음 2026-12-14 10:00");
        assert_eq!(&text[range.clone()], "[0:00] 예산 중요\n[0:30] 일정\n");
        assert_eq!(section_notes(text, note, rec), "[0:00] 예산 중요\n[0:30] 일정");
        let block = "#### ✨ AI 정리 · 녹음\n**요약**\n회의\n";
        let mut out = text.to_string();
        out.insert_str(range.end, &padded(text, range.end, block));
        assert!(out.contains("[0:30] 일정\n\n#### ✨ AI 정리 · 녹음\n**요약**\n회의\n\n[🎙 다른 녹음]"), "{out}");

        // 다시 정리하면 앞서 넣은 정리 앞에(새것이 위로), 참고 메모에는 앞선 정리가 섞이지 않는다
        let (_, again) = find_recording(&out, note, rec).unwrap();
        assert_eq!(&out[again.clone()], "[0:00] 예산 중요\n[0:30] 일정\n\n");
        // 녹음이 끝에 있고 메모가 없을 때
        let last = "[🎙 녹음](첨부/녹음-1.wav)";
        let (_, r) = find_recording(last, note, rec).unwrap();
        assert_eq!(r, last.len()..last.len());
        assert_eq!(padded(last, r.end, block), format!("\n\n{block}"));
        assert!(find_recording("없음", note, rec).is_none());
    }

    #[test]
    fn progress_lines_read_naturally() {
        assert_eq!(progress_text("받아쓰기 2/5"), "2/5 받아쓰는 중…");
        assert_eq!(progress_text("정리"), "받아쓴 글을 정리하는 중…");
    }
}
