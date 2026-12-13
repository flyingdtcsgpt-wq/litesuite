//! lite-zip 화면: 시작(끌어다 놓기) / 압축 파일 보기 / 압축 만들기 / 작업 진행.

use crate::archive::{self, CompressOptions, EntryInfo, Kind, Progress};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use suite_core::{fsutil::human_size, settings};
use suite_ui::{dialog, egui, Toast};

pub enum Start {
    Home,
    Open(PathBuf),
    Compress(Vec<PathBuf>),
    /// 탐색기 메뉴에서 바로 풀기(끝나면 창 닫힘)
    Extract { files: Vec<PathBuf>, auto: bool },
    Error(String),
}

impl Start {
    pub fn from_verb(verb: &str, files: Vec<PathBuf>) -> Start {
        match verb {
            "extract-here" => Start::Extract { files, auto: false },
            "extract-auto" => Start::Extract { files, auto: true },
            _ => Start::Compress(files),
        }
    }
}

pub fn run(start: Start) {
    let size = match start {
        Start::Extract { .. } => [460.0, 170.0],
        _ => [760.0, 520.0],
    };
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 압축",
        suite_ui::native_options("litesuite-zip", size),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(App::new(start)))
        }),
    );
}

type JobFn = Arc<dyn Fn(Option<String>, &Progress) -> anyhow::Result<JobDone> + Send + Sync>;

struct JobDone {
    message: String,
    reveal: Option<PathBuf>,
    /// 사용자가 꼭 봐야 하는 알림(담지 못한 파일 등). 있으면 창을 저절로 닫지 않는다.
    warnings: Vec<String>,
}

struct Job {
    title: String,
    run: JobFn,
    progress: Arc<Progress>,
    handle: Option<JoinHandle<anyhow::Result<JobDone>>>,
    /// 성공하면 창을 닫는다(탐색기 메뉴에서 호출된 경우)
    close_on_success: bool,
}

impl Job {
    fn start(title: String, run: JobFn, password: Option<String>, close_on_success: bool) -> Job {
        let progress = Progress::new();
        let (r, p) = (run.clone(), progress.clone());
        let handle = std::thread::spawn(move || r(password, &p));
        Job { title, run, progress, handle: Some(handle), close_on_success }
    }
}

struct Browse {
    path: PathBuf,
    kind: Kind,
    entries: Vec<EntryInfo>,
    /// 원본 크기 합계, 압축된 크기 합계(목록을 읽을 때 한 번만 센다)
    totals: (u64, u64),
    /// 그림 파일 수(있으면 이미지 뷰어로 넘겨 볼 수 있다)
    images: usize,
    password: Option<String>,
    filter: String,
    /// 지금 검색어로 걸러 낸 줄 번호. 검색어가 바뀔 때만 다시 만든다(항목이 수만 개여도 프레임마다 훑지 않게).
    shown: Option<(String, Vec<usize>)>,
    selected: Option<usize>,
    preview: Option<Preview>,
    preview_job: Option<PreviewJob>,
}

/// 백그라운드에서 읽는 미리보기. 다른 항목을 누르거나 화면을 떠나면 버려지면서 읽기를 멈춘다.
struct PreviewJob {
    index: usize,
    rx: std::sync::mpsc::Receiver<Preview>,
    progress: Arc<Progress>,
}

impl Drop for PreviewJob {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }
}

