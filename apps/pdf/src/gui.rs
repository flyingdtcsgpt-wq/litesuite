//! PDF 뷰어·편집 창: 왼쪽 썸네일(다중 선택·회전·삭제·순서), 가운데 페이지 보기.
//! 편집은 원본을 건드리지 않고 [`Pick`] 목록으로 들고 있다가 저장할 때 한 번에 만든다.

use crate::annot::PageGeom;
use crate::annot_ui::AnnotUi;
use crate::ops::{self, Pick};
use crate::render;
use crate::shrink;
use pdfium_render::prelude::PdfDocument;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use suite_core::settings;
use suite_ui::{dialog, egui, Toast};

pub enum Start {
    Open(Vec<PathBuf>),
    Merge(Vec<PathBuf>),
    Images(Vec<PathBuf>),
}

impl Start {
    pub fn from_verb(verb: &str, files: Vec<PathBuf>) -> Start {
        match verb {
            "img2pdf" => Start::Images(files),
            "merge" => Start::Merge(files),
            _ => Start::Open(files),
        }
    }
}

pub fn run(start: Start) {
    let _ = suite_ui::eframe::run_native(
        "LiteSuite PDF",
        suite_ui::native_options("litesuite-pdf", [1100.0, 800.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(App::new(start)))
        }),
    );
}

struct Source {
    name: String,
    path: Option<PathBuf>,
    /// 파일 크기(용량 줄이기의 기준)
    size: u64,
    doc: lopdf::Document,
    view: Option<PdfDocument<'static>>,
}

/// 용량 줄이기 선택지: (이름, 설명, 설정)
const SHRINK_PRESETS: [(&str, &str, shrink::Options); 4] = [
    ("화면용", "가장 작게. 메일·메신저로 보낼 때 (110 DPI, 품질 60)", shrink::Options::SCREEN),
    ("보통", "화면과 일반 인쇄 (150 DPI, 품질 75)", shrink::Options::NORMAL),
    ("인쇄용", "화질 우선 (300 DPI, 품질 85)", shrink::Options::PRINT),
    ("화질 그대로", "이미지는 손대지 않고 구조 정리와 무손실 재압축만", shrink::Options::LOSSLESS),
];

/// 뒤에서 도는 용량 줄이기 작업.
struct ShrinkJob {
    path: PathBuf,
    progress: Arc<shrink::Progress>,
    /// 저장했는지(작아지지 않았으면 false)와 결과
    rx: mpsc::Receiver<anyhow::Result<(bool, shrink::Report)>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Fit {
    Width,
    Page,
    Percent(f32),
}

type TexKey = (usize, u32, i64, u32);

struct App {
    sources: Vec<Source>,
    pages: Vec<Pick>,
    selected: Vec<bool>,
    current: usize,
    anchor: Option<usize>,
    thumbs: HashMap<TexKey, egui::TextureHandle>,
    big: Option<(TexKey, egui::TextureHandle)>,
    fit: Fit,
    dirty: bool,
    engine_error: Option<String>,
    toast: Toast,
    img_opts: ops::ImgOptions,
    split_every: u32,
    password_prompt: Option<(PathBuf, String, bool)>,
    saved_path: Option<PathBuf>,
    /// 새로 만든 문서(이미지→PDF, 병합)라 원본 저장이 없는 상태
    is_new: bool,
    /// 주석(형광펜·펜·도형·글자·서명)
    au: AnnotUi,
    geoms: HashMap<(usize, u32), Option<PageGeom>>,
    /// 용량 줄이기 창에서 고른 선택지(창이 열려 있을 때만 Some)
    shrink_choice: Option<usize>,
    shrink_job: Option<ShrinkJob>,
}

impl App {
    fn new(start: Start) -> App {
        let engine_error = render::engine().err().map(|e| format!("{e:#}"));
        let mut app = App {
            sources: vec![],
            pages: vec![],
            selected: vec![],
            current: 0,
            anchor: None,
            thumbs: HashMap::new(),
            big: None,
            fit: Fit::Width,
            dirty: false,
            engine_error,
            toast: Toast::default(),
            img_opts: settings::load::<Option<ops::ImgOptions>>("pdf").unwrap_or_default(),
            split_every: 1,
            password_prompt: None,
            saved_path: None,
            is_new: false,
            au: AnnotUi::new(),
            geoms: HashMap::new(),
            shrink_choice: None,
            shrink_job: None,
        };
        match start {
            Start::Open(files) => {
                for f in files {
                    app.add_file(&f, None);
                }
                app.dirty = app.sources.len() > 1;
                app.is_new = app.sources.len() > 1;
            }
            Start::Merge(files) => {
                for f in files {
                    app.add_file(&f, None);
                }
                app.dirty = true;
                app.is_new = true;
            }
            Start::Images(files) => {
                app.add_images(&files);
                app.is_new = true;
            }
        }
        app
    }

