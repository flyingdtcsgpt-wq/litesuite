//! 미니 드롭 창: 파일 목록 + 옵션 + 실행 + 결과(다음 단계로 보내기).

use crate::engine::{self, Corner, OutFormat, Outcome, OutputMode, ResizeMode};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use suite_core::{fsutil::human_size, settings};
use suite_ui::{dialog, egui, Toast};

pub fn run(files: Vec<PathBuf>) {
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 이미지 최적화",
        suite_ui::native_options("litesuite-imgopt", [860.0, 600.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(App::new(files)))
        }),
    );
}

struct Row {
    path: PathBuf,
    /// 표시용 파일 이름
    name: String,
    result: Option<Result<Outcome, String>>,
}

/// 돌아가는 중인 일괄 작업. 결과는 채널로 받아 해당 줄에 적는다.
struct Job {
    rx: mpsc::Receiver<(usize, Result<Outcome, String>)>,
    cancel: Arc<AtomicBool>,
    done: usize,
    total: usize,
}

/// 끝난 작업의 요약. 끝났을 때 한 번만 계산한다.
struct Summary {
    text: String,
    outputs: Vec<PathBuf>,
}

struct App {
    rows: Vec<Row>,
    opts: engine::Options,
    job: Option<Job>,
    summary: Option<Summary>,
    preset_name: String,
    /// 목표 용량을 껐다 켤 때 되돌릴 값
    last_target_kb: u32,
    toast: Toast,
}

impl App {
    fn new(files: Vec<PathBuf>) -> App {
        let opts: engine::Options = settings::load("imgopt");
        let mut app = App {
            rows: vec![],
            last_target_kb: if opts.target_kb > 0 { opts.target_kb } else { 500 },
            opts,
            job: None,
            summary: None,
            preset_name: String::new(),
            toast: Toast::default(),
        };
        app.add_files(&files);
        app
    }

    /// 폴더를 펼쳐 목록에 더한다(이미 있는 파일은 건너뜀).
    fn add_files(&mut self, paths: &[PathBuf]) {
        let found = engine::expand_inputs(paths);
        let mut seen: HashSet<PathBuf> = self.rows.iter().map(|r| r.path.clone()).collect();
        for path in found {
            if seen.insert(path.clone()) {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                self.rows.push(Row { path, name, result: None });
            }
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        if let Err(e) = engine::validate(&self.opts) {
            self.toast.show(ctx, format!("{e:#}"));
            return;
        }
        let _ = settings::save("imgopt", &self.opts);
        for r in &mut self.rows {
            r.result = None;
        }
        self.summary = None;
        let files: Vec<PathBuf> = self.rows.iter().map(|r| r.path.clone()).collect();
        let total = files.len();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (opts, flag, ctx) = (self.opts.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            engine::run_batch(&files, &opts, &flag, |i, r| {
                let _ = tx.send((i, r.map_err(|e| format!("{e:#}"))));
                ctx.request_repaint();
            });
            // 보내는 쪽이 사라지면 화면 쪽이 "끝남"으로 본다
            drop(tx);
            ctx.request_repaint();
        });
        self.job = Some(Job { rx, cancel, done: 0, total });
    }

