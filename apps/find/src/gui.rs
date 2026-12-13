//! 검색 창.
//!
//! 글자를 칠 때마다 검색 스레드에 부탁하고(가장 나중 것만 돈다), 온 결과에서 **보이는 줄만** 그린다.
//! 결과가 수백만 줄이어도 한 프레임에 하는 일은 화면에 보이는 수십 줄뿐이다.
//! 목록은 직접 그린다: 스크롤 위치를 f64로 두어야 수백만 줄에서도 줄이 어긋나지 않는다.
//!
//! 글자판은 언제나 검색 칸에 있다. 위·아래·PgUp·PgDn·Enter는 검색 칸보다 먼저 가로채 목록에 쓴다.

use crate::index::{bytes_to_path, flag, Index, NONE};
use crate::scan::Progress;
use crate::search::{self, Kind, Mark, Scope, SortKey};
use crate::store::{self, Settings};
use crate::work::{self, Msg, Op, Reply, Request, Searcher};
use chrono::TimeZone;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;
use suite_core::fsutil::human_size;
use suite_ui::egui::{self, pos2, vec2, Align2, Color32, FontId, Key, Modifiers, Rangef, Rect, RichText, Sense, Stroke};

const ROW_H: f32 = 22.0;
const HEAD_H: f32 = 24.0;
const BAR_W: f32 = 14.0;
const FONT: f32 = 13.5;
/// 한 번에 여는 개수의 한도(실수로 수백 개를 여는 일을 막는다)
const OPEN_MAX: usize = 20;

const HELP: &str = "\
보고서 2024       두 낱말이 모두 든 이름
\"최종 보고서\"     빈칸까지 그대로
hwp|pdf          둘 중 하나
!임시             들어 있지 않은 것
*.hwp  a?.txt    * 아무 글자들, ? 한 글자
ㅂㄱㅅ            초성
문서\\  사진\\여름   폴더 이름으로(끝이 \\ 이면 그 폴더 안의 것 전부)
ext:jpg;png      확장자
size:>10mb  size:1mb..2mb
date:today  date:2024-05  date:>2024
file:  folder:  trash:   파일만 · 폴더만 · 휴지통만";

/// 창을 열거나 돌아왔을 때 색인을 새로 만드는 기준(분).
const REFRESH: [(u32, &str); 5] = [(0, "언제나"), (1, "1분 넘었으면"), (10, "10분 넘었으면"), (60, "1시간 넘었으면"), (u32::MAX, "하지 않음(F5로만)")];

fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn now_secs() -> i64 {
    chrono::Local::now().timestamp()
}

fn stamp(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    chrono::Local.timestamp_opt(secs, 0).single().map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

fn ago(secs: i64) -> String {
    match secs {
        i64::MIN..=59 => "방금".into(),
        60..=3599 => format!("{}분 전", secs / 60),
        3600..=86_399 => format!("{}시간 전", secs / 3600),
        _ => format!("{}일 전", secs / 86_400),
    }
}

/// 골라 둔 줄들(결과의 몇 번째 줄인지). 수백만 줄을 한꺼번에 골라도 가볍도록 비트로 둔다.
#[derive(Default)]
struct Sel {
    bits: Vec<u64>,
    count: usize,
    /// 지금 가리키는 줄(화살표 키가 움직이는 곳)
    cursor: Option<usize>,
    /// Shift로 범위를 고를 때의 시작 줄
    anchor: Option<usize>,
}

impl Sel {
    fn clear(&mut self) {
        *self = Sel::default();
    }

    fn has(&self, row: usize) -> bool {
        self.bits.get(row / 64).is_some_and(|w| w >> (row % 64) & 1 == 1)
    }

    fn set(&mut self, row: usize, on: bool) {
        if self.has(row) == on {
            return;
        }
        if self.bits.len() <= row / 64 {
            self.bits.resize(row / 64 + 1, 0);
        }
        self.bits[row / 64] ^= 1 << (row % 64);
        if on {
            self.count += 1;
        } else {
            self.count -= 1;
        }
    }

    /// 이 줄만 고른다.
    fn only(&mut self, row: usize) {
        self.bits.clear();
        self.count = 0;
        self.set(row, true);
        self.cursor = Some(row);
        self.anchor = Some(row);
    }

    /// 시작 줄부터 이 줄까지 고른다.
    fn extend_to(&mut self, row: usize) {
        let from = self.anchor.unwrap_or(row);
        self.bits.clear();
        self.count = 0;
        for r in from.min(row)..=from.max(row) {
            self.set(r, true);
        }
        self.cursor = Some(row);
        self.anchor = Some(from);
    }

    fn toggle(&mut self, row: usize) {
        let on = !self.has(row);
        self.set(row, on);
        self.cursor = Some(row);
        self.anchor = Some(row);
    }

    fn all(&mut self, n: usize) {
        self.bits = vec![u64::MAX; n.div_ceil(64)];
        if !n.is_multiple_of(64) {
            if let Some(last) = self.bits.last_mut() {
                *last = (1u64 << (n % 64)) - 1;
            }
        }
        self.count = n;
    }

    /// 고른 줄들(앞에서부터).
    fn rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.bits.iter().enumerate().flat_map(|(w, &bits)| {
            let mut b = bits;
            std::iter::from_fn(move || {
                (b != 0).then(|| {
                    let t = b.trailing_zeros() as usize;
                    b &= b - 1;
                    w * 64 + t
                })
            })
        })
    }
}

/// 지금 화면에 있는 결과.
struct View {
    ix: Arc<Index>,
    ids: Vec<u32>,
    files: u64,
    dirs: u64,
    bytes: u64,
    took: Duration,
    warnings: Vec<String>,
    marks: Vec<Mark>,
}

/// 검색을 다시 하는 까닭(결과가 왔을 때 화면을 어떻게 둘지).
#[derive(Clone, Copy, PartialEq)]
enum Why {
    /// 검색어나 조건을 바꿨다: 맨 위부터 보인다
    Typed,
    /// 정렬만 바꿨다: 고른 줄을 따라간다
    Resort,
    /// 색인이 바뀌었다: 보던 자리를 지킨다
    Swap,
}

enum Dialog {
    /// 열었을 때의 (찾을 곳, 찾지 않을 곳, 휴지통)
    Settings(Vec<PathBuf>, Vec<PathBuf>, bool),
    Delete(Vec<(PathBuf, u32)>),
}

/// 이번 프레임에 목록이 쓸 글쇠들.
#[derive(Default)]
struct Keys {
    /// 줄을 얼마나 옮길지
    step: i64,
    shift: bool,
    /// -1 맨 처음, 1 맨 끝
    edge: i8,
    open: bool,
    folder: bool,
}

struct Cols {
    name: Rangef,
    loc: Rangef,
    size: Rangef,
    date: Rangef,
    deleted: Option<Rangef>,
}