    fn add_source(&mut self, name: String, path: Option<PathBuf>, bytes: Vec<u8>, password: Option<&str>) -> anyhow::Result<()> {
        let doc = ops::load_bytes(&bytes, password)?;
        let size = bytes.len() as u64;
        let view = if self.engine_error.is_none() { render::open_bytes(bytes, password).ok() } else { None };
        let idx = self.sources.len();
        let n = ops::page_count(&doc);
        self.sources.push(Source { name, path, size, doc, view });
        self.pages.extend(ops::all_picks(idx, n));
        self.selected.resize(self.pages.len(), false);
        Ok(())
    }

    fn add_file(&mut self, path: &Path, password: Option<&str>) {
        if suite_core::catalog::IMAGE_EXTS.contains(&suite_core::fsutil::ext_lower(path).as_str()) {
            self.add_images(&[path.to_path_buf()]);
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let r = std::fs::read(path)
            .map_err(anyhow::Error::from)
            .and_then(|b| self.add_source(name, Some(path.to_path_buf()), b, password));
        if let Err(e) = r {
            if e.downcast_ref::<ops::NeedPassword>().is_some() {
                self.password_prompt = Some((path.to_path_buf(), String::new(), password.is_some()));
            } else {
                self.toast.show_later(format!("{}: {e:#}", path.display()));
            }
        }
    }

    fn add_images(&mut self, files: &[PathBuf]) {
        let files: Vec<PathBuf> = files
            .iter()
            .filter(|f| suite_core::catalog::IMAGE_EXTS.contains(&suite_core::fsutil::ext_lower(f).as_str()))
            .cloned()
            .collect();
        if files.is_empty() {
            return;
        }
        let r = ops::images_to_pdf(&files, &self.img_opts)
            .and_then(|mut d| ops::to_bytes(&mut d))
            .and_then(|b| self.add_source(format!("이미지 {}장", files.len()), None, b, None));
        match r {
            Ok(()) => self.dirty = true,
            Err(e) => self.toast.show_later(format!("이미지 변환 실패: {e:#}")),
        }
    }

    fn selection(&self) -> Vec<usize> {
        let s: Vec<usize> = (0..self.pages.len()).filter(|&i| self.selected[i]).collect();
        if s.is_empty() && !self.pages.is_empty() { vec![self.current] } else { s }
    }

    fn compose(&self, picks: &[Pick]) -> anyhow::Result<lopdf::Document> {
        let docs: Vec<&lopdf::Document> = self.sources.iter().map(|s| &s.doc).collect();
        ops::compose_annotated(&docs, picks, &self.au.annots, self.au.s.flatten)
    }

    /// 페이지 모양(보이는 상자, 전체 회전)
    fn geom(&mut self, p: Pick) -> Option<PageGeom> {
        let sources = &self.sources;
        let g = *self.geoms.entry((p.src, p.page)).or_insert_with(|| ops::page_geom(&sources[p.src].doc, p.page, 0));
        g.map(|mut g| {
            g.rot = (g.rot + p.rotate).rem_euclid(360);
            g
        })
    }

    fn default_name(&self, suffix: &str) -> String {
        let base = self
            .sources
            .iter()
            .find_map(|s| s.path.as_ref())
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "새 문서".into());
        format!("{base}{suffix}.pdf")
    }

    fn save_as(&mut self, ctx: &egui::Context, picks: Vec<Pick>, suffix: &str) -> Option<PathBuf> {
        self.au.commit_text();
        let path = dialog::save_file(&self.default_name(suffix), &[("PDF", &["pdf"])])?;
        let path = if suite_core::fsutil::ext_lower(&path) == "pdf" { path } else { path.with_extension("pdf") };
        match self.compose(&picks).and_then(|mut d| ops::save(&mut d, &path)) {
            Ok(()) => {
                self.toast.show(ctx, format!("저장: {}", path.display()));
                Some(path)
            }
            Err(e) => {
                self.toast.show(ctx, format!("저장 실패: {e:#}"));
                None
            }
        }
    }