enum Preview {
    Text(String),
    Image(egui::TextureHandle, [f32; 2]),
    Note(String),
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CompressPreset {
    format: String,
    level: u8,
}

struct Compress {
    sources: Vec<PathBuf>,
    kind: Kind,
    level: u8,
    password: String,
    password2: String,
    use_password: bool,
    output: String,
    preset_name: String,
}

impl Compress {
    fn new(sources: Vec<PathBuf>) -> Compress {
        let last: Option<CompressPreset> = settings::load::<Option<CompressPreset>>("zip");
        let kind = last.as_ref().map(|p| kind_from(&p.format)).unwrap_or(Kind::Zip);
        let output = if sources.is_empty() { String::new() } else { archive::default_output(&sources, kind).display().to_string() };
        Compress {
            sources,
            kind,
            level: last.map(|p| p.level).unwrap_or(6),
            password: String::new(),
            password2: String::new(),
            use_password: false,
            output,
            preset_name: String::new(),
        }
    }
    fn refresh_output(&mut self) {
        if !self.sources.is_empty() {
            self.output = archive::default_output(&self.sources, self.kind).display().to_string();
        }
    }
}

fn kind_from(s: &str) -> Kind {
    match s {
        "7z" => Kind::SevenZ,
        "tar.gz" => Kind::TarGz,
        "tar" => Kind::Tar,
        _ => Kind::Zip,
    }
}

enum Screen {
    Home,
    Browse(Browse),
    Compress(Compress),
}

struct PasswordPrompt {
    text: String,
    wrong: bool,
    /// 다시 시도할 작업(풀기) 또는 목록 다시 읽기
    retry: Retry,
}

enum Retry {
    Job { title: String, run: JobFn, close_on_success: bool },
    List(PathBuf),
}

struct App {
    screen: Screen,
    job: Option<Job>,
    result: Option<(bool, String, Option<PathBuf>)>,
    /// 마지막 작업에서 담지 못한 파일 목록과, 그 목록 창을 띄워 두었는지
    warnings: Vec<String>,
    show_warnings: bool,
    prompt: Option<PasswordPrompt>,
    toast: Toast,
    pending_extract: Vec<(PathBuf, bool)>,
    shell_mode: bool,
    fatal: Option<String>,
}

impl App {
    fn new(start: Start) -> App {
        let mut app = App {
            screen: Screen::Home,
            job: None,
            result: None,
            warnings: vec![],
            show_warnings: false,
            prompt: None,
            toast: Toast::default(),
            pending_extract: vec![],
            shell_mode: false,
            fatal: None,
        };
        match start {
            Start::Home => {}
            Start::Open(p) => app.open_archive(p, None),
            Start::Compress(files) => app.screen = Screen::Compress(Compress::new(files)),
            Start::Extract { files, auto } => {
                app.shell_mode = true;
                app.pending_extract = files.into_iter().map(|f| (f, auto)).collect();
                app.pending_extract.reverse();
            }
            Start::Error(e) => app.fatal = Some(e),
        }
        app
    }

    fn open_archive(&mut self, path: PathBuf, password: Option<String>) {
        let Some(kind) = archive::detect(&path) else {
            self.result = Some((false, format!("압축 파일이 아닙니다: {}", path.display()), None));
            return;
        };
        match archive::list(&path, password.as_deref()) {
            Ok(entries) => {
                let totals = entries.iter().fold((0, 0), |t, e| (t.0 + e.size, t.1 + e.packed));
                let images = entries.iter().filter(|e| !e.is_dir && is_image_name(&e.name)).count();
                self.screen = Screen::Browse(Browse {
                    path,
                    kind,
                    entries,
                    totals,
                    images,
                    password,
                    filter: String::new(),
                    shown: None,
                    selected: None,
                    preview: None,
                    preview_job: None,
                });
            }
            Err(e) => match archive::password_error(&e) {
                Some(pe) => {
                    self.prompt = Some(PasswordPrompt {
                        text: String::new(),
                        wrong: matches!(pe, archive::PasswordError::Wrong) || password.is_some(),
                        retry: Retry::List(path),
                    })
                }
                None => self.result = Some((false, format!("{e:#}"), None)),
            },
        }
    }

    fn extract_job(path: PathBuf, dest: Option<PathBuf>) -> (String, JobFn) {
        let title = format!("풀기: {}", path.file_name().unwrap_or_default().to_string_lossy());
        let run: JobFn = Arc::new(move |pw: Option<String>, p: &Progress| {
            let dest = match &dest {
                Some(d) => d.clone(),
                None => archive::auto_dest(&path, &archive::list(&path, pw.as_deref())?),
            };
            let st = archive::extract(&path, &dest, pw.as_deref(), p)?;
            Ok(JobDone {
                message: format!("{}개 파일 ({}) 풀기 완료 → {}", st.files, human_size(st.bytes), st.dest.display()),
                reveal: Some(st.dest),
                warnings: vec![],
            })
        });
        (title, run)
    }