pub struct App {
    settings: Settings,
    query: String,
    /// 한글 등을 조합하는 중
    composing: bool,
    /// 조합 중인 글자가 검색어 맨 끝에 있다(마지막 글자가 아직 바뀔 수 있다)
    typing: bool,
    /// 마지막으로 부탁한 검색어와 그때의 `typing`
    asked: (String, bool),
    ix: Arc<Index>,
    /// 찾을 색인이 있다(처음 실행에서는 다 만들 때까지 없다)
    ready: bool,
    /// 이 폴더만 훑은 임시 색인을 쓴다(보관하지 않는다)
    only: Option<PathBuf>,
    /// 시작할 때 받은 폴더(보관된 색인에 들어 있는지 본 뒤 어떻게 할지 정한다)
    want_folder: Option<PathBuf>,
    building: Option<Arc<Progress>>,
    /// 색인을 만들지 못한 까닭(쓸 색인이 하나도 없을 때 목록 자리에 보인다)
    problem: Option<String>,
    /// 만드는 도중에 디스크가 또 바뀌었다: 끝나면 한 번 더 만든다
    again: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    searcher: Searcher,
    gen: u64,
    why: Why,
    waiting: bool,
    view: View,
    gone: Arc<HashSet<u32>>,
    sel: Sel,
    sel_bytes: u64,
    /// 목록이 위로 얼마나 올라가 있는지(픽셀)
    scroll: f64,
    /// 한 화면에 들어가는 줄 수
    page: usize,
    /// 이 줄이 보이게 스크롤을 맞춘다
    reveal: Option<usize>,
    /// 스크롤 막대를 잡은 자리(손잡이 위에서부터의 거리)
    grab: Option<f32>,
    toast: suite_ui::Toast,
    dialog: Option<Dialog>,
    /// 파일 작업 중: 그때의 색인(끝났을 때 같은 색인이어야 결과에서 줄을 뺄 수 있다)
    busy: Option<Arc<Index>>,
    was_focused: bool,
}

fn box_id() -> egui::Id {
    egui::Id::unique("find-box")
}

impl App {
    pub fn new(ctx: &egui::Context, query: String, folder: Option<PathBuf>) -> App {
        let mut settings = Settings::load();
        // 범위와 종류는 창마다 새로 시작한다(지난번에 "그림만"으로 두고 닫았다고 이번에도 그림만 나오면 헷갈린다)
        settings.opts.scope = Scope::All;
        settings.opts.kind = Kind::Any;
        let (tx, rx) = channel();
        let searcher = Searcher::start(tx.clone(), ctx.clone());
        work::load_cache(tx.clone(), ctx.clone(), settings.roots.clone());
        let ix = Arc::new(Index::empty());
        App {
            settings,
            asked: (query.clone(), false),
            query,
            composing: false,
            typing: false,
            view: View { ix: ix.clone(), ids: vec![], files: 0, dirs: 0, bytes: 0, took: Duration::ZERO, warnings: vec![], marks: vec![] },
            ix,
            ready: false,
            only: None,
            want_folder: folder,
            building: None,
            problem: None,
            again: false,
            tx,
            rx,
            searcher,
            gen: 0,
            why: Why::Typed,
            waiting: false,
            gone: Arc::default(),
            sel: Sel::default(),
            sel_bytes: 0,
            scroll: 0.0,
            page: 20,
            reveal: None,
            grab: None,
            toast: suite_ui::Toast::default(),
            dialog: None,
            busy: None,
            was_focused: true,
        }
    }

    // ───────── 색인 ─────────

    /// 휴지통이 색인을 만든 뒤로 바뀌었는지 뒤에서 알아본다(바뀌었으면 [`Msg::TrashSig`]를 받아 새로 만든다).
    /// 색인이 아직 "새것"이어도, 방금 지운 파일은 바로 찾을 수 있어야 한다.
    fn check_trash(&self, ctx: &egui::Context) {
        if self.settings.trash {
            let roots = self.only.clone().map_or_else(|| self.settings.roots.clone(), |dir| vec![dir]);
            work::check_trash(self.tx.clone(), ctx.clone(), roots);
        }
    }

    /// 새로 만들 때가 됐는지. `min_age`초보다 덜 됐으면 아직이다.
    fn is_stale(&self, ix: &Index, min_age: i64) -> bool {
        let age = now_secs() - ix.meta.built;
        if age < 0 {
            return true;
        }
        let minutes = self.settings.refresh_minutes;
        minutes != u32::MAX && age >= (minutes as i64 * 60).max(min_age)
    }

    fn on_cache(&mut self, ctx: &egui::Context, cache: Option<Index>, wanted: Vec<String>) {
        if let Some(dir) = self.want_folder.take() {
            let mut text = dir.display().to_string();
            if !text.ends_with(std::path::MAIN_SEPARATOR) {
                text.push(std::path::MAIN_SEPARATOR);
            }
            let inside = format!("\"{text}\" ");
            // 보관된 색인에 그 폴더가 들어 있으면 검색어 앞에 폴더를 붙여 그 안에서만 찾는다
            if cache.as_ref().is_some_and(|ix| !search::run(ix, &inside, &search::Opts::default()).0.ids.is_empty()) {
                self.query = format!("{inside}{}", self.query);
                self.move_caret_to_end(ctx);
            } else {
                // 색인에 없는 곳(USB·네트워크 드라이브, 빼 둔 폴더, 첫 실행): 그 폴더만 훑어 쓴다
                suite_ui::set_title(ctx, &format!("LiteSuite 파일 검색 — {}", dir.display()));
                self.only = Some(dir);
            }
        }
        match cache {
            Some(ix) if self.only.is_none() => {
                let stale = wanted != ix.meta.roots || ix.meta.source.is_empty() || self.is_stale(&ix, 0);
                self.set_index(ix);
                if stale {
                    self.start_build(ctx, false);
                } else {
                    self.check_trash(ctx);
                }
            }
            _ => self.start_build(ctx, true),
        }
    }

    fn move_caret_to_end(&self, ctx: &egui::Context) {
        if let Some(mut state) = egui::TextEdit::load_state(ctx, box_id()) {
            let end = egui::text::CCursor::new(self.query.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ctx, box_id());
        }
    }

    /// 색인을 새로 만든다. `urgent`: 사람이 기다린다(F5, 설정 바꿈). 아니면 낮은 순위로 조용히 만든다.
    fn start_build(&mut self, ctx: &egui::Context, urgent: bool) {
        if self.building.is_some() {
            self.again = true;
            return;
        }
        let gentle = self.ready && !urgent;
        self.problem = None;
        self.building = Some(work::rebuild(self.tx.clone(), ctx.clone(), &self.settings, self.only.clone(), gentle));
    }