    /// 원본이 하나뿐이면 그 파일에 덮어쓴다(원본은 메모리에 있으므로 안전).
    fn save_in_place(&mut self, ctx: &egui::Context) {
        self.au.commit_text();
        let target = match (&self.saved_path, self.sources.as_slice()) {
            (Some(p), _) => Some(p.clone()),
            (None, [one]) if !self.is_new => one.path.clone(),
            _ => None,
        };
        let Some(path) = target else {
            if let Some(p) = self.save_as(ctx, self.pages.clone(), "") {
                self.saved_path = Some(p);
                self.dirty = false;
            }
            return;
        };
        match self.compose(&self.pages).and_then(|mut d| ops::save(&mut d, &path)) {
            Ok(()) => {
                self.dirty = false;
                self.saved_path = Some(path.clone());
                self.toast.show(ctx, format!("저장: {}", path.display()));
            }
            Err(e) => self.toast.show(ctx, format!("저장 실패: {e:#}")),
        }
    }

    /// 줄일 문서와 견줄 기준 크기.
    ///
    /// 연 파일을 손대지 않았으면 그 파일 그대로(책갈피·링크·양식이 남는다), 편집했으면 지금 상태로
    /// 저장했을 때의 문서를 쓴다.
    fn shrink_source(&self) -> anyhow::Result<(lopdf::Document, u64)> {
        if let [one] = self.sources.as_slice() {
            let untouched = !self.dirty
                && !self.is_new
                && self.saved_path.is_none()
                && one.path.is_some()
                && self.au.count() == 0
                && self.pages.len() as u32 == ops::page_count(&one.doc)
                && self.pages.iter().enumerate().all(|(i, p)| p.page == i as u32 + 1 && p.rotate == 0);
            if untouched {
                return Ok((one.doc.clone(), one.size));
            }
        }
        let mut doc = self.compose(&self.pages)?;
        let before = ops::to_bytes(&mut doc)?.len() as u64;
        Ok((doc, before))
    }

    fn start_shrink(&mut self, ctx: &egui::Context, o: shrink::Options) {
        self.au.commit_text();
        let Some(path) = dialog::save_file(&self.default_name("_작게"), &[("PDF", &["pdf"])]) else { return };
        let path = if suite_core::fsutil::ext_lower(&path) == "pdf" { path } else { path.with_extension("pdf") };
        let (doc, before) = match self.shrink_source() {
            Ok(v) => v,
            Err(e) => {
                self.toast.show(ctx, format!("용량 줄이기 실패: {e:#}"));
                return;
            }
        };
        let progress = Arc::new(shrink::Progress::default());
        let (tx, rx) = mpsc::channel();
        let (p, out, ctx2) = (progress.clone(), path.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = shrink::shrink(doc, before, &o, &p).and_then(|(bytes, rep)| match bytes {
                Some(b) => suite_core::fsutil::atomic_write(&out, &b).map(|_| (true, rep)),
                None => Ok((false, rep)),
            });
            let _ = tx.send(r);
            ctx2.request_repaint();
        });
        self.shrink_job = Some(ShrinkJob { path, progress, rx });
    }