    fn start_job(&mut self, title: String, run: JobFn, password: Option<String>, close_on_success: bool) {
        self.result = None;
        self.warnings.clear();
        self.show_warnings = false;
        self.job = Some(Job::start(title, run, password, close_on_success));
    }

    fn handle_drop(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() || self.job.is_some() {
            return;
        }
        if let Screen::Compress(c) = &mut self.screen {
            for f in files {
                if !c.sources.contains(&f) {
                    c.sources.push(f);
                }
            }
            c.refresh_output();
            return;
        }
        if files.len() == 1 && archive::detect(&files[0]).is_some() {
            self.open_archive(files[0].clone(), None);
        } else {
            self.screen = Screen::Compress(Compress::new(files));
        }
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.job else { return };
        if !job.handle.as_ref().is_some_and(|h| h.is_finished()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        let job = self.job.take().unwrap();
        match job.handle.unwrap().join() {
            Ok(Ok(done)) => {
                // 담지 못한 파일이 있으면 창을 닫지 않고 목록을 보여 준다
                if job.close_on_success && self.pending_extract.is_empty() && done.warnings.is_empty() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                self.show_warnings = !done.warnings.is_empty();
                self.warnings = done.warnings;
                self.result = Some((true, done.message, done.reveal));
            }
            Ok(Err(e)) => match archive::password_error(&e) {
                Some(pe) => {
                    self.prompt = Some(PasswordPrompt {
                        text: String::new(),
                        wrong: matches!(pe, archive::PasswordError::Wrong),
                        retry: Retry::Job { title: job.title, run: job.run, close_on_success: job.close_on_success },
                    })
                }
                None => self.result = Some((false, format!("{e:#}"), None)),
            },
            Err(_) => self.result = Some((false, "작업 중 오류가 발생했습니다".into(), None)),
        }
    }
}

impl suite_ui::eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_drop(suite_ui::dropped_files(&ctx));
        self.poll_job(&ctx);
        if let Screen::Browse(b) = &mut self.screen {
            b.poll_preview();
        }

        // 탐색기 메뉴로 받은 풀기 작업을 하나씩 처리
        if self.job.is_none() && self.prompt.is_none() {
            if let Some((path, auto)) = self.pending_extract.pop() {
                let dest = if auto { None } else { path.parent().map(Path::to_path_buf) };
                let (title, run) = App::extract_job(path, dest);
                self.start_job(title, run, None, true);
            }
        }

        if let Some(msg) = &self.fatal {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.colored_label(egui::Color32::LIGHT_RED, msg);
            });
            return;
        }

        if !self.shell_mode {
            self.top_bar(ui);
        }
        self.bottom_bar(ui);

        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(job) = &self.job {
                ui.add_space(8.0);
                ui.heading(&job.title);
                let cur = job.progress.current.lock().map(|s| s.clone()).unwrap_or_default();
                if suite_ui::progress_ui(ui, job.progress.fraction(), &cur) {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
                return;
            }
            if self.shell_mode {
                ui.label("작업 대기 중…");
                return;
            }
            let mut action = None;
            match &mut self.screen {
                Screen::Home => home_ui(ui, &mut action),
                Screen::Browse(b) => browse_ui(ui, b, &mut action),
                Screen::Compress(c) => compress_ui(ui, c, &mut action, &mut self.toast),
            }
            if let Some(a) = action {
                self.apply(a, &ctx);
            }
        });

        self.password_modal(&ctx);
        self.warnings_window(&ctx);
        suite_ui::drop_overlay(&ctx, "놓으면 열기(압축 파일) / 압축하기(일반 파일)");
        self.toast.ui(&ctx);
    }
}

enum Action {
    OpenDialog,
    CompressDialog,
    ExtractAuto,
    ExtractHere,
    ExtractTo,
    Test,
    SaveEntry(String),
    Preview(usize),
    StartCompress,
    /// 압축 속 그림을 풀지 않고 이미지 뷰어로 넘겨 본다
    ViewImages,
}