    fn set_index(&mut self, ix: Index) {
        self.ix = Arc::new(ix);
        self.ready = true;
        self.gone = Arc::default();
        self.search(Why::Swap);
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Cache(cache, wanted) => self.on_cache(ctx, cache, wanted),
                Msg::TrashSig(sig) => {
                    if self.ready && self.building.is_none() && self.settings.trash && sig != self.ix.meta.trash_sig {
                        self.start_build(ctx, false);
                    }
                }
                Msg::Built(built) => {
                    let cancelled = self.building.take().is_some_and(|p| p.cancel.load(Relaxed));
                    match built {
                        Ok(ix) => self.set_index(ix),
                        Err(e) if !cancelled => {
                            self.toast.show(ctx, format!("색인을 만들지 못했습니다: {e}"));
                            self.problem = Some(e);
                        }
                        Err(_) => {}
                    }
                    if std::mem::take(&mut self.again) {
                        self.start_build(ctx, false);
                    }
                }
                Msg::Found(reply) => {
                    if reply.gen == self.gen {
                        self.show(*reply);
                    }
                }
                Msg::Done(done) => {
                    let same = self.busy.take().is_some_and(|ix| Arc::ptr_eq(&ix, &self.ix));
                    self.toast.show(ctx, done.message);
                    if same && !done.gone.is_empty() {
                        Arc::make_mut(&mut self.gone).extend(done.gone);
                        self.search(Why::Swap);
                    }
                    if done.changed {
                        self.start_build(ctx, false);
                    }
                }
            }
        }
    }

    /// 다른 창에서 일하다 돌아왔으면 그사이 파일이 바뀌었을 수 있다.
    fn watch_focus(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused && self.ready && self.building.is_none() {
            if self.is_stale(&self.ix, 15) {
                self.start_build(ctx, false);
            } else {
                self.check_trash(ctx);
            }
        }
        self.was_focused = focused;
    }

    // ───────── 검색 ─────────

    fn search(&mut self, why: Why) {
        self.gen += 1;
        // 아직 답을 못 받은 "맨 위부터"는 그대로 맨 위부터다
        self.why = if self.waiting && self.why == Why::Typed { Why::Typed } else { why };
        let (keep, keep_cursor) = if self.why == Why::Typed { (vec![], None) } else { self.kept_paths() };
        self.asked = (self.query.clone(), self.typing);
        self.waiting = true;
        self.searcher.ask(Request {
            gen: self.gen,
            ix: self.ix.clone(),
            query: self.query.clone(),
            opts: self.settings.opts,
            sort: self.settings.sort,
            composing: self.typing,
            gone: self.gone.clone(),
            keep,
            keep_cursor,
        });
    }

    /// 고른 줄들의 경로(새 결과에서 다시 찾아 고르기 위해). 너무 많으면 포기한다.
    fn kept_paths(&self) -> (Vec<Vec<u8>>, Option<Vec<u8>>) {
        let v = &self.view;
        let path = |row: usize| {
            let mut b = vec![];
            v.ix.path_bytes(v.ids[row], &mut b);
            b
        };
        let keep = if self.sel.count <= 2000 { self.sel.rows().filter(|&r| r < v.ids.len()).map(path).collect() } else { vec![] };
        (keep, self.sel.cursor.filter(|&r| r < v.ids.len()).map(path))
    }

    fn show(&mut self, r: Reply) {
        self.waiting = false;
        self.view = View { ix: r.ix, ids: r.found.ids, files: r.found.files, dirs: r.found.dirs, bytes: r.found.bytes, took: r.took, warnings: r.warnings, marks: r.marks };
        self.sel.clear();
        for row in r.kept {
            self.sel.set(row, true);
        }
        self.sel.cursor = r.cursor;
        self.sel.anchor = r.cursor;
        self.sel_changed();
        match (self.why, r.cursor) {
            (Why::Typed, _) | (Why::Resort, None) => self.scroll = 0.0,
            (Why::Resort, Some(row)) => self.reveal = Some(row),
            (Why::Swap, _) => {}
        }
    }

    fn sel_changed(&mut self) {
        let v = &self.view;
        self.sel_bytes = if self.sel.count == v.ids.len() { v.bytes } else { self.sel.rows().filter_map(|r| v.ids.get(r)).filter(|&&e| !v.ix.is_dir(e)).map(|&e| v.ix.size(e)).sum() };
    }

    /// 고른 항목들(많아도 `limit`개까지).
    fn picked(&self, limit: usize) -> Vec<u32> {
        self.sel.rows().filter_map(|r| self.view.ids.get(r).copied()).take(limit).collect()
    }

    // ───────── 고른 것으로 하는 일 ─────────

    fn open(&mut self, ctx: &egui::Context) {
        let picked = self.picked(OPEN_MAX + 1);
        if picked.len() > OPEN_MAX {
            self.toast.show(ctx, format!("한 번에 {OPEN_MAX}개까지만 엽니다"));
            return;
        }
        let ix = &self.view.ix;
        let mut missing = 0;
        for &e in &picked {
            let p = ix.real_path(e);
            if std::fs::symlink_metadata(&p).is_ok() {
                suite_ui::open_default(&p);
            } else {
                missing += 1;
            }
        }
        if missing > 0 {
            self.toast.show(ctx, "지금은 그 자리에 없습니다. F5로 색인을 새로 고치세요");
        }
    }

    /// 들어 있는 폴더를 연다(휴지통의 것은 원래 있던 폴더).
    fn open_folder(&mut self, ctx: &egui::Context) {
        let ix = &self.view.ix;
        let Some(e) = self.sel.cursor.filter(|&r| self.sel.has(r)).and_then(|r| self.view.ids.get(r).copied()).or_else(|| self.picked(1).first().copied()) else { return };
        let path = ix.path(e);
        let exists = |p: &std::path::Path| std::fs::symlink_metadata(p).is_ok();
        if ix.flags(e) & flag::TRASH == 0 && exists(&path) {
            suite_ui::select_in_folder(&path);
        } else if let Some(dir) = path.parent().filter(|d| exists(d)) {
            suite_ui::reveal(dir);
        } else {
            self.toast.show(ctx, "그 폴더가 지금은 없습니다");
        }
    }

    fn copy(&mut self, ctx: &egui::Context, full_path: bool) {
        const LIMIT: usize = 100_000;
        let picked = self.picked(LIMIT + 1);
        if picked.is_empty() {
            return;
        }
        if picked.len() > LIMIT {
            self.toast.show(ctx, "너무 많습니다(10만 개까지 복사합니다)");
            return;
        }
        let ix = &self.view.ix;
        let mut out = String::new();
        let mut buf = vec![];
        for (k, &e) in picked.iter().enumerate() {
            if k > 0 {
                out.push_str(if cfg!(windows) { "\r\n" } else { "\n" });
            }
            if full_path {
                ix.path_bytes(e, &mut buf);
                out.push_str(&String::from_utf8_lossy(&buf));
            } else {
                out.push_str(&ix.name_str(e));
            }
        }
        ctx.copy_text(out);
        self.toast.show(ctx, format!("{} {}개를 복사했습니다", if full_path { "경로" } else { "이름" }, picked.len()));
    }

    fn run(&mut self, ctx: &egui::Context, op: Op) {
        self.busy = Some(self.view.ix.clone());
        work::start_op(self.tx.clone(), ctx.clone(), op);
    }

    /// 휴지통의 것을 원래 자리로. 지운 폴더 안의 파일을 골랐으면 그 폴더째 되살린다(휴지통은 지운 단위로만 되돌린다).
    fn restore(&mut self, ctx: &egui::Context) {
        if self.busy.is_some() {
            return;
        }
        let ix = &self.view.ix;
        let mut seen = HashSet::new();
        let mut items = vec![];
        for e in self.picked(10_000) {
            if let Some((item, _)) = ix.trash_of(e) {
                if seen.insert(item.entry) {
                    items.push((item.clone(), ix.path(item.entry)));
                }
            }
        }
        if !items.is_empty() {
            self.run(ctx, Op::Restore(items));
        }
    }

    /// 휴지통 속의 것을 고른 폴더에 복사한다(휴지통은 그대로).
    fn copy_out(&mut self, ctx: &egui::Context) {
        if self.busy.is_some() {
            return;
        }
        let picked = self.picked(10_000);
        let Some(dir) = suite_ui::dialog::pick_folder() else { return };
        let ix = &self.view.ix;
        let items = picked.iter().map(|&e| (ix.real_path(e), bytes_to_path(ix.name(e)).into_os_string())).collect();
        self.run(ctx, Op::CopyOut(items, dir));
    }

    fn ask_delete(&mut self, ctx: &egui::Context) {
        const LIMIT: usize = 1000;
        let ix = &self.view.ix;
        let picked = self.picked(LIMIT + 1);
        if picked.len() > LIMIT {
            self.toast.show(ctx, format!("한 번에 {LIMIT}개까지만 휴지통으로 보냅니다"));
            return;
        }
        // 드라이브나 찾을 곳 자체는 지우지 않는다
        let items: Vec<(PathBuf, u32)> = picked.iter().filter(|&&e| ix.flags(e) & (flag::TRASH | flag::ROOT) == 0 && ix.parent(e) != NONE).map(|&e| (ix.path(e), e)).collect();
        if !items.is_empty() {
            self.dialog = Some(Dialog::Delete(items));
        }
    }

    // ───────── 화면 ─────────

    fn take_keys(&mut self, ctx: &egui::Context) -> Keys {
        let page = self.page.max(1) as i64;
        let mut k = ctx.input_mut(|i| {
            let mut k = Keys::default();
            for (key, by) in [(Key::ArrowDown, 1), (Key::ArrowUp, -1), (Key::PageDown, page), (Key::PageUp, -page)] {
                // Shift를 누른 것부터 센다(Shift 없는 무늬는 Shift를 누른 것도 맞는다)
                let shifted = i.count_and_consume_key(Modifiers::SHIFT, key) as i64;
                let plain = i.count_and_consume_key(Modifiers::NONE, key) as i64;
                k.shift |= shifted > 0;
                k.step += (shifted + plain) * by;
            }
            if i.consume_key(Modifiers::COMMAND, Key::Home) {
                k.edge = -1;
            }
            if i.consume_key(Modifiers::COMMAND, Key::End) {
                k.edge = 1;
            }
            k.folder = i.consume_key(Modifiers::COMMAND, Key::Enter);
            k.open = i.consume_key(Modifiers::NONE, Key::Enter);
            k
        });
        let (refresh, clear) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::F5), i.consume_key(Modifiers::NONE, Key::Escape)));
        if refresh {
            self.start_build(ctx, true);
        }
        if clear && !self.query.is_empty() {
            self.query.clear();
        }
        // 조합 중에 Enter는 글자를 굳히는 데 쓰인다
        if self.composing {
            k.open = false;
        }
        k
    }

    /// 한글 조합 상태를 따라간다: 조합 글자가 오면 조합 중, 굳으면 끝.
    fn watch_ime(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            for e in &i.events {
                match e {
                    egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => self.composing = !text.is_empty(),
                    egui::Event::Ime(egui::ImeEvent::Commit(_)) => self.composing = false,
                    _ => {}
                }
            }
        });
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, modal: bool) {
        let ctx = ui.ctx().clone();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let sep = std::path::MAIN_SEPARATOR;
            let edit = egui::TextEdit::singleline(&mut self.query)
                .id(box_id())
                .hint_text(format!("이름으로 찾기    예) 보고서 2024    *.hwp    ㅂㄱㅅ    사진{sep}    size:>100mb"))
                .font(FontId::proportional(17.0))
                .margin(egui::Margin::symmetric(8, 6))
                .desired_width((ui.available_width() - 150.0).max(120.0));
            let r = ui.add(edit);
            // 조합 중인 글자가 맨 끝에 있을 때만 "아직 치는 중"이다(가운데를 고치는 중이면 끝 글자는 이미 굳었다)
            let at_end = egui::TextEdit::load_state(&ctx, box_id()).and_then(|s| s.cursor.char_range()).is_none_or(|c| c.primary.index.max(c.secondary.index).0 >= self.query.chars().count());
            self.typing = self.composing && at_end;
            // 글자판은 늘 검색 칸에(다른 칸이나 메뉴가 쓰고 있을 때는 빼고)
            if !modal && ctx.memory(|m| m.focused().is_none()) && !egui::Popup::is_any_open(&ctx) {
                r.request_focus();
            }
            if ui.button("새로 고침").on_hover_text("색인을 새로 만든다 (F5)").clicked() {
                self.start_build(&ctx, true);
            }
            if ui.button("설정").clicked() {
                self.dialog = Some(Dialog::Settings(self.settings.roots.clone(), self.settings.excludes.clone(), self.settings.trash));
            }
        });
        let before = self.settings.opts;
        ui.horizontal(|ui| {
            let trashed = self.ix.meta.trashed;
            let can_trash = self.settings.trash;
            let o = &mut self.settings.opts;
            ui.selectable_value(&mut o.scope, Scope::All, "전체");
            ui.selectable_value(&mut o.scope, Scope::Files, "파일");
            ui.selectable_value(&mut o.scope, Scope::Dirs, "폴더");
            let label = if trashed > 0 { format!("휴지통 {}", commas(trashed)) } else { "휴지통".to_string() };
            ui.add_enabled_ui(can_trash, |ui| ui.selectable_value(&mut o.scope, Scope::Trash, label).on_disabled_hover_text("설정에서 '휴지통에 있는 것도 찾기'를 켜야 합니다"));
            ui.separator();
            egui::ComboBox::from_id_salt("kind").selected_text(o.kind.label()).show_ui(ui, |ui| {
                for k in Kind::ALL {
                    ui.selectable_value(&mut o.kind, k, k.label());
                }
            });
            ui.separator();
            ui.checkbox(&mut o.path, "경로에서도 찾기").on_hover_text("이름뿐 아니라 들어 있는 폴더들의 이름에서도 찾는다");
            ui.checkbox(&mut o.case, "대소문자 구분");
            ui.add_enabled(can_trash && o.scope != Scope::Trash, egui::Checkbox::new(&mut o.with_trash, "휴지통 것도 보이기"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new("검색어 쓰는 법").weak()).on_hover_ui(|ui| {
                    ui.label(RichText::new(HELP.replace('\\', std::path::MAIN_SEPARATOR_STR)).monospace());
                });
            });
        });
        ui.add_space(4.0);
        if self.settings.opts != before || self.asked.0 != self.query || self.asked.1 != self.typing {
            self.search(Why::Typed);
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let v = &self.view;
            if !self.ready {
                ui.label(if self.problem.is_some() { "색인이 없습니다" } else { "처음이라 색인을 만들고 있습니다" });
            } else {
                let mut text = format!("{}개", commas(v.ids.len() as u64));
                if v.files > 0 && v.dirs > 0 {
                    text.push_str(&format!(" (파일 {} · 폴더 {})", commas(v.files), commas(v.dirs)));
                }
                ui.label(text);
                if v.files > 0 {
                    ui.weak(human_size(v.bytes));
                }
                ui.weak(format!("{:.1}ms", v.took.as_secs_f64() * 1000.0));
            }
            if self.sel.count > 0 {
                ui.separator();
                ui.label(format!("{}개 고름 · {}", commas(self.sel.count as u64), human_size(self.sel_bytes)));
            }
            for w in &v.warnings {
                ui.colored_label(ui.visuals().warn_fg_color, w);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(p) = &self.building {
                    let seen = p.seen.load(Relaxed);
                    let text = if p.sorting.load(Relaxed) { format!("색인 정리 중 · {}개", commas(seen)) } else { format!("색인 만드는 중 · {}개", commas(seen)) };
                    ui.weak(text);
                    ui.spinner();
                    ctx.request_repaint_after(Duration::from_millis(100));
                } else if self.ready {
                    let m = &self.ix.meta;
                    let mut tip = format!("파일 {} · 폴더 {} · 휴지통 {}\n메모리 {} · 만드는 데 {:.1}초", commas(m.files), commas(m.dirs), commas(m.trashed), human_size(self.ix.memory()), m.took_ms as f64 / 1000.0);
                    if m.denied > 0 {
                        tip.push_str(&format!("\n권한이 없어 읽지 못한 폴더 {}개", commas(m.denied)));
                    }
                    if m.truncated {
                        tip.push_str("\n너무 많아 일부만 담았습니다");
                    }
                    ui.weak(format!("색인 {}개 · {}", commas(self.ix.len() as u64), ago(now_secs() - m.built))).on_hover_text(tip);
                    // "n분 전"이 흐르도록 가끔 다시 그린다(창을 보고 있을 때만)
                    if self.was_focused {
                        ctx.request_repaint_after(Duration::from_secs(30));
                    }
                }
                if self.busy.is_some() {
                    ui.weak("작업 중");
                    ui.spinner();
                }
                // 남는 자리에는 가리키는 것의 전체 경로
                if let Some(&e) = self.sel.cursor.and_then(|r| v.ids.get(r)) {
                    let mut text = v.ix.path(e).display().to_string();
                    if v.ix.flags(e) & flag::TRASH != 0 {
                        let when = stamp(v.ix.deleted(e));
                        text = if when.is_empty() { format!("휴지통 · {text}") } else { format!("휴지통({when}에 지움) · {text}") };
                    }
                    ui.add(egui::Label::new(RichText::new(text).weak()).truncate());
                }
            });
        });
    }

    fn columns(&self, x0: f32, x1: f32) -> Cols {
        let w = &self.settings.widths;
        let size_w = w[1].clamp(50.0, 200.0);
        let date_w = w[2].clamp(70.0, 260.0);
        let del_w = if self.settings.opts.scope == Scope::Trash { date_w } else { 0.0 };
        let name_w = w[0].clamp(120.0, (x1 - x0 - size_w - date_w - del_w - 60.0).max(120.0));
        let a = x0 + name_w;
        let c = (x1 - date_w - del_w).max(a);
        let b = (c - size_w).max(a);
        Cols { name: Rangef::new(x0, a), loc: Rangef::new(a, b), size: Rangef::new(b, c), date: Rangef::new(c, c + date_w), deleted: (del_w > 0.0).then(|| Rangef::new(c + date_w, c + date_w + del_w)) }
    }

    fn header(&mut self, ui: &mut egui::Ui, rect: Rect, cols: &Cols) {
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals().clone();
        let line = visuals.widgets.noninteractive.bg_stroke;
        painter.rect_filled(rect, 0.0, visuals.faint_bg_color);
        let mut cells = vec![(cols.name, "이름", SortKey::Name, false), (cols.loc, "위치", SortKey::Path, false), (cols.size, "크기", SortKey::Size, true), (cols.date, "수정한 날짜", SortKey::Modified, false)];
        if let Some(x) = cols.deleted {
            cells.push((x, "지운 날짜", SortKey::Deleted, false));
        }
        let mut clicked = None;
        for (x, label, key, right) in cells {
            let cell = Rect::from_x_y_ranges(x, rect.y_range());
            if cell.width() < 8.0 {
                continue;
            }
            let resp = ui.interact(cell, ui.scope_id().with(("head", label)), Sense::click());
            if resp.hovered() {
                painter.rect_filled(cell, 0.0, visuals.widgets.hovered.weak_bg_fill);
            }
            let active = self.settings.sort.key == key;
            let text = match (active, self.settings.sort.desc) {
                (false, _) => label.to_string(),
                (true, false) => format!("{label} ▲"),
                (true, true) => format!("{label} ▼"),
            };
            let color = if active { visuals.strong_text_color() } else { visuals.text_color() };
            let p = painter.with_clip_rect(cell.shrink2(vec2(4.0, 0.0)).intersect(rect));
            let (at, align) = if right { (pos2(cell.right() - 8.0, cell.center().y), Align2::RIGHT_CENTER) } else { (pos2(cell.left() + 8.0, cell.center().y), Align2::LEFT_CENTER) };
            p.text(at, align, text, FontId::proportional(FONT), color);
            if resp.clicked() {
                clicked = Some(key);
            }
        }
        // 열 사이를 끌어 너비를 바꾼다(위치 열이 남는 자리를 쓴다)
        for (k, x) in [(0, cols.name.max), (1, cols.size.min), (2, cols.date.min)] {
            painter.vline(x, rect.y_range(), line);
            let grip = Rect::from_x_y_ranges(Rangef::new(x - 3.0, x + 3.0), rect.y_range());
            let resp = ui.interact(grip, ui.scope_id().with(("grip", k)), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            if resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                let dx = resp.drag_delta().x;
                let w = &mut self.settings.widths;
                match k {
                    0 => w[0] = (w[0] + dx).clamp(120.0, 3000.0),
                    1 => w[1] = (w[1] - dx).clamp(50.0, 200.0),
                    _ => {
                        let moved = (w[2] - dx).clamp(70.0, 260.0) - w[2];
                        w[2] += moved;
                        w[1] = (w[1] - moved).clamp(50.0, 200.0);
                    }
                }
            }
        }
        painter.hline(rect.x_range(), rect.bottom() - 0.5, line);
        if let Some(key) = clicked {
            let s = &mut self.settings.sort;
            if s.key == key {
                s.desc = !s.desc;
            } else {
                // 크기와 날짜는 큰 것·새것부터
                *s = search::Sort { key, desc: matches!(key, SortKey::Size | SortKey::Modified | SortKey::Deleted) };
            }
            self.search(Why::Resort);
        }
    }

    fn scrollbar(&mut self, ui: &mut egui::Ui, bar: Rect, view_h: f32, max_scroll: f64) {
        let visuals = ui.visuals().clone();
        let painter = ui.painter_at(bar);
        painter.rect_filled(bar, 0.0, visuals.extreme_bg_color);
        if max_scroll <= 0.0 {
            self.grab = None;
            return;
        }
        let handle_h = ((view_h as f64 / (max_scroll + view_h as f64)) * bar.height() as f64).clamp(28.0_f64.min(bar.height() as f64), bar.height() as f64) as f32;
        let travel = (bar.height() - handle_h).max(1.0);
        let top = bar.top() + (self.scroll / max_scroll) as f32 * travel;
        let mut handle = Rect::from_min_size(pos2(bar.left() + 3.0, top), vec2(bar.width() - 6.0, handle_h));
        let resp = ui.interact(bar, ui.scope_id().with("bar"), Sense::click_and_drag());
        if resp.is_pointer_button_down_on() {
            if let Some(p) = resp.interact_pointer_pos() {
                // 손잡이를 잡았으면 잡은 자리 그대로, 빈 곳을 눌렀으면 손잡이 가운데가 그리로 온다
                let grab = *self.grab.get_or_insert(if handle.contains(p) { p.y - handle.top() } else { handle_h / 2.0 });
                let t = ((p.y - grab - bar.top()) / travel).clamp(0.0, 1.0);
                self.scroll = t as f64 * max_scroll;
                handle = handle.translate(vec2(0.0, bar.top() + t * travel - handle.top()));
            }
        } else {
            self.grab = None;
        }
        let fill = if self.grab.is_some() {
            visuals.widgets.active.bg_fill
        } else if resp.hovered() {
            visuals.widgets.hovered.bg_fill
        } else {
            visuals.widgets.inactive.bg_fill
        };
        painter.rect_filled(handle, 3.0, fill);
    }

    fn list(&mut self, ui: &mut egui::Ui, keys: &Keys) {
        let ctx = ui.ctx().clone();
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let head = Rect::from_min_max(full.min, pos2(full.max.x, full.min.y + HEAD_H));
        let body = Rect::from_min_max(pos2(full.min.x, head.max.y), pos2(full.max.x - BAR_W, full.max.y));
        let bar = Rect::from_min_max(pos2(body.max.x, body.min.y), full.max);
        let cols = self.columns(body.min.x, body.max.x);
        self.header(ui, head, &cols);

        let n = self.view.ids.len();
        let row_h = ROW_H as f64;
        let max_scroll = (n as f64 * row_h - body.height() as f64).max(0.0);
        self.page = ((body.height() / ROW_H).floor() as usize).max(1);
        let resp = ui.interact(body, ui.scope_id().with("rows"), Sense::click());

        // 바퀴
        if ui.rect_contains_pointer(full) {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            if dy != 0.0 {
                self.scroll -= dy as f64;
            }
        }
        self.scrollbar(ui, bar, body.height(), max_scroll);

        // 글쇠
        if n > 0 && (keys.step != 0 || keys.edge != 0) {
            let last = n - 1;
            let to = match (keys.edge, self.sel.cursor) {
                (-1, _) => 0,
                (1, _) => last,
                // 아직 가리키는 줄이 없으면 맨 위 줄부터(위로 가는 글쇠도)
                (_, None) => 0,
                (_, Some(c)) => (c as i64 + keys.step).clamp(0, last as i64) as usize,
            };
            if keys.shift {
                self.sel.extend_to(to);
            } else {
                self.sel.only(to);
            }
            self.sel_changed();
            self.reveal = Some(to);
        }

        // 마우스
        let row_at = |y: f32, scroll: f64| -> Option<usize> {
            let r = ((y - body.min.y) as f64 + scroll) / row_h;
            (r >= 0.0 && (r as usize) < n).then_some(r as usize)
        };
        let hover = resp.hover_pos().and_then(|p| row_at(p.y, self.scroll));
        let pressed = resp.interact_pointer_pos().and_then(|p| row_at(p.y, self.scroll));
        let mut open = keys.open;
        if resp.clicked() || resp.double_clicked() {
            if let Some(row) = pressed {
                let m = ui.input(|i| i.modifiers);
                if m.shift {
                    self.sel.extend_to(row);
                } else if m.command {
                    self.sel.toggle(row);
                } else {
                    self.sel.only(row);
                }
                self.sel_changed();
                open |= resp.double_clicked() && !m.shift && !m.command;
            } else {
                self.sel.clear();
                self.sel_changed();
            }
        }
        if resp.secondary_clicked() {
            if let Some(row) = pressed.filter(|&r| !self.sel.has(r)) {
                self.sel.only(row);
                self.sel_changed();
            }
        }

        // 스크롤 맞추기
        if let Some(row) = self.reveal.take() {
            let top = row as f64 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h > self.scroll + body.height() as f64 {
                self.scroll = top + row_h - body.height() as f64;
            }
        }
        self.scroll = self.scroll.clamp(0.0, max_scroll);

        // 하는 일
        if open {
            if self.sel.count == 0 && n > 0 {
                // 아무것도 안 골랐으면 Enter는 먼저 맨 위 줄을 고른다(바로 열지 않는다)
                self.sel.only(0);
                self.sel_changed();
            } else {
                self.open(&ctx);
            }
        }
        if keys.folder {
            self.open_folder(&ctx);
        }

        self.paint_rows(ui, body, &cols, hover);
        resp.context_menu(|ui| self.menu(ui));
    }

    fn paint_rows(&self, ui: &egui::Ui, body: Rect, cols: &Cols, hover: Option<usize>) {
        let painter = ui.painter_at(body);
        let visuals = ui.visuals();
        let dark = visuals.dark_mode;
        let v = &self.view;
        let n = v.ids.len();
        if n == 0 {
            let text = if let (false, Some(why)) = (self.ready, &self.problem) {
                format!("색인을 만들지 못했습니다\n{why}\n\n[설정]에서 찾을 곳을 확인한 뒤 [새로 고침]을 누르세요")
            } else if !self.ready {
                let seen = self.building.as_ref().map_or(0, |p| p.seen.load(Relaxed));
                format!("이 PC의 파일 이름을 모으고 있습니다 · {}개\n\n한 번 모아 두면 다음부터는 창을 열자마자 찾을 수 있습니다", commas(seen))
            } else if self.waiting {
                String::new()
            } else if self.settings.opts.scope == Scope::Trash && self.query.trim().is_empty() {
                "휴지통에 있는 것이 없습니다".to_string()
            } else {
                "찾은 것이 없습니다".to_string()
            };
            painter.text(body.center(), Align2::CENTER_CENTER, text, FontId::proportional(15.0), visuals.weak_text_color());
            return;
        }
        let font = FontId::proportional(FONT);
        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let trash_color = if dark { Color32::from_rgb(226, 134, 134) } else { Color32::from_rgb(176, 64, 64) };
        let mark_bg = if dark { Color32::from_rgba_unmultiplied(255, 196, 0, 70) } else { Color32::from_rgba_unmultiplied(255, 170, 0, 90) };
        let first = (self.scroll / ROW_H as f64).floor() as usize;
        let offset = (self.scroll - first as f64 * ROW_H as f64) as f32;
        let shown = ((body.height() + offset) / ROW_H).ceil() as usize;
        let mut dir_buf = vec![];
        let line = |text: &str, ranges: &[(usize, usize)], color: Color32, width: f32| {
            let mut job = egui::text::LayoutJob { wrap: egui::text::TextWrapping { max_width: width.max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') }, ..Default::default() };
            let plain = egui::TextFormat { font_id: font.clone(), color, ..Default::default() };
            let mut at = 0;
            if ranges.iter().all(|&(a, b)| a <= b && text.is_char_boundary(a) && text.is_char_boundary(b)) {
                for &(a, b) in ranges {
                    job.append(&text[at..a], 0.0, plain.clone());
                    job.append(&text[a..b], 0.0, egui::TextFormat { background: mark_bg, ..plain.clone() });
                    at = b;
                }
            }
            job.append(&text[at..], 0.0, plain);
            painter.layout_job(job)
        };
        // 이름이 올바른 UTF-8일 때만 칠한다(아니면 보이는 글과 자리가 어긋난다)
        let marked = |bytes: &[u8], in_path: bool| if v.marks.is_empty() || std::str::from_utf8(bytes).is_err() { vec![] } else { search::mark_ranges(&v.marks, bytes, in_path) };
        for row in first..(first + shown).min(n) {
            let y = body.min.y + (row - first) as f32 * ROW_H - offset;
            let rect = Rect::from_min_max(pos2(body.min.x, y), pos2(body.max.x, y + ROW_H));
            let picked = self.sel.has(row);
            if picked {
                painter.rect_filled(rect, 0.0, visuals.selection.bg_fill);
            } else if hover == Some(row) {
                painter.rect_filled(rect, 0.0, visuals.widgets.hovered.weak_bg_fill);
            } else if row % 2 == 1 {
                painter.rect_filled(rect, 0.0, visuals.faint_bg_color);
            }
            if self.sel.cursor == Some(row) {
                painter.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0, visuals.selection.stroke.color.gamma_multiply(0.6)), egui::StrokeKind::Inside);
            }
            let e = v.ids[row];
            let fl = v.ix.flags(e);
            let (is_dir, trash) = (fl & flag::DIR != 0, fl & flag::TRASH != 0);
            let name_bytes = v.ix.name(e);
            let name = String::from_utf8_lossy(name_bytes);
            let kind = if is_dir { Kind::Any } else { name.rsplit_once('.').map_or(Kind::Any, |(_, ext)| Kind::of_ext(&ext.to_lowercase())) };
            let mid = y + ROW_H / 2.0;
            icon(&painter, pos2(cols.name.min + 6.0, mid - 8.0), is_dir, kind, trash, fl & flag::LINK != 0, dark);
            let color = match (picked, trash, fl & flag::HIDDEN != 0) {
                (true, false, _) => visuals.strong_text_color(),
                (_, true, _) => trash_color,
                (_, _, true) => weak,
                _ => text_color,
            };
            let x = cols.name.min + 28.0;
            let g = line(&name, &marked(name_bytes, false), color, cols.name.max - x - 6.0);
            painter.galley(pos2(x, mid - g.size().y / 2.0), g, color);
            if cols.loc.span() > 20.0 {
                v.ix.dir_bytes(e, &mut dir_buf);
                let dir = String::from_utf8_lossy(&dir_buf);
                let g = line(&dir, &marked(&dir_buf, true), if trash { trash_color.gamma_multiply(0.8) } else { weak }, cols.loc.span() - 14.0);
                painter.galley(pos2(cols.loc.min + 8.0, mid - g.size().y / 2.0), g, weak);
            }
            let cell = |x: Rangef| painter.with_clip_rect(Rect::from_x_y_ranges(x, rect.y_range()).intersect(body));
            if cols.size.span() > 20.0 && (!is_dir || v.ix.size(e) > 0) {
                cell(cols.size).text(pos2(cols.size.max - 8.0, mid), Align2::RIGHT_CENTER, human_size(v.ix.size(e)), font.clone(), if is_dir { weak } else { text_color });
            }
            cell(cols.date).text(pos2(cols.date.min + 8.0, mid), Align2::LEFT_CENTER, stamp(v.ix.mtime(e) as i64), font.clone(), weak);
            if let Some(x) = cols.deleted {
                cell(x).text(pos2(x.min + 8.0, mid), Align2::LEFT_CENTER, stamp(v.ix.deleted(e)), font.clone(), weak);
            }
        }
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let picked = self.picked(201);
        if picked.is_empty() {
            ui.weak("고른 것이 없습니다");
            return;
        }
        let ix = self.view.ix.clone();
        let trashed = picked.iter().filter(|&&e| ix.flags(e) & flag::TRASH != 0).count();
        if ui.add(egui::Button::new("열기").shortcut_text("Enter")).clicked() {
            self.open(&ctx);
            ui.close();
        }
        let label = if trashed == picked.len() { "원래 있던 폴더 열기" } else { "들어 있는 폴더 열기" };
        if ui.add(egui::Button::new(label).shortcut_text("Ctrl+Enter")).clicked() {
            self.open_folder(&ctx);
            ui.close();
        }
        ui.separator();
        if ui.add(egui::Button::new("경로 복사").shortcut_text("Ctrl+C")).clicked() {
            self.copy(&ctx, true);
            ui.close();
        }
        if ui.button("이름 복사").clicked() {
            self.copy(&ctx, false);
            ui.close();
        }
        ui.separator();
        if trashed == picked.len() {
            let busy = self.busy.is_some();
            if ui.add_enabled(!busy, egui::Button::new("원래 자리로 되살리기")).on_hover_text("지운 폴더 안의 파일을 골랐으면 그 폴더째 되살린다").clicked() {
                self.restore(&ctx);
                ui.close();
            }
            if ui.add_enabled(!busy, egui::Button::new("다른 폴더에 꺼내기…")).on_hover_text("휴지통은 그대로 두고 복사한다").clicked() {
                ui.close();
                self.copy_out(&ctx);
            }
        } else if trashed == 0 {
            let files: Vec<PathBuf> = picked.iter().filter(|&&e| !ix.is_dir(e)).map(|&e| ix.path(e)).collect();
            ui.menu_button("보내기", |ui| {
                if let Some(msg) = suite_ui::send_to_menu(ui, store::ID, &files, &[]) {
                    self.toast.show(&ctx, msg);
                }
            });
            if ui.add_enabled(self.busy.is_none(), egui::Button::new("휴지통으로 보내기…")).clicked() {
                self.ask_delete(&ctx);
                ui.close();
            }
        } else {
            ui.weak("휴지통에 있는 것과 아닌 것을 함께 골랐습니다");
        }
        ui.separator();
        if ui.button("모두 고르기").clicked() {
            self.sel.all(self.view.ids.len());
            self.sel_changed();
            ui.close();
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        match &self.dialog {
            None => {}
            Some(Dialog::Settings(..)) => self.settings_ui(ctx),
            Some(Dialog::Delete(_)) => self.delete_ui(ctx),
        }
    }

    fn delete_ui(&mut self, ctx: &egui::Context) {
        let Some(Dialog::Delete(items)) = &self.dialog else { return };
        let mut go = false;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("find-delete")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.heading(format!("{}개를 휴지통으로 보낼까요?", items.len()));
            ui.add_space(4.0);
            for (path, _) in items.iter().take(6) {
                ui.add(egui::Label::new(path.display().to_string()).truncate());
            }
            if items.len() > 6 {
                ui.weak(format!("… 외 {}개", items.len() - 6));
            }
            ui.add_space(4.0);
            ui.weak("휴지통에 들어간 것은 여기서 다시 찾아 되살릴 수 있습니다.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                go = ui.button("휴지통으로 보내기").clicked();
                close = ui.button("취소").clicked();
            });
        });
        if go {
            if let Some(Dialog::Delete(items)) = self.dialog.take() {
                self.run(ctx, Op::Delete(items));
            }
        } else if close || modal.should_close() {
            self.dialog = None;
        }
    }

    fn settings_ui(&mut self, ctx: &egui::Context) {
        fn folders(ui: &mut egui::Ui, list: &mut Vec<PathBuf>, add: &str) {
            let mut drop = None;
            for (i, p) in list.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("빼기").clicked() {
                        drop = Some(i);
                    }
                    ui.add(egui::Label::new(p.display().to_string()).truncate());
                });
            }
            if let Some(i) = drop {
                list.remove(i);
            }
            if ui.button(add).clicked() {
                if let Some(dir) = suite_ui::dialog::pick_folder() {
                    if !list.contains(&dir) {
                        list.push(dir);
                    }
                }
            }
        }
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("find-settings")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading("설정");
            ui.add_space(6.0);
            if let Some(dir) = &self.only {
                ui.colored_label(ui.visuals().warn_fg_color, format!("이 창은 폴더를 지정해 열어서 그 안만 찾습니다: {}", dir.display()));
                ui.weak("아래 '찾을 곳'은 폴더를 지정하지 않고 열었을 때 쓰입니다.");
                ui.add_space(6.0);
            }
            ui.strong("찾을 곳");
            if self.settings.roots.is_empty() {
                ui.weak(if cfg!(windows) { "이 PC의 모든 드라이브 (USB·네트워크 드라이브는 빼고)" } else { "전체 (/)" });
            }
            folders(ui, &mut self.settings.roots, "찾을 폴더 추가…");
            ui.add_space(10.0);
            ui.strong("찾지 않을 폴더");
            folders(ui, &mut self.settings.excludes, "뺄 폴더 추가…");
            ui.add_space(10.0);
            ui.checkbox(&mut self.settings.trash, "휴지통에 있는 것도 찾기");
            ui.horizontal(|ui| {
                ui.label("창을 열거나 돌아왔을 때 색인 새로 만들기");
                let now = REFRESH.iter().find(|r| r.0 == self.settings.refresh_minutes).map_or("직접 정함", |r| r.1);
                egui::ComboBox::from_id_salt("refresh").selected_text(now).show_ui(ui, |ui| {
                    for (minutes, label) in REFRESH {
                        ui.selectable_value(&mut self.settings.refresh_minutes, minutes, label);
                    }
                });
            });
            ui.add_space(10.0);
            let m = &self.ix.meta;
            ui.weak(format!("지금 색인: 파일 {} · 폴더 {} · 휴지통 {} · 메모리 {}", commas(m.files), commas(m.dirs), commas(m.trashed), human_size(self.ix.memory())));
            ui.weak("상주 프로그램이 없어서, 색인은 창을 열 때·돌아왔을 때·F5를 눌렀을 때 새로 만듭니다.");
            ui.add_space(10.0);
            close = ui.button("닫기").clicked();
        });
        if close || modal.should_close() {
            if let Some(Dialog::Settings(roots, excludes, trash)) = self.dialog.take() {
                self.settings.save();
                if !self.settings.trash && self.settings.opts.scope == Scope::Trash {
                    self.settings.opts.scope = Scope::All;
                }
                if roots != self.settings.roots || excludes != self.settings.excludes || trash != self.settings.trash {
                    if let Some(p) = &self.building {
                        // 옛 설정으로 만들던 것은 버린다
                        p.cancel.store(true, Relaxed);
                    }
                    self.start_build(ctx, true);
                }
            }
        }
    }
}