    /// 용량 줄이기: 선택 창 → 진행 창 → 결과 알림.
    fn shrink_modal(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.shrink_job {
            match job.rx.try_recv() {
                Ok(r) => {
                    let name = job.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    self.toast.show(ctx, match r {
                        Ok((true, rep)) => format!("저장: {name} — {}", rep.summary()),
                        Ok((false, _)) => "더 줄일 수 없습니다(이미 충분히 작음). 저장하지 않았습니다.".into(),
                        Err(e) => format!("용량 줄이기: {e:#}"),
                    });
                    self.shrink_job = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.toast.show(ctx, "용량 줄이기가 중간에 멈췄습니다");
                    self.shrink_job = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    let (done, total) = (job.progress.done.load(Ordering::Relaxed), job.progress.total.load(Ordering::Relaxed));
                    egui::Modal::new(egui::Id::unique("pdfshrinking")).show(ctx, |ui| {
                        ui.heading("용량 줄이는 중…");
                        if total > 0 && done < total {
                            ui.label(format!("이미지 다시 압축 {done} / {total}"));
                            ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_width(280.0));
                        } else {
                            ui.label("정리해서 저장하는 중…");
                            ui.add(egui::ProgressBar::new(1.0).desired_width(280.0));
                        }
                        if ui.button("취소").clicked() {
                            job.progress.cancel.store(true, Ordering::Relaxed);
                        }
                    });
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
            return;
        }
        let Some(choice) = &mut self.shrink_choice else { return };
        let (mut go, mut cancel) = (false, false);
        egui::Modal::new(egui::Id::unique("pdfshrink")).show(ctx, |ui| {
            ui.heading("용량 줄여 저장");
            ui.add_space(4.0);
            for (i, (name, hint, _)) in SHRINK_PRESETS.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.radio_value(choice, i, *name);
                    ui.weak(*hint);
                });
            }
            ui.add_space(4.0);
            ui.weak("사진·스캔 이미지만 줄입니다. 글자와 벡터 그림은 그대로이고, 원본 파일은 바뀌지 않습니다.");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                go = ui.button("저장할 곳 고르기…").clicked();
                cancel = ui.button("취소").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
            });
        });
        if go {
            let o = SHRINK_PRESETS[(*choice).min(SHRINK_PRESETS.len() - 1)].2;
            self.shrink_choice = None;
            self.start_shrink(ctx, o);
        } else if cancel {
            self.shrink_choice = None;
        }
    }

    fn rotate_selected(&mut self, deg: i64) {
        for i in self.selection() {
            self.pages[i].rotate = (self.pages[i].rotate + deg).rem_euclid(360);
        }
        self.dirty = true;
    }

    fn delete_selected(&mut self) {
        let sel = self.selection();
        if sel.len() >= self.pages.len() {
            return; // 전부 지우지는 않는다
        }
        for &i in sel.iter().rev() {
            self.pages.remove(i);
            self.selected.remove(i);
        }
        self.current = self.current.min(self.pages.len().saturating_sub(1));
        self.dirty = true;
    }

    fn move_selected(&mut self, up: bool) {
        let sel = self.selection();
        if sel.is_empty() || (up && sel[0] == 0) || (!up && *sel.last().unwrap() + 1 >= self.pages.len()) {
            return;
        }
        let order: Box<dyn Iterator<Item = &usize>> = if up { Box::new(sel.iter()) } else { Box::new(sel.iter().rev()) };
        for &i in order {
            let j = if up { i - 1 } else { i + 1 };
            self.pages.swap(i, j);
            self.selected.swap(i, j);
            if self.current == i {
                self.current = j;
            }
        }
        self.dirty = true;
    }

    fn texture(&mut self, ctx: &egui::Context, key: TexKey, thumb: bool) -> Option<egui::TextureHandle> {
        if thumb {
            if let Some(t) = self.thumbs.get(&key) {
                return Some(t.clone());
            }
        } else if let Some((k, t)) = &self.big {
            if *k == key {
                return Some(t.clone());
            }
        }
        let (src, page, rot, width) = key;
        let doc = self.sources.get(src)?.view.as_ref()?;
        let img = render::render_page(doc, page - 1, width, rot).ok()?;
        let tex = suite_ui::texture_from_rgba(ctx, if thumb { "thumb" } else { "page" }, img.width(), img.height(), img.as_raw());
        if thumb {
            if self.thumbs.len() > 400 {
                self.thumbs.clear();
            }
            self.thumbs.insert(key, tex.clone());
        } else {
            self.big = Some((key, tex.clone()));
        }
        Some(tex)
    }

    fn export_images(&mut self, ctx: &egui::Context, dpi: f32) {
        let Some(dir) = dialog::pick_folder() else { return };
        let mut n = 0;
        let mut outs = vec![];
        for i in self.selection() {
            let p = self.pages[i];
            let Some(doc) = self.sources[p.src].view.as_ref() else { continue };
            let (w, _) = render::page_size(doc, p.page - 1, p.rotate).unwrap_or((595.0, 842.0));
            if let Ok(img) = render::render_page(doc, p.page - 1, (w / 72.0 * dpi) as u32, p.rotate) {
                let out = suite_core::fsutil::unique_path(&dir.join(format!("{}_{:03}.png", self.default_name("").trim_end_matches(".pdf"), i + 1)));
                if img.save(&out).is_ok() {
                    n += 1;
                    outs.push(out);
                }
            }
        }
        self.toast.show(ctx, format!("{n}쪽을 PNG로 저장"));
        if let Some(first) = outs.first() {
            suite_ui::reveal(first);
        }
    }
}