impl App {
    fn apply(&mut self, a: Action, ctx: &egui::Context) {
        match a {
            Action::OpenDialog => {
                if let Some(p) = dialog::pick_file(&[("압축 파일", suite_core::catalog::PACK_EXTS)]) {
                    self.open_archive(p, None);
                }
            }
            Action::CompressDialog => {
                let files = dialog::pick_files(&[]);
                if !files.is_empty() {
                    self.screen = Screen::Compress(Compress::new(files));
                }
            }
            Action::ExtractAuto | Action::ExtractHere | Action::ExtractTo => {
                let Screen::Browse(b) = &self.screen else { return };
                let dest = match a {
                    Action::ExtractAuto => None,
                    Action::ExtractHere => b.path.parent().map(Path::to_path_buf),
                    _ => match dialog::pick_folder() {
                        Some(d) => Some(d),
                        None => return,
                    },
                };
                let pw = b.password.clone();
                let (title, run) = App::extract_job(b.path.clone(), dest);
                self.start_job(title, run, pw, false);
            }
            Action::ViewImages => {
                let Screen::Browse(b) = &self.screen else { return };
                let r = suite_core::handoff::send_files("view", "zip", std::slice::from_ref(&b.path));
                self.toast.show(ctx, r.map(|_| "이미지 뷰어로 열었습니다".to_string()).unwrap_or_else(|e| format!("{e:#}")));
            }
            Action::Test => {
                let Screen::Browse(b) = &self.screen else { return };
                let (path, pw) = (b.path.clone(), b.password.clone());
                let title = format!("검사: {}", path.file_name().unwrap_or_default().to_string_lossy());
                let run: JobFn = Arc::new(move |pw: Option<String>, p: &Progress| {
                    let (files, bytes) = archive::test(&path, pw.as_deref(), p)?;
                    Ok(JobDone { message: format!("이상 없음: 파일 {files}개, {}", human_size(bytes)), reveal: None, warnings: vec![] })
                });
                self.start_job(title, run, pw, false);
            }
            Action::SaveEntry(name) => {
                let Screen::Browse(b) = &self.screen else { return };
                let file_name = name.rsplit('/').next().unwrap_or("file").to_string();
                if let Some(dst) = dialog::save_file(&file_name, &[]) {
                    // 메모리에 올리지 않고 디스크로 바로 흘려 쓴다(몇 GB짜리도 되고, 진행률·취소가 있다)
                    let (path, pw) = (b.path.clone(), b.password.clone());
                    let title = format!("꺼내기: {file_name}");
                    let run: JobFn = Arc::new(move |pw: Option<String>, p: &Progress| {
                        let n = archive::extract_entry(&path, &name, pw.as_deref(), &dst, p)?;
                        Ok(JobDone { message: format!("{} 꺼냄 → {}", human_size(n), dst.display()), reveal: Some(dst.clone()), warnings: vec![] })
                    });
                    self.start_job(title, run, pw, false);
                }
            }
            Action::Preview(i) => {
                let Screen::Browse(b) = &mut self.screen else { return };
                b.start_preview(ctx, i);
            }
            Action::StartCompress => {
                let Screen::Compress(c) = &self.screen else { return };
                if c.use_password && c.password != c.password2 {
                    self.toast.show(ctx, "암호가 서로 다릅니다");
                    return;
                }
                let _ = settings::save("zip", &Some(CompressPreset { format: c.kind.ext().into(), level: c.level }));
                let sources = c.sources.clone();
                let out = PathBuf::from(&c.output);
                let opts = CompressOptions {
                    kind: c.kind,
                    level: c.level,
                    password: c.use_password.then(|| c.password.clone()),
                };
                let title = format!("압축: {}", out.file_name().unwrap_or_default().to_string_lossy());
                let run: JobFn = Arc::new(move |_pw, p: &Progress| {
                    let st = archive::compress(&sources, &out, &opts, p)?;
                    let mut message = format!("압축 완료: {} ({}, 파일 {}개)", out.display(), human_size(st.size), st.files);
                    if !st.skipped.is_empty() {
                        message = format!("{}개는 담지 못함 · {message}", st.skipped.len());
                    }
                    let warnings = st.skipped.iter().map(|s| format!("{} — {}", s.name, s.reason)).collect();
                    Ok(JobDone { message, reveal: Some(out.clone()), warnings })
                });
                let close = self.shell_mode;
                self.start_job(title, run, None, close);
            }
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("열기").clicked() {
                    action = Some(Action::OpenDialog);
                }
                if ui.button("🗜 새 압축").clicked() {
                    action = Some(Action::CompressDialog);
                }
                if let Screen::Browse(b) = &self.screen {
                    ui.separator();
                    if ui.button("알아서 풀기").on_hover_text("폴더 하나면 그대로, 아니면 이름 폴더를 만들어 풉니다").clicked() {
                        action = Some(Action::ExtractAuto);
                    }
                    if ui.button("여기에 풀기").clicked() {
                        action = Some(Action::ExtractHere);
                    }
                    if ui.button("다른 곳에…").clicked() {
                        action = Some(Action::ExtractTo);
                    }
                    if ui.button("검사").on_hover_text("풀지 않고 끝까지 읽어 손상 여부를 확인합니다(CRC·암호 인증값)").clicked() {
                        action = Some(Action::Test);
                    }
                    if b.images > 0 && ui.button(format!("🖼 그림 보기({})", b.images)).on_hover_text("풀지 않고 이미지 뷰어로 넘겨 봅니다").clicked() {
                        action = Some(Action::ViewImages);
                    }
                    ui.separator();
                    ui.label(format!("{} · {}개 항목", b.kind.label(), b.entries.len()));
                }
            });
        });
        if let Some(a) = action {
            let ctx = ui.ctx().clone();
            self.apply(a, &ctx);
        }
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        let Some((ok, msg, reveal)) = self.result.clone() else { return };
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                let warned = ok && !self.warnings.is_empty();
                let color = match (ok, warned) {
                    (false, _) => egui::Color32::LIGHT_RED,
                    (true, true) => egui::Color32::from_rgb(220, 160, 60),
                    (true, false) => egui::Color32::from_rgb(80, 170, 100),
                };
                ui.colored_label(color, if !ok { "✖" } else if warned { "⚠" } else { "✔" });
                // 오른쪽 단추들이 잘리지 않게 먼저 자리를 잡고, 남는 폭에 글을 넣는다
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("닫기").clicked() {
                        self.result = None;
                        self.show_warnings = false;
                    }
                    if let Some(p) = &reveal {
                        if ui.button("폴더 열기").clicked() {
                            suite_ui::reveal(p);
                        }
                    }
                    if warned && ui.button(format!("담지 못한 파일 {}개", self.warnings.len())).clicked() {
                        self.show_warnings = true;
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(msg).truncate());
                    });
                });
            });
        });
    }

    /// 담지 못한 파일 목록. 압축은 끝났지만 빠진 것이 있다는 사실을 놓치지 않게 따로 띄운다.
    fn warnings_window(&mut self, ctx: &egui::Context) {
        if !self.show_warnings || self.warnings.is_empty() {
            return;
        }
        let mut open = true;
        let mut close = false;
        egui::Window::new("담지 못한 파일")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("압축은 끝났지만 아래 {}개는 읽을 수 없어 빠졌습니다.", self.warnings.len()));
                ui.weak("다른 프로그램이 쓰는 파일이면 그 프로그램을 닫고 다시 압축하세요.");
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, true]).show_rows(
                    ui,
                    ui.text_style_height(&egui::TextStyle::Body),
                    self.warnings.len(),
                    |ui, rows| {
                        for line in &self.warnings[rows] {
                            ui.add(egui::Label::new(line).truncate());
                        }
                    },
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("목록 복사").clicked() {
                        ui.ctx().copy_text(self.warnings.join("\n"));
                    }
                    close = ui.button("확인").clicked();
                });
            });
        if !open || close {
            self.show_warnings = false;
        }
    }

    fn password_modal(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.prompt else { return };
        let mut submit = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("pw")).show(ctx, |ui| {
            ui.heading("암호 입력");
            if prompt.wrong {
                ui.colored_label(egui::Color32::LIGHT_RED, "암호가 올바르지 않습니다. 다시 입력하세요.");
            } else {
                ui.label("암호로 보호된 압축 파일입니다.");
            }
            let r = ui.add(egui::TextEdit::singleline(&mut prompt.text).password(true).desired_width(260.0));
            r.request_focus();
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            ui.horizontal(|ui| {
                submit |= ui.button("확인").clicked();
                cancel = ui.button("취소").clicked();
            });
        });
        if cancel {
            self.prompt = None;
            if self.shell_mode {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if submit {
            let p = self.prompt.take().unwrap();
            match p.retry {
                Retry::List(path) => self.open_archive(path, Some(p.text)),
                Retry::Job { title, run, close_on_success } => self.start_job(title, run, Some(p.text), close_on_success),
            }
        }
    }
}