/// 종류를 알아볼 수 있는 작은 그림(16×16). 글꼴에 없는 글자를 걱정하지 않게 직접 그린다.
fn icon(p: &egui::Painter, at: egui::Pos2, dir: bool, kind: Kind, trash: bool, link: bool, dark: bool) {
    let fade = |c: Color32| if trash { c.gamma_multiply(0.45) } else { c };
    if dir {
        let c = fade(Color32::from_rgb(232, 178, 62));
        p.rect_filled(Rect::from_min_size(at + vec2(1.0, 2.5), vec2(6.5, 4.0)), 1.5, c);
        p.rect_filled(Rect::from_min_size(at + vec2(1.0, 4.5), vec2(14.0, 9.5)), 1.5, c);
    } else {
        let paper = fade(if dark { Color32::from_gray(205) } else { Color32::from_gray(252) });
        let edge = fade(Color32::from_gray(if dark { 110 } else { 140 }));
        p.rect(Rect::from_min_size(at + vec2(3.0, 1.0), vec2(10.0, 14.0)), 1.0, paper, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        let band = match kind {
            Kind::Any => None,
            Kind::Image => Some(Color32::from_rgb(67, 160, 71)),
            Kind::Doc => Some(Color32::from_rgb(66, 133, 244)),
            Kind::Video => Some(Color32::from_rgb(142, 84, 200)),
            Kind::Audio => Some(Color32::from_rgb(240, 138, 40)),
            Kind::Archive => Some(Color32::from_rgb(141, 110, 78)),
            Kind::App => Some(Color32::from_rgb(214, 76, 76)),
        };
        if let Some(c) = band {
            p.rect_filled(Rect::from_min_size(at + vec2(4.5, 7.5), vec2(7.0, 5.0)), 0.5, fade(c));
        }
    }
    if link {
        // 바로 가기: 왼쪽 아래의 작은 화살표
        let c = if dark { Color32::WHITE } else { Color32::from_gray(40) };
        p.line_segment([at + vec2(1.5, 14.5), at + vec2(6.0, 10.0)], Stroke::new(1.5, c));
        p.line_segment([at + vec2(6.0, 10.0), at + vec2(2.5, 10.0)], Stroke::new(1.5, c));
        p.line_segment([at + vec2(6.0, 10.0), at + vec2(6.0, 13.5)], Stroke::new(1.5, c));
    }
    if trash {
        let c = if dark { Color32::from_rgb(235, 110, 110) } else { Color32::from_rgb(200, 50, 50) };
        p.line_segment([at + vec2(2.0, 14.0), at + vec2(14.0, 2.0)], Stroke::new(1.6, c));
    }
}

impl suite_ui::eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        self.watch_focus(&ctx);
        self.watch_ime(&ctx);
        let modal = self.dialog.is_some();
        let keys = if modal { Keys::default() } else { self.take_keys(&ctx) };
        // 검색 칸에서 고른 글자가 없을 때의 Ctrl+C는 고른 줄의 경로를 복사한다
        let copy = !modal && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        egui::Panel::top("find-top").show(ui, |ui| self.top_bar(ui, modal));
        egui::Panel::bottom("find-status").show(ui, |ui| {
            ui.add_space(2.0);
            self.status_bar(ui);
            ui.add_space(2.0);
        });
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(ctx.global_style().visuals.panel_fill)).show(ui, |ui| self.list(ui, &keys));
        if copy && self.sel.count > 0 {
            let typed = egui::TextEdit::load_state(&ctx, box_id()).and_then(|s| s.cursor.char_range()).is_some_and(|r| !r.is_empty());
            if !typed {
                self.copy(&ctx, true);
            }
        }
        self.dialogs(&ctx);
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        if let Some(p) = &self.building {
            p.cancel.store(true, Relaxed);
        }
        self.settings.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection() {
        let mut s = Sel::default();
        s.only(5);
        assert_eq!((s.count, s.rows().collect::<Vec<_>>()), (1, vec![5]));
        s.extend_to(70);
        assert_eq!(s.count, 66);
        assert!(s.has(5) && s.has(64) && s.has(70) && !s.has(71) && !s.has(4));
        assert_eq!(s.anchor, Some(5));
        s.extend_to(2);
        assert_eq!(s.rows().collect::<Vec<_>>(), vec![2, 3, 4, 5]);
        s.toggle(3);
        s.toggle(200);
        assert_eq!(s.rows().collect::<Vec<_>>(), vec![2, 4, 5, 200]);
        assert_eq!(s.count, 4);
        s.all(130);
        assert_eq!((s.count, s.rows().count(), s.has(129), s.has(130)), (130, 130, true, false));
        s.all(128);
        assert_eq!((s.count, s.rows().count()), (128, 128));
        s.clear();
        assert_eq!((s.count, s.rows().count(), s.cursor), (0, 0, None));
    }

    #[test]
    fn small_texts() {
        assert_eq!(commas(0), "0");
        assert_eq!(commas(999), "999");
        assert_eq!(commas(1000), "1,000");
        assert_eq!(commas(1234567), "1,234,567");
        assert_eq!(ago(5), "방금");
        assert_eq!(ago(125), "2분 전");
        assert_eq!(ago(7300), "2시간 전");
        assert_eq!(ago(200_000), "2일 전");
        assert_eq!(stamp(0), "");
        assert_eq!(stamp(1_700_000_000).len(), 16);
    }
}
