//! 미디어 변환 창: 파일 목록 + 방식(변환 / 자르기 / 이어붙이기)별 설정 + 진행 표시.

use crate::ff::{self, ConvertOpts, Job, Preset, Probe};
use egui::{pos2, vec2, Color32, Rect, Sense, Stroke};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use suite_core::{catalog::MEDIA_EXTS, fsutil, settings};
use suite_ui::{dialog, egui, Toast};

const ID: &str = "media";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Mode {
    Convert,
    Cut,
    Join,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct MediaSettings {
    mode: Mode,
    opts: ConvertOpts,
    /// None이면 원본과 같은 폴더
    out_dir: Option<PathBuf>,
    cut_merge: bool,
}

impl Default for MediaSettings {
    fn default() -> Self {
        MediaSettings { mode: Mode::Convert, opts: ConvertOpts::default(), out_dir: None, cut_merge: false }
    }
}

#[derive(Clone, PartialEq)]
enum Status {
    Ready,
    Queued,
    Running,
    Done(Vec<PathBuf>),
    Failed(String),
    Cancelled,
}

struct Item {
    path: PathBuf,
    probe: Option<Result<Probe, String>>,
    status: Status,
    progress: f32,
}

impl Item {
    fn probe(&self) -> Option<&Probe> {
        self.probe.as_ref().and_then(|p| p.as_ref().ok())
    }
}

/// 연속 실행할 ffmpeg 작업 묶음(하나의 목록 항목 또는 이어붙이기 하나)
struct Task {
    item: Option<usize>,
    jobs: Vec<Job>,
}

enum Msg {
    Progress(usize, f32),
    Done(usize, Result<Vec<PathBuf>, String>),
    Finished,
}

struct Worker {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    tasks: Vec<Option<usize>>,
    current: usize,
    progress: f32,
    outputs: Vec<PathBuf>,
    errors: usize,
    last_error: Option<String>,
}

pub struct App {
    settings: MediaSettings,
    items: Vec<Item>,
    probe_tx: Sender<(PathBuf, Result<Probe, String>)>,
    probe_rx: Receiver<(PathBuf, Result<Probe, String>)>,
    ffmpeg: Option<PathBuf>,
    ffprobe: Option<PathBuf>,
    worker: Option<Worker>,
    selected: Option<usize>,
    // 자르기
    pos: f64,
    mark_in: Option<f64>,
    segments: Vec<(f64, f64)>,
    time_text: String,
    preview: Option<(PathBuf, f64, egui::TextureHandle)>,
    preview_want: Option<(PathBuf, f64, Instant)>,
    preview_busy: bool,
    preview_tx: Sender<(PathBuf, f64, Option<image::RgbaImage>)>,
    preview_rx: Receiver<(PathBuf, f64, Option<image::RgbaImage>)>,
    // 이어붙이기
    join_name: String,
    preset_name: String,
    last_outputs: Vec<PathBuf>,
    toast: Toast,
}

impl App {
    pub fn new(_ctx: &egui::Context, files: Vec<PathBuf>) -> App {
        let (probe_tx, probe_rx) = channel();
        let (preview_tx, preview_rx) = channel();
        let mut app = App {
            settings: settings::load(ID),
            items: vec![],
            probe_tx,
            probe_rx,
            ffmpeg: suite_core::engines::ffmpeg(),
            ffprobe: suite_core::engines::ffprobe(),
            worker: None,
            selected: None,
            pos: 0.0,
            mark_in: None,
            segments: vec![],
            time_text: String::new(),
            preview: None,
            preview_want: None,
            preview_busy: false,
            preview_tx,
            preview_rx,
            join_name: String::new(),
            preset_name: String::new(),
            last_outputs: vec![],
            toast: Toast::default(),
        };
        app.add_files(files);
        app
    }

    fn add_files(&mut self, files: Vec<PathBuf>) {
        for f in files {
            let f = std::path::absolute(&f).unwrap_or(f);
            if f.is_dir() {
                let mut inner = fsutil::list_files_with_ext(&f, MEDIA_EXTS);
                inner.sort_by(|a, b| fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
                self.add_files(inner);
                continue;
            }
            if self.items.iter().any(|i| i.path == f) {
                continue;
            }
            let probe = match &self.ffprobe {
                Some(fp) => {
                    let (fp, tx, p) = (fp.clone(), self.probe_tx.clone(), f.clone());
                    std::thread::spawn(move || {
                        let r = ff::probe(&fp, &p).map_err(|e| format!("{e:#}"));
                        let _ = tx.send((p, r));
                    });
                    None
                }
                None => Some(Err("FFmpeg(ffprobe)가 없어 정보를 읽지 못했습니다".into())),
            };
            self.items.push(Item { path: f, probe, status: Status::Ready, progress: 0.0 });
        }
        if self.selected.is_none() && !self.items.is_empty() {
            self.select(0);
        }
    }

    fn select(&mut self, i: usize) {
        if self.selected != Some(i) {
            self.selected = Some(i);
            self.pos = 0.0;
            self.mark_in = None;
            self.segments.clear();
            self.time_text = ff::fmt_time(0.0, true);
            self.request_preview();
        }
    }

    fn busy(&self) -> bool {
        self.worker.is_some()
    }

    fn out_dir_for(&self, input: &Path) -> PathBuf {
        self.settings.out_dir.clone().unwrap_or_else(|| input.parent().map(Path::to_path_buf).unwrap_or_default())
    }

    fn out_path(&self, input: &Path, suffix: &str, ext: &str) -> PathBuf {
        let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "결과".into());
        let mut p = self.out_dir_for(input).join(format!("{stem}{suffix}.{ext}"));
        if p == input {
            p = p.with_file_name(format!("{stem} (변환).{ext}"));
        }
        fsutil::unique_path(&p)
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((path, r)) = self.probe_rx.try_recv() {
            if let Some(it) = self.items.iter_mut().find(|i| i.path == path) {
                it.probe = Some(r);
            }
            self.request_preview();
        }
        if self.items.iter().any(|i| i.probe.is_none()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        // 미리보기 장면: 위치가 멈추고 잠시 뒤에 하나만 요청
        if let Some((path, at, rgba)) = self.preview_rx.try_recv().ok() {
            self.preview_busy = false;
            if let Some(img) = rgba {
                let tex = suite_ui::texture_from_rgba(ctx, "media-preview", img.width(), img.height(), img.as_raw());
                self.preview = Some((path, at, tex));
            }
        }
        if let Some((path, at, when)) = self.preview_want.clone() {
            if !self.preview_busy && when.elapsed() > Duration::from_millis(180) {
                self.preview_want = None;
                if let Some(ffm) = self.ffmpeg.clone() {
                    self.preview_busy = true;
                    let tx = self.preview_tx.clone();
                    std::thread::spawn(move || {
                        let img = ff::frame_png(&ffm, &path, at, 640).ok().and_then(|b| image::load_from_memory(&b).ok()).map(|i| i.to_rgba8());
                        let _ = tx.send((path, at, img));
                    });
                }
            }
            ctx.request_repaint_after(Duration::from_millis(60));
        }
        if self.preview_busy {
            ctx.request_repaint_after(Duration::from_millis(60));
        }

        let mut finished = false;
        if let Some(w) = &mut self.worker {
            while let Ok(m) = w.rx.try_recv() {
                match m {
                    Msg::Progress(t, f) => {
                        w.current = t;
                        w.progress = f;
                        if let Some(Some(i)) = w.tasks.get(t) {
                            if let Some(it) = self.items.get_mut(*i) {
                                it.status = Status::Running;
                                it.progress = f;
                            }
                        }
                    }
                    Msg::Done(t, r) => {
                        if let Ok(files) = &r {
                            w.outputs.extend(files.iter().cloned());
                        } else {
                            w.errors += 1;
                        }
                        let status = match &r {
                            Ok(files) => Status::Done(files.clone()),
                            Err(e) if e == "취소" => Status::Cancelled,
                            Err(e) => Status::Failed(e.clone()),
                        };
                        if let Some(Some(i)) = w.tasks.get(t) {
                            if let Some(it) = self.items.get_mut(*i) {
                                it.status = status;
                                it.progress = 1.0;
                            }
                        } else if let Err(e) = &r {
                            if e != "취소" {
                                w.last_error = Some(e.clone());
                            }
                        }
                    }
                    Msg::Finished => finished = true,
                }
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if finished {
            let w = self.worker.take().unwrap();
            for it in &mut self.items {
                if it.status == Status::Queued || it.status == Status::Running {
                    it.status = Status::Cancelled;
                }
            }
            let msg = if w.cancel.load(Ordering::Relaxed) {
                "취소했습니다".to_string()
            } else if let Some(e) = &w.last_error {
                e.clone()
            } else if w.errors > 0 {
                format!("완료 {}개 · 실패 {}개", w.outputs.len(), w.errors)
            } else {
                format!("완료: 파일 {}개", w.outputs.len())
            };
            self.toast.show(ctx, msg);
            self.last_outputs = w.outputs;
        }
    }

    fn request_preview(&mut self) {
        let Some(it) = self.selected.and_then(|i| self.items.get(i)) else { return };
        if it.probe().is_some_and(|p| p.video().is_some()) && self.settings.mode == Mode::Cut {
            self.preview_want = Some((it.path.clone(), self.pos, Instant::now()));
        }
    }

    fn start(&mut self, tasks: Vec<Task>) {
        let Some(ffm) = self.ffmpeg.clone() else { return };
        if tasks.is_empty() {
            return;
        }
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let index: Vec<Option<usize>> = tasks.iter().map(|t| t.item).collect();
        for t in &tasks {
            if let Some(i) = t.item {
                self.items[i].status = Status::Queued;
                self.items[i].progress = 0.0;
            }
        }
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            for (ti, task) in tasks.into_iter().enumerate() {
                if c2.load(Ordering::Relaxed) {
                    let _ = tx.send(Msg::Done(ti, Err("취소".into())));
                    continue;
                }
                let n = task.jobs.len().max(1) as f32;
                let mut outs = vec![];
                let mut result = Ok(());
                for (ji, job) in task.jobs.iter().enumerate() {
                    let _ = tx.send(Msg::Progress(ti, ji as f32 / n));
                    let r = ff::run(&ffm, job, &c2, |f| {
                        let _ = tx.send(Msg::Progress(ti, (ji as f32 + f) / n));
                    });
                    match r {
                        Ok(()) => {
                            if !job.label.starts_with('~') {
                                outs.push(job.output.clone());
                            }
                        }
                        Err(e) => {
                            result = Err(format!("{e:#}"));
                            // 중간 파일 정리
                            for j in &task.jobs {
                                for f in &j.cleanup {
                                    let _ = std::fs::remove_file(f);
                                }
                            }
                            break;
                        }
                    }
                }
                let _ = tx.send(Msg::Done(ti, result.map(|_| outs)));
            }
            let _ = tx.send(Msg::Finished);
        });
        self.last_outputs.clear();
        self.worker = Some(Worker { rx, cancel, tasks: index, current: 0, progress: 0.0, outputs: vec![], errors: 0, last_error: None });
    }

    fn start_convert(&mut self) {
        let mut tasks = vec![];
        for (i, it) in self.items.iter().enumerate() {
            let Some(p) = it.probe() else { continue };
            if matches!(it.status, Status::Done(_)) {
                continue;
            }
            let o = &self.settings.opts;
            if !convertible(o.preset, p) {
                continue;
            }
            let out = self.out_path(&it.path, "", o.preset.ext(p));
            let dur = if o.end > o.start { o.end - o.start } else { (p.duration - o.start).max(0.1) };
            let job = Job { label: ff::file_name(&it.path), args: ff::convert_args(&it.path, &out, p, o), output: out, duration: dur, cleanup: vec![] };
            tasks.push(Task { item: Some(i), jobs: vec![job] });
        }
        if tasks.is_empty() {
            self.toast.show_text("변환할 파일이 없습니다(소리/영상이 없는 파일은 건너뜁니다)");
        }
        self.start(tasks);
    }

    fn start_cut(&mut self) {
        let Some(i) = self.selected else { return };
        let Some(it) = self.items.get(i) else { return };
        let Some(p) = it.probe() else { return };
        let mut segs = self.segments.clone();
        if segs.is_empty() {
            if let Some(a) = self.mark_in {
                segs.push((a, p.duration));
            }
        }
        if segs.is_empty() {
            return;
        }
        let ext = it.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "mkv".into());
        let mut jobs = vec![];
        if self.settings.cut_merge && segs.len() > 1 {
            let tmp_dir = self.out_dir_for(&it.path);
            let mut parts = vec![];
            for (k, (a, b)) in segs.iter().enumerate() {
                let part = tmp_dir.join(format!(".litesuite-cut-{}-{k}.{ext}", std::process::id()));
                jobs.push(Job { label: format!("~구간 {}", k + 1), args: ff::cut_args(&it.path, &part, *a, *b), output: part.clone(), duration: (b - a).max(0.1), cleanup: vec![] });
                parts.push(part);
            }
            let list = tmp_dir.join(format!(".litesuite-cut-{}.txt", std::process::id()));
            if let Err(e) = std::fs::write(&list, ff::concat_list(&parts)) {
                self.toast.show_text(format!("임시 파일을 쓰지 못했습니다: {e}"));
                return;
            }
            let out = self.out_path(&it.path, " (구간 합침)", &ext);
            let total: f64 = segs.iter().map(|(a, b)| b - a).sum();
            let mut cleanup = parts.clone();
            cleanup.push(list.clone());
            jobs.push(Job { label: "합치기".into(), args: ff::concat_args(&list, &out), output: out, duration: total.max(0.1), cleanup });
        } else {
            for (k, (a, b)) in segs.iter().enumerate() {
                let out = self.out_path(&it.path, &format!(" (구간{})", k + 1), &ext);
                jobs.push(Job { label: format!("구간 {}", k + 1), args: ff::cut_args(&it.path, &out, *a, *b), output: out, duration: (b - a).max(0.1), cleanup: vec![] });
            }
        }
        self.start(vec![Task { item: Some(i), jobs }]);
    }

    fn join_problem(&self) -> Option<String> {
        if self.items.len() < 2 {
            return Some("이어붙일 파일을 두 개 이상 넣으세요".into());
        }
        if self.items.iter().any(|i| i.probe.is_none()) {
            return Some("파일 정보를 읽는 중…".into());
        }
        let probes: Vec<(&Path, &Probe)> = self.items.iter().filter_map(|i| i.probe().map(|p| (i.path.as_path(), p))).collect();
        if probes.len() != self.items.len() {
            return Some("읽지 못한 파일이 있습니다. 목록에서 빼 주세요".into());
        }
        ff::concat_problem(&probes)
    }

    fn start_join(&mut self) {
        let first = &self.items[0].path;
        let ext = first.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "mkv".into());
        let dir = self.out_dir_for(first);
        let name = if self.join_name.trim().is_empty() { format!("{} (이어붙임)", first.file_stem().unwrap_or_default().to_string_lossy()) } else { settings::sanitize_name(self.join_name.trim()) };
        let out = fsutil::unique_path(&dir.join(format!("{name}.{ext}")));
        let files: Vec<PathBuf> = self.items.iter().map(|i| i.path.clone()).collect();
        let list = dir.join(format!(".litesuite-join-{}.txt", std::process::id()));
        if let Err(e) = std::fs::write(&list, ff::concat_list(&files)) {
            self.toast.show_text(format!("임시 파일을 쓰지 못했습니다: {e}"));
            return;
        }
        let total: f64 = self.items.iter().filter_map(|i| i.probe().map(|p| p.duration)).sum();
        let job = Job { label: "이어붙이기".into(), args: ff::concat_args(&list, &out), output: out, duration: total.max(0.1), cleanup: vec![list] };
        self.start(vec![Task { item: None, jobs: vec![job] }]);
    }

    fn engine_banner(&mut self, ui: &mut egui::Ui) {
        if self.ffmpeg.is_some() && self.ffprobe.is_some() {
            return;
        }
        let ctx = ui.ctx().clone();
        egui::Panel::top("engine").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(Color32::from_rgb(240, 190, 80), "⚠ FFmpeg 엔진이 없습니다 — 변환하려면 먼저 설치하세요.");
                if ui.button("허브에서 FFmpeg 설치").clicked() {
                    let r = suite_core::handoff::launch("hub", &["engine".into(), "install".into(), "ffmpeg".into(), "--gui".into()]);
                    self.toast.show(&ctx, r.map(|_| "허브를 열었습니다. 설치가 끝나면 '다시 찾기'를 누르세요.".into()).unwrap_or_else(|e| format!("{e:#}")));
                }
                if ui.button("다시 찾기").clicked() {
                    self.ffmpeg = suite_core::engines::ffmpeg();
                    self.ffprobe = suite_core::engines::ffprobe();
                    let files: Vec<PathBuf> = self.items.drain(..).map(|i| i.path).collect();
                    self.selected = None;
                    self.add_files(files);
                }
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!self.busy(), |ui| {
                    let before = self.settings.mode;
                    ui.selectable_value(&mut self.settings.mode, Mode::Convert, "🔄 변환");
                    ui.selectable_value(&mut self.settings.mode, Mode::Cut, "✂ 자르기");
                    ui.selectable_value(&mut self.settings.mode, Mode::Join, "🔗 이어붙이기");
                    if before != self.settings.mode {
                        self.request_preview();
                    }
                    ui.separator();
                    if ui.button("➕ 파일 추가").clicked() {
                        let files = dialog::pick_files(&[("영상·음악", MEDIA_EXTS)]);
                        self.add_files(files);
                    }
                    if ui.button("목록 비우기").clicked() {
                        self.items.clear();
                        self.selected = None;
                        self.preview = None;
                    }
                    ui.separator();
                    ui.label("저장 위치:");
                    let label = match &self.settings.out_dir {
                        Some(d) => d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| d.display().to_string()),
                        None => "원본과 같은 폴더".into(),
                    };
                    egui::ComboBox::from_id_salt("outdir").selected_text(label).show_ui(ui, |ui| {
                        if ui.selectable_label(self.settings.out_dir.is_none(), "원본과 같은 폴더").clicked() {
                            self.settings.out_dir = None;
                        }
                        if ui.button("폴더 고르기…").clicked() {
                            if let Some(d) = dialog::pick_folder() {
                                self.settings.out_dir = Some(d);
                            }
                        }
                    });
                });
            });
        });
    }

    fn file_list(&mut self, ui: &mut egui::Ui) {
        if self.items.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.heading("영상·음악 파일을 끌어다 놓으세요");
                ui.weak("폴더를 놓으면 안의 미디어 파일을 모두 담습니다");
            });
            return;
        }
        let join = self.settings.mode == Mode::Join;
        let mut remove = None;
        let mut swap = None;
        let mut select = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (i, it) in self.items.iter().enumerate() {
                let sel = self.selected == Some(i);
                let frame = egui::Frame::NONE
                    .fill(if sel && self.settings.mode == Mode::Cut { ui.visuals().selection.bg_fill.gamma_multiply(0.35) } else { Color32::TRANSPARENT })
                    .inner_margin(egui::Margin::symmetric(6, 4));
                frame.show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if join {
                                ui.weak(format!("{}.", i + 1));
                            }
                            ui.vertical(|ui| {
                                let name = egui::RichText::new(ff::file_name(&it.path)).strong();
                                if ui.add(egui::Label::new(name).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    select = Some(i);
                                }
                                match &it.probe {
                                    None => {
                                        ui.weak("정보 읽는 중…");
                                    }
                                    Some(Ok(p)) => {
                                        ui.weak(p.summary());
                                    }
                                    Some(Err(e)) => {
                                        ui.colored_label(Color32::from_rgb(230, 110, 100), e);
                                    }
                                }
                                match &it.status {
                                    Status::Ready => {}
                                    Status::Queued => {
                                        ui.weak("대기");
                                    }
                                    Status::Running => {
                                        ui.add(egui::ProgressBar::new(it.progress).show_percentage().desired_width(260.0));
                                    }
                                    Status::Done(files) => {
                                        ui.horizontal(|ui| {
                                            ui.colored_label(Color32::from_rgb(110, 200, 120), format!("✔ {}", files.iter().map(|f| ff::file_name(f)).collect::<Vec<_>>().join(", ")));
                                            if let Some(f) = files.first() {
                                                if ui.small_button("폴더 열기").clicked() {
                                                    suite_ui::reveal(f);
                                                }
                                            }
                                        });
                                    }
                                    Status::Failed(e) => {
                                        ui.colored_label(Color32::from_rgb(230, 110, 100), format!("✖ {e}"));
                                    }
                                    Status::Cancelled => {
                                        ui.weak("취소됨");
                                    }
                                }
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if !self.worker.is_some() {
                                    if ui.small_button("✖").on_hover_text("목록에서 빼기").clicked() {
                                        remove = Some(i);
                                    }
                                    if join {
                                        if ui.add_enabled(i + 1 < self.items.len(), egui::Button::new("⏷").small()).clicked() {
                                            swap = Some((i, i + 1));
                                        }
                                        if ui.add_enabled(i > 0, egui::Button::new("⏶").small()).clicked() {
                                            swap = Some((i - 1, i));
                                        }
                                    }
                                }
                            });
                        });
                });
                ui.separator();
            }
        });
        if let Some((a, b)) = swap {
            self.items.swap(a, b);
        }
        if let Some(i) = remove {
            self.items.remove(i);
            if self.selected == Some(i) {
                self.selected = None;
                self.preview = None;
                if !self.items.is_empty() {
                    self.select(i.min(self.items.len() - 1));
                }
            } else if let Some(s) = self.selected {
                if s > i {
                    self.selected = Some(s - 1);
                }
            }
        }
        if let Some(i) = select {
            self.select(i);
        }
    }

    fn convert_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("변환");
        ui.add_space(4.0);
        let o = &mut self.settings.opts;
        egui::ComboBox::from_id_salt("preset").width(ui.available_width()).selected_text(o.preset.label()).show_ui(ui, |ui| {
            for p in Preset::ALL {
                ui.selectable_value(&mut o.preset, p, p.label());
            }
        });
        ui.add_space(6.0);
        let copy = o.preset.is_copy();
        ui.add_enabled_ui(!copy && !matches!(o.preset, Preset::Flac | Preset::Wav), |ui| {
            ui.horizontal(|ui| {
                ui.label("품질");
                ui.selectable_value(&mut o.quality, 0, "높음");
                ui.selectable_value(&mut o.quality, 1, "보통");
                ui.selectable_value(&mut o.quality, 2, "작게");
            });
        });
        ui.add_enabled_ui(!copy && !o.preset.audio_only() && o.preset != Preset::Gif, |ui| {
            ui.horizontal(|ui| {
                ui.label("크기");
                egui::ComboBox::from_id_salt("height")
                    .selected_text(if o.max_height == 0 { "원본".to_string() } else { format!("{}p 이하", o.max_height) })
                    .show_ui(ui, |ui| {
                        for h in [0u32, 2160, 1440, 1080, 720, 480] {
                            ui.selectable_value(&mut o.max_height, h, if h == 0 { "원본".to_string() } else { format!("{h}p 이하") });
                        }
                    });
            });
        });
        ui.add_space(4.0);
        ui.add_enabled_ui(!copy, |ui| {
            ui.checkbox(&mut o.normalize, "음량 평준화 (작은 소리·큰 소리 고르게)");
            ui.checkbox(&mut o.denoise_audio, "잡음 제거 — 소리 (웅웅·쉬익)");
            ui.add_enabled_ui(!o.preset.audio_only(), |ui| {
                ui.checkbox(&mut o.denoise_video, "잡음 제거 — 영상 (자글자글)");
            });
        });
        if copy {
            ui.weak("무손실 방식은 다시 압축하지 않아 빠르지만, 크기·필터를 바꿀 수 없습니다.");
        }
        ui.add_space(4.0);
        ui.collapsing("구간만 변환", |ui| {
            let o = &mut self.settings.opts;
            time_field(ui, "시작", &mut o.start);
            time_field(ui, "끝", &mut o.end);
            ui.weak("끝이 0이면 파일 끝까지");
        });
        ui.separator();
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("presets").selected_text("프리셋").show_ui(ui, |ui| {
                for name in settings::list_presets(ID) {
                    if ui.button(&name).clicked() {
                        if let Ok(p) = settings::load_preset::<ConvertOpts>(ID, &name) {
                            self.settings.opts = p;
                            self.preset_name = name;
                        }
                    }
                }
            });
            ui.add(egui::TextEdit::singleline(&mut self.preset_name).hint_text("이름").desired_width(90.0));
            if ui.button("저장").clicked() && !self.preset_name.trim().is_empty() {
                let msg = match settings::save_preset(ID, &self.preset_name, &self.settings.opts) {
                    Ok(()) => format!("프리셋 '{}' 저장됨(동기화 대상)", self.preset_name),
                    Err(e) => format!("저장 실패: {e:#}"),
                };
                self.toast.show_text(msg);
            }
        });
        ui.separator();
        let preset = self.settings.opts.preset;
        let n = self.items.iter().filter(|i| i.probe().is_some_and(|p| convertible(preset, p)) && !matches!(i.status, Status::Done(_))).count();
        let skipped = self.items.iter().filter(|i| i.probe().is_some_and(|p| !convertible(preset, p))).count();
        if skipped > 0 {
            ui.weak(format!("이 방식에 맞지 않는 파일 {skipped}개는 건너뜁니다(예: 소리만 있는 파일 → 영상 형식)"));
        }
        let ok = n > 0 && self.ffmpeg.is_some() && !self.busy();
        if ui.add_enabled(ok, egui::Button::new(format!("▶ 변환 시작 ({n}개)")).min_size(vec2(ui.available_width(), 34.0))).clicked() {
            self.start_convert();
        }
        if self.items.iter().any(|i| matches!(i.status, Status::Done(_) | Status::Failed(_) | Status::Cancelled)) && !self.busy() && ui.small_button("완료 표시 지우기(다시 변환)").clicked() {
            for it in &mut self.items {
                it.status = Status::Ready;
            }
        }
    }

    fn cut_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("무손실 자르기");
        let Some(i) = self.selected.filter(|i| *i < self.items.len()) else {
            ui.weak("왼쪽 목록에서 파일을 고르세요");
            return;
        };
        let Some(p) = self.items[i].probe().cloned() else {
            ui.weak("파일 정보를 읽는 중이거나 읽지 못했습니다");
            return;
        };
        ui.label(ff::file_name(&self.items[i].path));
        let dur = p.duration.max(0.0);
        let path = self.items[i].path.clone();

        // 장면 미리보기
        if p.video().is_some() {
            let w = ui.available_width();
            let h = w * 9.0 / 16.0;
            let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            ui.painter().rect_filled(r, 4.0, Color32::BLACK);
            if let Some((pp, _, tex)) = &self.preview {
                if *pp == path {
                    let s = tex.resolution_vec2();
                    let k = (r.width() / s.x).min(r.height() / s.y);
                    let ir = Rect::from_center_size(r.center(), s * k);
                    ui.painter().image(tex.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
            }
            if self.preview_busy || self.preview_want.is_some() {
                ui.put(Rect::from_center_size(r.right_top() + vec2(-14.0, 14.0), vec2(16.0, 16.0)), egui::Spinner::new());
            }
        }

        // 타임라인
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click_and_drag());
        let painter = ui.painter_at(r);
        let track = Rect::from_min_max(pos2(r.left() + 4.0, r.center().y - 5.0), pos2(r.right() - 4.0, r.center().y + 5.0));
        painter.rect_filled(track, 3.0, ui.visuals().widgets.inactive.bg_fill);
        let x_of = |t: f64| track.left() + (if dur > 0.0 { (t / dur) as f32 } else { 0.0 }) * track.width();
        for (a, b) in &self.segments {
            painter.rect_filled(Rect::from_min_max(pos2(x_of(*a), track.top() - 4.0), pos2(x_of(*b), track.bottom() + 4.0)), 2.0, Color32::from_rgb(80, 160, 240));
        }
        if let Some(a) = self.mark_in {
            let xa = x_of(a);
            painter.rect_filled(Rect::from_min_max(pos2(xa, track.top() - 4.0), pos2(x_of(self.pos.max(a)), track.bottom() + 4.0)), 2.0, Color32::from_rgba_unmultiplied(240, 180, 60, 120));
            painter.line_segment([pos2(xa, r.top()), pos2(xa, r.bottom())], Stroke::new(2.0, Color32::from_rgb(240, 180, 60)));
        }
        let xp = x_of(self.pos);
        painter.line_segment([pos2(xp, r.top()), pos2(xp, r.bottom())], Stroke::new(2.0, Color32::WHITE));
        if (resp.clicked() || resp.dragged()) && dur > 0.0 {
            if let Some(m) = resp.interact_pointer_pos() {
                self.set_pos(((m.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur, dur);
            }
        }

        ui.horizontal(|ui| {
            for (label, d) in [("⏪ 10초", -10.0), ("◀ 1초", -1.0), ("1초 ▶", 1.0), ("10초 ⏩", 10.0)] {
                if ui.small_button(label).clicked() {
                    self.set_pos(self.pos + d, dur);
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("위치");
            let r = ui.add(egui::TextEdit::singleline(&mut self.time_text).desired_width(100.0));
            if r.lost_focus() {
                if let Some(t) = ff::parse_time(&self.time_text) {
                    self.set_pos(t, dur);
                } else {
                    self.time_text = ff::fmt_time(self.pos, true);
                }
            }
            ui.weak(format!("/ {}", ff::fmt_time(dur, true)));
        });
        ui.horizontal(|ui| {
            if ui.button("[ 시작점 (I)").clicked() {
                self.mark_in = Some(self.pos);
            }
            let can_out = self.mark_in.is_some_and(|a| self.pos > a + 0.05);
            if ui.add_enabled(can_out, egui::Button::new("끝점 ] (O)")).clicked() {
                self.add_segment();
            }
        });
        ui.weak("무손실이라 빠르고 화질이 그대로지만, 시작점이 가까운 키프레임으로 조금 당겨질 수 있습니다.");
        ui.separator();
        let mut del = None;
        for (k, (a, b)) in self.segments.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(format!("구간 {}: {} – {} ({})", k + 1, ff::fmt_time(*a, true), ff::fmt_time(*b, true), ff::fmt_time(b - a, false)));
                if ui.small_button("✖").clicked() {
                    del = Some(k);
                }
            });
        }
        if let Some(k) = del {
            self.segments.remove(k);
        }
        if self.segments.len() > 1 {
            ui.checkbox(&mut self.settings.cut_merge, "구간들을 한 파일로 합치기");
        }
        let n = self.segments.len() + usize::from(self.segments.is_empty() && self.mark_in.is_some());
        let ok = n > 0 && self.ffmpeg.is_some() && !self.busy();
        if ui.add_enabled(ok, egui::Button::new(format!("✂ 자르기 ({n}구간)")).min_size(vec2(ui.available_width(), 34.0))).clicked() {
            self.start_cut();
        }
        if n == 0 {
            ui.weak("시작점과 끝점을 찍어 구간을 만드세요. 시작점만 찍으면 끝까지 자릅니다.");
        }
    }

    fn set_pos(&mut self, t: f64, dur: f64) {
        self.pos = t.clamp(0.0, dur.max(0.0));
        self.time_text = ff::fmt_time(self.pos, true);
        self.request_preview();
    }

    fn add_segment(&mut self) {
        if let Some(a) = self.mark_in.take() {
            if self.pos > a + 0.05 {
                self.segments.push((a, self.pos));
                self.segments.sort_by(|x, y| x.0.total_cmp(&y.0));
            }
        }
    }

    fn join_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("무손실 이어붙이기");
        ui.label("목록 순서대로 하나로 붙입니다. ⏶⏷로 순서를 바꾸세요.");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("파일 이름");
            ui.add(egui::TextEdit::singleline(&mut self.join_name).hint_text("(첫 파일 이름) (이어붙임)").desired_width(ui.available_width()));
        });
        ui.add_space(6.0);
        let problem = self.join_problem();
        if let Some(p) = &problem {
            ui.colored_label(Color32::from_rgb(240, 190, 80), p);
        } else {
            let total: f64 = self.items.iter().filter_map(|i| i.probe().map(|p| p.duration)).sum();
            ui.label(format!("{}개 · 합계 {}", self.items.len(), ff::fmt_time(total, false)));
        }
        ui.separator();
        let ok = problem.is_none() && self.ffmpeg.is_some() && !self.busy();
        if ui.add_enabled(ok, egui::Button::new("🔗 이어붙이기").min_size(vec2(ui.available_width(), 34.0))).clicked() {
            self.start_join();
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(w) = &self.worker {
                    let n = w.tasks.len();
                    let overall = (w.current as f32 + w.progress) / n.max(1) as f32;
                    ui.spinner();
                    ui.add(egui::ProgressBar::new(overall).desired_width(320.0).text(format!("작업 {}/{} · {:.0}%", (w.current + 1).min(n), n, w.progress * 100.0)));
                    if ui.button("취소").clicked() {
                        w.cancel.store(true, Ordering::Relaxed);
                    }
                } else if let Some(f) = self.last_outputs.first() {
                    ui.label(format!("결과 {}개", self.last_outputs.len()));
                    if ui.button("📂 결과 폴더 열기").clicked() {
                        suite_ui::reveal(f);
                    }
                } else {
                    ui.weak(match &self.ffmpeg {
                        Some(p) => format!("FFmpeg: {}", p.display()),
                        None => "FFmpeg 없음".into(),
                    });
                }
            });
        });
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if self.settings.mode != Mode::Cut || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let Some(dur) = self.selected.and_then(|i| self.items.get(i)).and_then(|it| it.probe()).map(|p| p.duration) else { return };
        let (left, right, shift, i_key, o_key) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight), i.modifiers.shift, i.key_pressed(egui::Key::I), i.key_pressed(egui::Key::O)));
        let step = if shift { 10.0 } else { 1.0 };
        if left {
            self.set_pos(self.pos - step, dur);
        }
        if right {
            self.set_pos(self.pos + step, dur);
        }
        if i_key {
            self.mark_in = Some(self.pos);
        }
        if o_key {
            self.add_segment();
        }
    }
}