    /// 작업 스레드가 보낸 결과를 줄에 옮겨 적는다. 다 끝났으면 요약을 만든다.
    fn poll(&mut self) {
        let Some(job) = &mut self.job else { return };
        loop {
            match job.rx.try_recv() {
                Ok((i, r)) => {
                    job.done += 1;
                    if let Some(row) = self.rows.get_mut(i) {
                        row.result = Some(r);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        let cancelled = job.cancel.load(Ordering::Relaxed);
        self.job = None;
        self.summary = Some(self.summarize(cancelled));
    }

    fn summarize(&self, cancelled: bool) -> Summary {
        let (mut ok, mut failed, mut before, mut after) = (0usize, 0usize, 0u64, 0u64);
        let mut outputs = vec![];
        for r in &self.rows {
            match &r.result {
                Some(Ok(o)) => {
                    ok += 1;
                    before += o.before;
                    after += o.after;
                    outputs.push(o.dst.clone());
                }
                Some(Err(_)) => failed += 1,
                None => {}
            }
        }
        outputs.sort_by(|a, b| suite_core::fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        let saved = if before > 0 { 100.0 - after as f64 / before as f64 * 100.0 } else { 0.0 };
        let mut text = format!("완료 {ok}개 · {} → {} ({saved:.0}% 절약)", human_size(before), human_size(after));
        if failed > 0 {
            text += &format!(" · 실패 {failed}개");
        }
        if cancelled {
            text += " · 중지됨";
        }
        Summary { text, outputs }
    }
}

impl suite_ui::eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        let dropped = suite_ui::dropped_files(&ctx);
        if !dropped.is_empty() && self.job.is_none() {
            self.add_files(&dropped);
        }

        egui::Panel::left("options").exact_size(330.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.options_ui(ui));
        });
        egui::CentralPanel::default().show(ui, |ui| self.list_ui(ui));
        suite_ui::drop_overlay(&ctx, "이미지·폴더를 놓아 추가");
        self.toast.ui(&ctx);
    }
}

impl App {
    fn options_ui(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.opts;
        ui.heading("설정");
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("preset").selected_text("프리셋 불러오기").show_ui(ui, |ui| {
                for name in settings::list_presets("imgopt") {
                    if ui.button(&name).clicked() {
                        if let Ok(p) = settings::load_preset::<engine::Options>("imgopt", &name) {
                            *o = p;
                            self.preset_name = name;
                        }
                        ui.close();
                    }
                }
            });
        });
        ui.separator();

        ui.strong("출력 형식");
        ui.horizontal_wrapped(|ui| {
            for f in [OutFormat::Keep, OutFormat::Jpeg, OutFormat::Webp, OutFormat::Png] {
                ui.radio_value(&mut o.format, f, f.label());
            }
        });
        let lossy = matches!(o.format, OutFormat::Jpeg | OutFormat::Keep) || (o.format == OutFormat::Webp && !o.webp_lossless);
        if o.format == OutFormat::Webp {
            ui.checkbox(&mut o.webp_lossless, "무손실 WebP");
        }
        ui.add_enabled(lossy, egui::Slider::new(&mut o.quality, 1..=100).text("품질"));
        if matches!(o.format, OutFormat::Png | OutFormat::Keep) {
            ui.checkbox(&mut o.png_quantize, "PNG 색 줄이기(256색·손실)").on_hover_text(
                "스크린샷·그림 PNG가 절반 안팎으로 줄어듭니다. 무손실보다 작아질 때만 적용합니다.\n사진은 JPG·WebP가 더 알맞습니다.",
            );
        }
        ui.horizontal(|ui| {
            let mut on = o.target_kb > 0;
            if ui.checkbox(&mut on, "목표 용량").changed() {
                o.target_kb = if on { self.last_target_kb.max(10) } else { 0 };
            }
            if on {
                ui.add(egui::DragValue::new(&mut o.target_kb).range(10..=100_000).suffix(" KB"));
                self.last_target_kb = o.target_kb;
            }
        })
        .response
        .on_hover_text("첨부 용량 제한(예: 증명사진 200KB)에 맞출 때 씁니다.\n품질을 먼저 낮추고(60까지), 그래도 넘으면 크기를 줄입니다.");
        ui.weak("메타데이터(EXIF·GPS)는 항상 지웁니다. 사진 방향은 먼저 바로잡고, 색 프로필은 sRGB로 바꿉니다.");
        ui.separator();