/// 압축 속 이름이 그림 파일인가(확장자로 본다).
fn is_image_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| suite_core::catalog::IMAGE_EXTS.iter().any(|x| x.eq_ignore_ascii_case(ext)))
}

fn home_ui(ui: &mut egui::Ui, action: &mut Option<Action>) {
    ui.vertical_centered(|ui| {
        ui.add_space(70.0);
        ui.heading("LiteSuite 압축");
        ui.label("압축 파일을 끌어다 놓으면 열고, 일반 파일·폴더를 놓으면 압축합니다.");
        ui.add_space(16.0);
        if ui.add_sized([220.0, 34.0], egui::Button::new("압축 파일 열기")).clicked() {
            *action = Some(Action::OpenDialog);
        }
        if ui.add_sized([220.0, 34.0], egui::Button::new("파일 압축하기")).clicked() {
            *action = Some(Action::CompressDialog);
        }
        ui.add_space(12.0);
        ui.weak("지원: ZIP · 7Z · TAR · TAR.GZ (압축/해제) · RAR · TAR.BZ2 · TAR.XZ · TAR.ZST · GZ/BZ2/XZ/ZST (해제)");
    });
}

fn browse_ui(ui: &mut egui::Ui, b: &mut Browse, action: &mut Option<Action>) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(b.path.display().to_string()).strong());
    });
    ui.horizontal(|ui| {
        ui.label("🔍");
        ui.add(egui::TextEdit::singleline(&mut b.filter).hint_text("이름으로 거르기").desired_width(220.0));
        ui.weak(format!("원본 {} · 압축 {}", human_size(b.totals.0), human_size(b.totals.1)));
    });
    ui.separator();

    if b.shown.as_ref().is_none_or(|(f, _)| *f != b.filter) {
        let filter = b.filter.to_lowercase();
        let rows = (0..b.entries.len()).filter(|&i| filter.is_empty() || b.entries[i].name.to_lowercase().contains(&filter)).collect();
        b.shown = Some((b.filter.clone(), rows));
    }
    let visible: &[usize] = b.shown.as_ref().map(|(_, v)| v.as_slice()).unwrap_or_default();

    let preview_w = if b.preview.is_some() { 280.0 } else { 0.0 };
    if let Some(prev) = &b.preview {
        egui::Panel::right("preview").exact_size(preview_w).show(ui, |ui| {
            if let Some(i) = b.selected {
                let name = b.entries[i].name.clone();
                ui.label(egui::RichText::new(&name).strong());
                if ui.button("이 파일 꺼내기…").clicked() {
                    *action = Some(Action::SaveEntry(name));
                }
                ui.separator();
            }
            egui::ScrollArea::both().show(ui, |ui| match prev {
                Preview::Text(t) => {
                    ui.add(egui::Label::new(egui::RichText::new(t).monospace()).wrap());
                }
                Preview::Image(tex, size) => {
                    let w = ui.available_width().min(size[0]);
                    let h = w * size[1] / size[0].max(1.0);
                    ui.image((tex.id(), egui::vec2(w, h)));
                }
                Preview::Note(n) => {
                    ui.weak(n);
                }
            });
        });
    }

    use egui_extras::{Column, TableBuilder};
    TableBuilder::new(ui)
        .striped(true)
        .sense(egui::Sense::click())
        .column(Column::remainder().at_least(200.0).clip(true))
        .column(Column::exact(90.0))
        .column(Column::exact(90.0))
        .header(22.0, |mut h| {
            h.col(|ui| { ui.strong("이름"); });
            h.col(|ui| { ui.strong("크기"); });
            h.col(|ui| { ui.strong("압축"); });
        })
        .body(|body| {
            body.rows(22.0, visible.len(), |mut row| {
                let i = visible[row.index()];
                let e = &b.entries[i];
                row.set_selected(b.selected == Some(i));
                row.col(|ui| {
                    let icon = if e.is_dir { "📁" } else if e.encrypted { "🔒" } else { "📄" };
                    ui.add(egui::Label::new(format!("{icon} {}", e.name)).truncate().selectable(false));
                });
                row.col(|ui| { ui.label(if e.is_dir { String::new() } else { human_size(e.size) }); });
                row.col(|ui| { ui.weak(if e.is_dir { String::new() } else { human_size(e.packed) }); });
                if row.response().clicked() && !e.is_dir {
                    *action = Some(Action::Preview(i));
                }
            });
        });
}