/// 이 방식으로 바꿀 수 있는 파일인지(영상 형식엔 영상이, 소리 형식엔 소리가 있어야 함)
fn convertible(preset: Preset, p: &Probe) -> bool {
    match preset {
        Preset::MkvCopy => true,
        _ if preset.audio_only() => p.audio().is_some(),
        _ => p.video().is_some(),
    }
}

fn time_field(ui: &mut egui::Ui, label: &str, v: &mut f64) {
    ui.horizontal(|ui| {
        ui.label(label);
        let id = ui.make_persistent_id(label);
        let mut text = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| ff::fmt_time(*v, true));
        let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(100.0));
        if r.changed() {
            ui.data_mut(|d| d.insert_temp(id, text.clone()));
        }
        if r.lost_focus() {
            *v = ff::parse_time(&text).unwrap_or(*v);
            ui.data_mut(|d| d.remove::<String>(id));
        }
    });
}

trait ToastText {
    fn show_text(&mut self, text: impl Into<String>);
}

impl ToastText for Toast {
    fn show_text(&mut self, text: impl Into<String>) {
        PENDING.with(|p| p.borrow_mut().push(text.into()));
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
        let dropped = suite_ui::dropped_files(&ctx);
        if !dropped.is_empty() && !self.busy() {
            self.add_files(dropped);
        }
        self.poll(&ctx);
        self.keys(&ctx);

        self.toolbar(ui);
        self.engine_banner(ui);
        self.status_bar(ui);
        egui::Panel::right("options").resizable(true).default_size(360.0).min_size(300.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(6.0);
                match self.settings.mode {
                    Mode::Convert => self.convert_panel(ui),
                    Mode::Cut => self.cut_panel(ui),
                    Mode::Join => self.join_panel(ui),
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| self.file_list(ui));
        suite_ui::drop_overlay(&ctx, "놓으면 목록에 추가 (영상·음악·폴더)");
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        if let Some(w) = &self.worker {
            w.cancel.store(true, Ordering::Relaxed);
        }
        let _ = settings::save(ID, &self.settings);
    }
}