/// Toast에 프레임 밖(생성자)에서 메시지를 쌓기 위한 확장.
trait ToastLater {
    fn show_later(&mut self, text: String);
}
impl ToastLater for Toast {
    fn show_later(&mut self, text: String) {
        PENDING.with(|p| p.borrow_mut().push(text));
        let _ = self;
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
        for f in suite_ui::dropped_files(&ctx) {
            self.add_file(&f, None);
            self.dirty = true;
        }
        self.keys(&ctx);

        let title = format!(
            "{}{} — LiteSuite PDF",
            if self.dirty { "● " } else { "" },
            self.saved_path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.default_name(""))
        );
        suite_ui::set_title(&ctx, &title);

        self.toolbar(ui);
        if !self.pages.is_empty() {
            egui::Panel::top("annot_tools").show(ui, |ui| {
                ui.add_space(2.0);
                self.au.toolbar(ui);
                ui.add_space(2.0);
            });
        }
        if let Some(err) = self.engine_error.clone() {
            egui::Panel::top("engine").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::from_rgb(240, 190, 80), format!("⚠ {err} — 페이지 편집은 가능하지만 화면 표시는 안 됩니다."));
                    if ui.button("허브에서 엔진 설치").clicked() {
                        let r = suite_core::handoff::launch("hub", &["engine".into(), "install".into(), "pdfium".into(), "--gui".into()]);
                        self.toast.show(&ctx, r.map(|_| "허브를 열었습니다. 설치 후 PDF를 다시 여세요.".into()).unwrap_or_else(|e| format!("{e:#}")));
                    }
                });
            });
        }
        self.status(ui);
        self.thumbnails(ui);
        if self.au.active_sign_panel() {
            egui::Panel::right("sign").resizable(false).exact_size(230.0).show(ui, |ui| self.au.sign_panel(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(egui::Color32::from_gray(60))).show(ui, |ui| self.page_view(ui));
        self.password_modal(&ctx);
        self.shrink_modal(&ctx);
        if self.au.changed {
            self.au.changed = false;
            self.dirty = true;
        }
        if let Some(m) = self.au.message.take() {
            self.toast.show(&ctx, m);
        }
        suite_ui::drop_overlay(&ctx, "놓으면 페이지 뒤에 추가 (PDF·이미지)");
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        let _ = settings::save("pdf", &Some(self.img_opts));
        self.au.save_settings();
    }
}