impl Browse {
    /// 미리보기를 백그라운드에서 읽기 시작한다. 솔리드 7z는 앞 항목을 먼저 풀어야 해서 몇 초씩 걸릴 수 있는데,
    /// 그동안 창이 멈추지 않게 하고, 다른 항목을 누르면 앞선 읽기는 그만둔다.
    fn start_preview(&mut self, ctx: &egui::Context, i: usize) {
        self.selected = Some(i);
        self.preview = Some(Preview::Note("읽는 중…".into()));
        let (tx, rx) = std::sync::mpsc::channel();
        let progress = Progress::new();
        let (ctx, path, entry, pw, p) = (ctx.clone(), self.path.clone(), self.entries[i].clone(), self.password.clone(), progress.clone());
        std::thread::spawn(move || {
            let _ = tx.send(make_preview(&ctx, &path, &entry, pw.as_deref(), &p));
            ctx.request_repaint();
        });
        self.preview_job = Some(PreviewJob { index: i, rx, progress });
    }

    fn poll_preview(&mut self) {
        let Some(job) = &self.preview_job else { return };
        match job.rx.try_recv() {
            Ok(pv) => {
                if self.selected == Some(job.index) {
                    self.preview = Some(pv);
                }
                self.preview_job = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.preview_job = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}

fn make_preview(ctx: &egui::Context, path: &Path, e: &EntryInfo, password: Option<&str>, p: &Progress) -> Preview {
    let ext = suite_core::fsutil::ext_lower(Path::new(&e.name));
    let is_image = suite_core::catalog::IMAGE_EXTS.contains(&ext.as_str());
    let is_text = matches!(ext.as_str(), "txt" | "md" | "json" | "xml" | "csv" | "log" | "ini" | "yml" | "yaml" | "toml" | "html" | "css" | "js" | "py" | "rs" | "c" | "h" | "cpp" | "java" | "sh" | "bat");
    if !is_image && !is_text {
        return Preview::Note(format!("미리보기를 지원하지 않는 형식입니다 ({})", human_size(e.size)));
    }
    let limit = if is_image { 40 << 20 } else { 1 << 20 };
    if e.size > limit {
        return Preview::Note("파일이 커서 미리보기를 생략합니다".into());
    }
    match archive::read_entry(path, &e.name, password, limit, p) {
        Err(err) => Preview::Note(format!("읽기 실패: {err:#}")),
        Ok(bytes) if is_text => {
            let text = match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(e) => encoding_rs::EUC_KR.decode(e.as_bytes()).0.into_owned(),
            };
            Preview::Text(text)
        }
        Ok(bytes) => match image::load_from_memory(&bytes) {
            Ok(img) => {
                let img = img.thumbnail(800, 800).to_rgba8();
                let (w, h) = img.dimensions();
                let tex = suite_ui::texture_from_rgba(ctx, "preview", w, h, img.as_raw());
                Preview::Image(tex, [w as f32, h as f32])
            }
            Err(err) => Preview::Note(format!("이미지 해석 실패: {err}")),
        },
    }
}

fn compress_ui(ui: &mut egui::Ui, c: &mut Compress, action: &mut Option<Action>, toast: &mut Toast) {
    ui.heading("압축하기");
    ui.add_space(4.0);
    let mut remove = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_height(90.0);
        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
            for (i, s) in c.sources.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("✖").clicked() {
                        remove = Some(i);
                    }
                    ui.label(if s.is_dir() { "📁" } else { "📄" });
                    ui.add(egui::Label::new(s.display().to_string()).truncate());
                });
            }
            if c.sources.is_empty() {
                ui.weak("여기로 파일·폴더를 끌어다 놓으세요");
            }
        });
    });
    if let Some(i) = remove {
        c.sources.remove(i);
        c.refresh_output();
    }
    if ui.button("➕ 파일 추가").clicked() {
        c.sources.extend(dialog::pick_files(&[]));
        c.refresh_output();
    }
    ui.add_space(6.0);

    egui::Grid::new("opts").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("형식");
        ui.horizontal(|ui| {
            for k in [Kind::Zip, Kind::SevenZ, Kind::TarGz, Kind::Tar] {
                if ui.radio_value(&mut c.kind, k, k.label()).changed() {
                    c.refresh_output();
                }
            }
        });
        ui.end_row();

        ui.label("압축률");
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut c.level, 0..=9));
            ui.weak(match c.level { 0 => "저장만", 1..=3 => "빠르게", 4..=6 => "보통", _ => "최대" });
        });
        ui.end_row();

        ui.label("암호");
        ui.horizontal(|ui| {
            ui.add_enabled_ui(c.kind.supports_password(), |ui| {
                ui.checkbox(&mut c.use_password, "사용");
                if c.use_password {
                    ui.add(egui::TextEdit::singleline(&mut c.password).password(true).hint_text("암호").desired_width(130.0));
                    ui.add(egui::TextEdit::singleline(&mut c.password2).password(true).hint_text("확인").desired_width(130.0));
                }
            });
            if !c.kind.supports_password() {
                ui.weak("(ZIP·7Z만 지원)");
            } else if c.use_password {
                ui.weak(if c.kind == Kind::Zip { "AES-256" } else { "AES-256 + 파일 이름 숨김" });
            }
        });
        ui.end_row();

        ui.label("저장 위치");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut c.output).desired_width(380.0));
            if ui.button("…").clicked() {
                let name = Path::new(&c.output).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if let Some(p) = dialog::save_file(&name, &[]) {
                    c.output = p.display().to_string();
                }
            }
        });
        ui.end_row();

        ui.label("프리셋");
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("preset").selected_text("불러오기").show_ui(ui, |ui| {
                for name in settings::list_presets("zip") {
                    if ui.button(&name).clicked() {
                        if let Ok(p) = settings::load_preset::<CompressPreset>("zip", &name) {
                            c.kind = kind_from(&p.format);
                            c.level = p.level;
                            c.refresh_output();
                        }
                        ui.close();
                    }
                }
            });
            ui.add(egui::TextEdit::singleline(&mut c.preset_name).hint_text("이름").desired_width(110.0));
            if ui.button("현재 설정 저장").clicked() && !c.preset_name.trim().is_empty() {
                let p = CompressPreset { format: c.kind.ext().into(), level: c.level };
                match settings::save_preset("zip", &c.preset_name, &p) {
                    Ok(()) => toast.show(ui.ctx(), format!("프리셋 '{}' 저장(동기화 대상)", c.preset_name)),
                    Err(e) => toast.show(ui.ctx(), format!("저장 실패: {e:#}")),
                }
            }
        });
        ui.end_row();
    });
    ui.add_space(10.0);
    let ready = !c.sources.is_empty() && !c.output.trim().is_empty() && (!c.use_password || !c.password.is_empty());
    if ui.add_enabled(ready, egui::Button::new("압축 시작").min_size(egui::vec2(140.0, 32.0))).clicked() {
        *action = Some(Action::StartCompress);
    }
}
