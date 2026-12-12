//! 미니 드롭 창: 파일 목록 + 옵션 + 실행 + 결과(다음 단계로 보내기).

use crate::engine::{self, Corner, OutFormat, Outcome, OutputMode, ResizeMode};
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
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

#[derive(Default)]
struct Shared {
    done: usize,
    results: Vec<(PathBuf, Result<Outcome, String>)>,
    finished: bool,
}

struct App {
    files: Vec<PathBuf>,
    opts: engine::Options,
    shared: Option<Arc<Mutex<Shared>>>,
    total: usize,
    preset_name: String,
    toast: Toast,
}

impl App {
    fn new(files: Vec<PathBuf>) -> App {
        App {
            files: engine::expand_inputs(&files),
            opts: settings::load("imgopt"),
            shared: None,
            total: 0,
            preset_name: String::new(),
            toast: Toast::default(),
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        if let Err(e) = engine::validate(&self.opts) {
            self.toast.show(ctx, format!("{e:#}"));
            return;
        }
        let _ = settings::save("imgopt", &self.opts);
        let shared = Arc::new(Mutex::new(Shared::default()));
        self.total = self.files.len();
        let (files, opts, sh, ctx) = (self.files.clone(), self.opts.clone(), shared.clone(), ctx.clone());
        std::thread::spawn(move || {
            files.par_iter().for_each(|f| {
                let r = engine::process(f, &opts).map_err(|e| format!("{e:#}"));
                let mut s = sh.lock().unwrap();
                s.done += 1;
                s.results.push((f.clone(), r));
                ctx.request_repaint();
            });
            sh.lock().unwrap().finished = true;
            ctx.request_repaint();
        });
        self.shared = Some(shared);
    }

    fn outputs(&self) -> Vec<PathBuf> {
        let Some(sh) = &self.shared else { return vec![] };
        let s = sh.lock().unwrap();
        let mut v: Vec<PathBuf> = s.results.iter().filter_map(|(_, r)| r.as_ref().ok().map(|o| o.dst.clone())).collect();
        v.sort_by(|a, b| suite_core::fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        v
    }
}

impl suite_ui::eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dropped = suite_ui::dropped_files(&ctx);
        if !dropped.is_empty() {
            for f in engine::expand_inputs(&dropped) {
                if !self.files.contains(&f) {
                    self.files.push(f);
                }
            }
            self.shared = None;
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
        ui.weak("메타데이터(EXIF·GPS)는 항상 제거, 사진 방향은 먼저 바로잡습니다.");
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
        let running = self.shared.as_ref().is_some_and(|s| !s.lock().unwrap().finished);
        ui.horizontal(|ui| {
            ui.heading(format!("파일 {}개", self.files.len()));
            if ui.add_enabled(!running, egui::Button::new("➕ 추가")).clicked() {
                let picked = dialog::pick_files(&[("이미지", suite_core::catalog::IMAGE_EXTS)]);
                self.files.extend(engine::expand_inputs(&picked));
            }
            if ui.add_enabled(!running, egui::Button::new("바구니에서")).clicked() {
                let b = suite_core::basket::Basket::load().paths();
                for f in engine::expand_inputs(&b) {
                    if !self.files.contains(&f) {
                        self.files.push(f);
                    }
                }
            }
            if ui.add_enabled(!running && !self.files.is_empty(), egui::Button::new("비우기")).clicked() {
                self.files.clear();
                self.shared = None;
            }
        });
        ui.separator();

        if let Some(sh) = self.shared.clone() {
            let s = sh.lock().unwrap();
            ui.add(egui::ProgressBar::new(s.done as f32 / self.total.max(1) as f32).text(format!("{}/{}", s.done, self.total)));
            if s.finished {
                let ok: Vec<&Outcome> = s.results.iter().filter_map(|(_, r)| r.as_ref().ok()).collect();
                let (b, a): (u64, u64) = ok.iter().fold((0, 0), |(b, a), o| (b + o.before, a + o.after));
                let saved = if b > 0 { 100.0 - a as f64 / b as f64 * 100.0 } else { 0.0 };
                ui.label(egui::RichText::new(format!("완료 {}개 · {} → {} ({saved:.0}% 절약)", ok.len(), human_size(b), human_size(a))).strong());
            }
            drop(s);
        }

        let results: Vec<(PathBuf, Result<Outcome, String>)> =
            self.shared.as_ref().map(|s| s.lock().unwrap().results.clone()).unwrap_or_default();
        let mut remove = None;
        egui::ScrollArea::vertical().auto_shrink(false).max_height(ui.available_height() - 44.0).show(ui, |ui| {
            egui::Grid::new("files").striped(true).num_columns(3).show(ui, |ui| {
                for (i, f) in self.files.iter().enumerate() {
                    if !running && ui.small_button("✖").clicked() {
                        remove = Some(i);
                    } else if running {
                        ui.label("");
                    }
                    ui.horizontal(|ui| {
                        ui.set_width(220.0);
                        ui.add(egui::Label::new(f.file_name().unwrap_or_default().to_string_lossy()).truncate())
                            .on_hover_text(f.display().to_string());
                    });
                    match results.iter().find(|(p, _)| p == f) {
                        Some((_, Ok(o))) => {
                            let pct = if o.before > 0 { o.after as f64 / o.before as f64 * 100.0 } else { 100.0 };
                            let t = format!("{} → {} ({pct:.0}%) {}×{}", human_size(o.before), human_size(o.after), o.dims.0, o.dims.1);
                            ui.label(match &o.note { Some(n) => format!("{t} · {n}"), None => t });
                        }
                        Some((_, Err(e))) => {
                            ui.colored_label(egui::Color32::LIGHT_RED, e);
                        }
                        None => {
                            ui.weak(if running { "대기" } else { "" });
                        }
                    }
                    ui.end_row();
                }
            });
            if self.files.is_empty() {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| ui.weak("이미지나 폴더를 여기에 끌어다 놓으세요"));
            }
        });
        if let Some(i) = remove {
            self.files.remove(i);
        }

        ui.separator();
        ui.horizontal(|ui| {
            if ui.add_enabled(!running && !self.files.is_empty(), egui::Button::new("▶ 최적화 실행").min_size(egui::vec2(140.0, 30.0))).clicked() {
                let ctx = ui.ctx().clone();
                self.start(&ctx);
            }
            let outs = self.outputs();
            if !running && !outs.is_empty() {
                ui.menu_button(format!("📤 결과 {}개 보내기", outs.len()), |ui| {
                    if let Some(msg) = suite_ui::send_to_menu(ui, "imgopt", &outs, &["pdf:img2pdf", "zip:compress-gui", "view"]) {
                        self.toast.show(ui.ctx(), msg);
                    }
                });
                if ui.button("폴더 열기").clicked() {
                    suite_ui::reveal(&outs[0]);
                }
            }
        });
    }
}