impl App {
    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        use egui::Key;
        // 수정 키는 프레임 끝 상태가 아니라 키 이벤트마다 실린 것을 쓴다(빠르게 누르면 같은 프레임에 Ctrl이 떼어짐)
        let keys: Vec<(Key, egui::Modifiers)> = ctx.input(|i| {
            i.events.iter().filter_map(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            }).collect()
        });
        for (k, mods) in keys {
            if self.au.key(k, mods) {
                continue;
            }
            match k {
                Key::PageDown | Key::ArrowRight | Key::ArrowDown if !mods.alt => self.current = (self.current + 1).min(self.pages.len().saturating_sub(1)),
                Key::PageUp | Key::ArrowLeft | Key::ArrowUp if !mods.alt => self.current = self.current.saturating_sub(1),
                Key::ArrowUp if mods.alt => self.move_selected(true),
                Key::ArrowDown if mods.alt => self.move_selected(false),
                Key::Home => self.current = 0,
                Key::End => self.current = self.pages.len().saturating_sub(1),
                Key::Delete => self.delete_selected(),
                Key::R if mods.shift => self.rotate_selected(270),
                Key::R => self.rotate_selected(90),
                Key::S if mods.command && mods.shift => {
                    if let Some(p) = self.save_as(ctx, self.pages.clone(), "_편집") {
                        self.saved_path = Some(p);
                        self.dirty = false;
                    }
                }
                Key::S if mods.command => self.save_in_place(ctx),
                Key::A if mods.command => self.selected.iter_mut().for_each(|s| *s = true),
                Key::Escape => self.selected.iter_mut().for_each(|s| *s = false),
                _ => {}
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("toolbar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("파일", |ui| {
                    if ui.button("열기…").clicked() {
                        let files = dialog::pick_files(&[("PDF", &["pdf"])]);
                        if !files.is_empty() {
                            *self = App::new(Start::Open(files));
                        }
                        ui.close();
                    }
                    if ui.button("PDF 뒤에 추가(병합)…").clicked() {
                        for f in dialog::pick_files(&[("PDF", &["pdf"])]) {
                            self.add_file(&f, None);
                        }
                        self.dirty = true;
                        ui.close();
                    }
                    if ui.button("이미지 뒤에 추가…").clicked() {
                        let files = dialog::pick_files(&[("이미지", suite_core::catalog::IMAGE_EXTS)]);
                        self.add_images(&files);
                        ui.close();
                    }
                    if ui.button("작업 바구니에서 추가").clicked() {
                        for f in suite_core::basket::Basket::load().paths() {
                            if f.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
                                self.add_file(&f, None);
                            }
                        }
                        let imgs = suite_core::basket::Basket::load().paths();
                        self.add_images(&imgs);
                        self.dirty = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("저장 (Ctrl+S)").clicked() {
                        self.save_in_place(&ctx);
                        ui.close();
                    }
                    if ui.button("다른 이름으로 저장… (Ctrl+Shift+S)").clicked() {
                        if let Some(p) = self.save_as(&ctx, self.pages.clone(), "_편집") {
                            self.saved_path = Some(p);
                            self.dirty = false;
                        }
                        ui.close();
                    }
                    if ui.add_enabled(!self.pages.is_empty() && self.shrink_job.is_none(), egui::Button::new("용량 줄여 저장…")).clicked() {
                        self.shrink_choice = Some(1);
                        ui.close();
                    }
                });
                ui.menu_button("페이지", |ui| {
                    if ui.button("오른쪽 회전 (R)").clicked() { self.rotate_selected(90); ui.close(); }
                    if ui.button("왼쪽 회전 (Shift+R)").clicked() { self.rotate_selected(270); ui.close(); }
                    if ui.button("위로 (Alt+↑)").clicked() { self.move_selected(true); ui.close(); }
                    if ui.button("아래로 (Alt+↓)").clicked() { self.move_selected(false); ui.close(); }
                    if ui.button("삭제 (Del)").clicked() { self.delete_selected(); ui.close(); }
                    ui.separator();
                    if ui.button("모두 선택 (Ctrl+A)").clicked() { self.selected.iter_mut().for_each(|s| *s = true); ui.close(); }
                    if ui.button("순서 뒤집기").clicked() { self.pages.reverse(); self.selected.reverse(); self.dirty = true; ui.close(); }
                });
                ui.menu_button("나누기·추출", |ui| {
                    if ui.button("선택 페이지를 새 PDF로…").clicked() {
                        let picks: Vec<Pick> = self.selection().into_iter().map(|i| self.pages[i]).collect();
                        self.save_as(&ctx, picks, "_추출");
                        ui.close();
                    }
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.split_every).range(1..=9999).suffix("쪽씩"));
                        if ui.button("나누어 저장…").clicked() {
                            if let Some(dir) = dialog::pick_folder() {
                                let stem = self.default_name("").trim_end_matches(".pdf").to_string();
                                let mut n = 0;
                                for (i, chunk) in self.pages.chunks(self.split_every as usize).enumerate() {
                                    let p = suite_core::fsutil::unique_path(&dir.join(format!("{stem}_{:02}.pdf", i + 1)));
                                    if self.compose(chunk).and_then(|mut d| ops::save(&mut d, &p)).is_ok() {
                                        n += 1;
                                    }
                                }
                                self.toast.show(&ctx, format!("{n}개 파일로 나눔"));
                                suite_ui::reveal(&dir);
                            }
                            ui.close();
                        }
                    });
                    ui.separator();
                    ui.add_enabled_ui(self.engine_error.is_none(), |ui| {
                        if ui.button("선택 페이지를 PNG로 (150 DPI)…").clicked() { self.export_images(&ctx, 150.0); ui.close(); }
                        if ui.button("선택 페이지를 PNG로 (300 DPI)…").clicked() { self.export_images(&ctx, 300.0); ui.close(); }
                    });
                    if ui.button("들어 있는 이미지 꺼내기…").clicked() {
                        if let Some(dir) = dialog::pick_folder() {
                            let r = self.compose(&self.pages).and_then(|d| ops::extract_images(&d, &dir, self.default_name("").trim_end_matches(".pdf")));
                            self.toast.show(&ctx, match r {
                                Ok((s, k)) => format!("이미지 {s}개 저장{}", if k > 0 { format!(", {k}개는 형식 미지원") } else { String::new() }),
                                Err(e) => format!("{e:#}"),
                            });
                            suite_ui::reveal(&dir);
                        }
                        ui.close();
                    }
                });
                ui.menu_button("이미지→PDF 설정", |ui| {
                    ui.radio_value(&mut self.img_opts.page, ops::PageSize::A4, "A4 (방향 자동)");
                    ui.radio_value(&mut self.img_opts.page, ops::PageSize::Image, "이미지 크기 그대로");
                    ui.add_enabled(self.img_opts.page == ops::PageSize::A4, egui::Slider::new(&mut self.img_opts.margin_mm, 0.0..=40.0).text("여백 mm"));
                });
                let target = self.saved_path.clone().or_else(|| match self.sources.as_slice() {
                    [one] if !self.dirty => one.path.clone(),
                    _ => None,
                });
                ui.menu_button("📤 보내기", |ui| match &target {
                    Some(p) => {
                        if let Some(msg) = suite_ui::send_to_menu(ui, "pdf", std::slice::from_ref(p), &["zip:compress-gui"]) {
                            self.toast.show(&ctx, msg);
                        }
                    }
                    None => {
                        ui.label("먼저 저장하세요");
                    }
                });
                ui.separator();
                if ui.selectable_label(self.fit == Fit::Width, "너비 맞춤").clicked() { self.fit = Fit::Width; }
                if ui.selectable_label(self.fit == Fit::Page, "쪽 맞춤").clicked() { self.fit = Fit::Page; }
                if ui.button("－").clicked() { self.fit = Fit::Percent(self.current_percent() * 0.8); }
                if ui.button("＋").clicked() { self.fit = Fit::Percent(self.current_percent() * 1.25); }
                ui.separator();
                if ui.button("⟲").on_hover_text("왼쪽 회전").clicked() { self.rotate_selected(270); }
                if ui.button("⟳").on_hover_text("오른쪽 회전").clicked() { self.rotate_selected(90); }
                if ui.button("🗑").on_hover_text("삭제").clicked() { self.delete_selected(); }
                if ui.add_enabled(self.dirty, egui::Button::new("💾 저장")).clicked() { self.save_in_place(&ctx); }
            });
        });
    }

    fn current_percent(&self) -> f32 {
        match self.fit {
            Fit::Percent(p) => p,
            _ => 1.0,
        }
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if self.pages.is_empty() {
                    ui.weak("PDF·이미지를 끌어다 놓거나 [파일]에서 여세요");
                    return;
                }
                ui.label(format!("{} / {}쪽", self.current + 1, self.pages.len()));
                let sel = self.selected.iter().filter(|&&s| s).count();
                if sel > 0 {
                    ui.weak(format!("· {sel}쪽 선택"));
                }
                ui.weak(format!("· 원본 {}개", self.sources.len()));
                let n = self.au.count();
                if n > 0 {
                    ui.weak(format!("· 새 주석 {n}개"));
                }
                if let Some(p) = self.pages.get(self.current) {
                    ui.weak(format!("· {} {}쪽", self.sources[p.src].name, p.page));
                }
                if self.dirty {
                    ui.colored_label(egui::Color32::from_rgb(240, 190, 80), "· 저장 안 됨");
                }
            });
        });
    }

    fn thumbnails(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("thumbs").exact_size(170.0).show(ui, |ui| {
            let row_h = 190.0;
            let mut clicked: Option<(usize, egui::Modifiers)> = None;
            let mut budget = 3; // 프레임당 렌더 수 제한(스크롤 끊김 방지)
            let n = self.pages.len();
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, row_h, n, |ui, range| {
                for i in range {
                    let p = self.pages[i];
                    let key = (p.src, p.page, p.rotate, 140);
                    let tex = if self.thumbs.contains_key(&key) || budget > 0 {
                        if !self.thumbs.contains_key(&key) {
                            budget -= 1;
                        }
                        self.texture(&ctx, key, true)
                    } else {
                        ctx.request_repaint();
                        None
                    };
                    let frame = egui::Frame::new()
                        .inner_margin(4.0)
                        .corner_radius(4.0)
                        .fill(if self.selected[i] { ui.visuals().selection.bg_fill.gamma_multiply(0.5) } else { egui::Color32::TRANSPARENT })
                        .stroke(if i == self.current { egui::Stroke::new(2.0, ui.visuals().selection.stroke.color) } else { egui::Stroke::NONE });
                    let resp = frame
                        .show(ui, |ui| {
                            ui.set_height(row_h - 12.0);
                            ui.vertical_centered(|ui| {
                                match &tex {
                                    Some(t) => {
                                        let s = t.resolution_vec2();
                                        let scale = (140.0 / s.x).min(150.0 / s.y);
                                        ui.image((t.id(), s * scale));
                                    }
                                    None => {
                                        let (r, _) = ui.allocate_exact_size(egui::vec2(106.0, 150.0), egui::Sense::hover());
                                        ui.painter().rect_filled(r, 2.0, egui::Color32::from_gray(200));
                                    }
                                }
                                let rot = if p.rotate != 0 { format!(" ⟳{}°", p.rotate) } else { String::new() };
                                ui.label(egui::RichText::new(format!("{}{rot}", i + 1)).small());
                            });
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.clicked() {
                        clicked = Some((i, ui.input(|i| i.modifiers)));
                    }
                }
            });
            if let Some((i, m)) = clicked {
                if m.command {
                    self.selected[i] = !self.selected[i];
                } else if m.shift {
                    let a = self.anchor.unwrap_or(self.current);
                    let (lo, hi) = (a.min(i), a.max(i));
                    self.selected.iter_mut().enumerate().for_each(|(k, s)| *s = (lo..=hi).contains(&k));
                } else {
                    self.selected.iter_mut().for_each(|s| *s = false);
                    self.anchor = Some(i);
                }
                self.current = i;
            }
        });
    }

    fn page_view(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(p) = self.pages.get(self.current).copied() else {
            ui.centered_and_justified(|ui| ui.label("PDF나 이미지를 끌어다 놓으세요"));
            return;
        };
        let avail = ui.available_size() - egui::vec2(24.0, 24.0);
        let ppp = ctx.pixels_per_point();
        let size_pt = self.sources[p.src]
            .view
            .as_ref()
            .and_then(|d| render::page_size(d, p.page - 1, p.rotate))
            .unwrap_or((595.0, 842.0));
        let display_w = match self.fit {
            Fit::Width => avail.x,
            Fit::Page => avail.x.min(avail.y * size_pt.0 / size_pt.1),
            Fit::Percent(pct) => size_pt.0 * pct * 96.0 / 72.0,
        }
        .max(50.0);
        // 렌더 해상도는 64px 단위로 묶어 창 크기 변경 시 과도한 재렌더를 막는다
        let px = (((display_w * ppp) as u32).div_ceil(64) * 64).min(6000);
        let key = (p.src, p.page, p.rotate, px);
        let tex = self.texture(&ctx, key, false);
        let geom = self.geom(p);
        self.au.on_page(p.uid);
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(12.0);
                match tex {
                    Some(t) => {
                        let s = t.resolution_vec2();
                        let (r, resp) = ui.allocate_exact_size(s * (display_w / s.x), egui::Sense::click_and_drag());
                        ui.painter().image(t.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                        if let Some(g) = geom {
                            self.au.overlay(ui, r, &resp, p, g, self.sources[p.src].view.as_ref());
                        }
                    }
                    None => {
                        let h = display_w * size_pt.1 / size_pt.0;
                        let (r, resp) = ui.allocate_exact_size(egui::vec2(display_w, h), egui::Sense::click_and_drag());
                        ui.painter().rect_filled(r, 0.0, egui::Color32::WHITE);
                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, format!("{}쪽\n(미리보기 엔진 없음)", self.current + 1), egui::FontId::proportional(18.0), egui::Color32::GRAY);
                        if let Some(g) = geom {
                            self.au.overlay(ui, r, &resp, p, g, None);
                        }
                    }
                }
                ui.add_space(12.0);
            });
        });
    }

    fn password_modal(&mut self, ctx: &egui::Context) {
        let Some((path, text, wrong)) = &mut self.password_prompt else { return };
        let (mut ok, mut cancel) = (false, false);
        egui::Modal::new(egui::Id::unique("pdfpw")).show(ctx, |ui| {
            ui.heading("PDF 암호");
            ui.label(path.file_name().unwrap_or_default().to_string_lossy());
            if *wrong {
                ui.colored_label(egui::Color32::LIGHT_RED, "암호가 올바르지 않습니다");
            }
            let r = ui.add(egui::TextEdit::singleline(text).password(true));
            r.request_focus();
            ok = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                ok |= ui.button("열기").clicked();
                cancel = ui.button("취소").clicked();
            });
        });
        if cancel {
            self.password_prompt = None;
        } else if ok {
            let (path, text, _) = self.password_prompt.take().unwrap();
            self.add_file(&path, Some(&text));
        }
    }
}