        ui.strong("크기 조절");
        ui.horizontal(|ui| {
            ui.radio_value(&mut o.resize, ResizeMode::None, "안 함");
            ui.radio_value(&mut o.resize, ResizeMode::Fit, "최대 크기");
            ui.radio_value(&mut o.resize, ResizeMode::Percent, "비율");
        });
        match o.resize {
            ResizeMode::Fit => {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut o.max_w).range(16..=20000).suffix(" px"));
                    ui.label("×");
                    ui.add(egui::DragValue::new(&mut o.max_h).range(16..=20000).suffix(" px"));
                });
                ui.horizontal(|ui| {
                    for (label, w, h) in [("FHD", 1920, 1080), ("HD", 1280, 720), ("웹 1200", 1200, 1200), ("썸네일", 400, 400)] {
                        if ui.small_button(label).clicked() {
                            o.max_w = w;
                            o.max_h = h;
                        }
                    }
                });
            }
            ResizeMode::Percent => {
                ui.add(egui::Slider::new(&mut o.percent, 5..=200).suffix("%"));
            }
            ResizeMode::None => {}
        }
        ui.checkbox(&mut o.no_upscale, "작은 이미지는 키우지 않음");
        ui.separator();

        ui.strong("워터마크");
        ui.horizontal(|ui| {
            let label = o.watermark.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "없음".into());
            ui.label(label);
            if ui.button("이미지 선택").clicked() {
                if let Some(p) = dialog::pick_file(&[("이미지", &["png", "webp", "jpg", "jpeg"])]) {
                    o.watermark = Some(p);
                }
            }
            if o.watermark.is_some() && ui.small_button("✖").clicked() {
                o.watermark = None;
            }
        });
        if o.watermark.is_some() {
            ui.horizontal_wrapped(|ui| {
                for (c, l) in [(Corner::TopLeft, "↖"), (Corner::TopRight, "↗"), (Corner::Center, "●"), (Corner::BottomLeft, "↙"), (Corner::BottomRight, "↘")] {
                    ui.radio_value(&mut o.wm_corner, c, l);
                }
            });
            ui.add(egui::Slider::new(&mut o.wm_scale, 5..=80).text("크기(%)"));
            ui.add(egui::Slider::new(&mut o.wm_opacity, 5..=100).text("불투명도(%)"));
        }
        ui.separator();

        ui.strong("저장 위치");
        ui.radio_value(&mut o.output, OutputMode::Suffix, "원본 옆에 접미사 붙여 저장");
        if o.output == OutputMode::Suffix {
            ui.horizontal(|ui| {
                ui.label("접미사");
                ui.add(egui::TextEdit::singleline(&mut o.suffix).desired_width(80.0));
            });
        }
        ui.radio_value(&mut o.output, OutputMode::Folder, "다른 폴더에 저장");
        if o.output == OutputMode::Folder {
            ui.horizontal(|ui| {
                ui.label(o.out_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(선택 안 함)".into()));
                if ui.button("…").clicked() {
                    if let Some(d) = dialog::pick_folder() {
                        o.out_dir = Some(d);
                    }
                }
            });
        }
        ui.radio_value(&mut o.output, OutputMode::Overwrite, "원본 덮어쓰기 ⚠");
        ui.checkbox(&mut o.keep_if_larger, "용량이 더 커지면 원본 유지");
        ui.separator();

        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.preset_name).hint_text("프리셋 이름").desired_width(140.0));
            if ui.button("프리셋 저장").clicked() && !self.preset_name.trim().is_empty() {
                let msg = match settings::save_preset("imgopt", &self.preset_name, &self.opts) {
                    Ok(()) => format!("프리셋 '{}' 저장됨(동기화 대상)", self.preset_name),
                    Err(e) => format!("{e:#}"),
                };
                self.toast.show(ui.ctx(), msg);
            }
        });
    }

    fn list_ui(&mut self, ui: &mut egui::Ui) {
        let running = self.job.is_some();
        ui.horizontal(|ui| {
            ui.heading(format!("파일 {}개", self.rows.len()));
            if ui.add_enabled(!running, egui::Button::new("➕ 추가")).clicked() {
                let picked = dialog::pick_files(&[("이미지", suite_core::catalog::IMAGE_EXTS)]);
                self.add_files(&picked);
            }
            if ui.add_enabled(!running, egui::Button::new("바구니에서")).clicked() {
                let b = suite_core::basket::Basket::load().paths();
                self.add_files(&b);
            }
            if ui.add_enabled(!running && !self.rows.is_empty(), egui::Button::new("비우기")).clicked() {
                self.rows.clear();
                self.summary = None;
            }
        });
        ui.separator();

        if let Some(job) = &self.job {
            ui.horizontal(|ui| {
                let stopping = job.cancel.load(Ordering::Relaxed);
                if ui.add_enabled(!stopping, egui::Button::new(if stopping { "중지하는 중…" } else { "■ 중지" })).clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                ui.add(egui::ProgressBar::new(job.done as f32 / job.total.max(1) as f32).text(format!("{}/{}", job.done, job.total)));
            });
        } else if let Some(s) = &self.summary {
            ui.label(egui::RichText::new(&s.text).strong());
        }

        // 보이는 줄만 그린다(파일 수천 개를 올려도 프레임 시간이 일정하다)
        let mut remove = None;
        let row_h = ui.spacing().interact_size.y;
        let list_h = ui.available_height() - 44.0;
        if self.rows.is_empty() {
            ui.allocate_ui(egui::vec2(ui.available_width(), list_h), |ui| {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| ui.weak("이미지나 폴더를 여기에 끌어다 놓으세요"));
            });
        } else {
            egui::ScrollArea::vertical().auto_shrink(false).max_height(list_h).show_rows(ui, row_h, self.rows.len(), |ui, range| {
                for i in range {
                    let row = &self.rows[i];
                    ui.horizontal(|ui| {
                        ui.set_height(row_h);
                        if ui.add_enabled(!running, egui::Button::new("✖").small()).clicked() {
                            remove = Some(i);
                        }
                        ui.horizontal(|ui| {
                            ui.set_width(220.0);
                            ui.add(egui::Label::new(&row.name).truncate()).on_hover_text(row.path.display().to_string());
                        });
                        match &row.result {
                            Some(Ok(o)) => {
                                let pct = if o.before > 0 { o.after as f64 / o.before as f64 * 100.0 } else { 100.0 };
                                let t = format!("{} → {} ({pct:.0}%) {}×{}", human_size(o.before), human_size(o.after), o.dims.0, o.dims.1);
                                ui.add(egui::Label::new(match &o.note { Some(n) => format!("{t} · {n}"), None => t }).truncate());
                            }
                            Some(Err(e)) => {
                                ui.add(egui::Label::new(egui::RichText::new(e).color(egui::Color32::LIGHT_RED)).truncate()).on_hover_text(e);
                            }
                            None => {
                                ui.weak(if running { "대기" } else { "" });
                            }
                        }
                    });
                }
            });
        }
        if let Some(i) = remove {
            self.rows.remove(i);
        }

        ui.separator();
        ui.horizontal(|ui| {
            if ui.add_enabled(!running && !self.rows.is_empty(), egui::Button::new("▶ 최적화 실행").min_size(egui::vec2(140.0, 30.0))).clicked() {
                let ctx = ui.ctx().clone();
                self.start(&ctx);
            }
            let Some(outs) = self.summary.as_ref().map(|s| &s.outputs).filter(|o| !o.is_empty()) else { return };
            let mut msg = None;
            ui.menu_button(format!("📤 결과 {}개 보내기", outs.len()), |ui| {
                msg = suite_ui::send_to_menu(ui, "imgopt", outs, &["pdf:img2pdf", "zip:compress-gui", "view"]);
            });
            if ui.button("폴더 열기").clicked() {
                suite_ui::reveal(&outs[0]);
            }
            if let Some(msg) = msg {
                self.toast.show(ui.ctx(), msg);
            }
        });
    }
}
