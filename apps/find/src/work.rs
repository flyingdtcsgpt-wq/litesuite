//! 창 뒤에서 도는 일: 검색, 색인 읽기·만들기, 파일 작업.
//! 끝나면 결과를 창에 보내고 다시 그리게 한다(창은 그동안 멈추지 않는다).

use crate::index::{Index, TrashItem, NONE, SEP};
use crate::scan::{self, Progress};
use crate::search::{self, Found, Mark, Opts, Sort};
use crate::store::{self, Settings};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use suite_ui::egui;

pub enum Msg {
    /// 보관해 둔 색인을 읽었다(없거나 못 쓰면 None). 함께: 지금 설정으로 훑을 곳들(색인이 같은 곳을 담았는지 견준다)
    Cache(Option<Index>, Vec<String>),
    /// 지금 휴지통들의 모습([`crate::trash::signature`])
    TrashSig(u64),
    /// 색인을 새로 만들었다
    Built(Result<Index, String>),
    Found(Box<Reply>),
    Done(OpResult),
}

/// 검색 한 번.
pub struct Request {
    /// 몇 번째 검색인지. 더 새 검색이 들어오면 하던 것은 버린다.
    pub gen: u64,
    pub ix: Arc<Index>,
    pub query: String,
    pub opts: Opts,
    pub sort: Sort,
    /// 한글을 조합하는 중(마지막 글자가 아직 바뀔 수 있다)
    pub composing: bool,
    /// 지금은 그 자리에 없는 항목들(방금 되살렸거나 지운 것). 색인을 새로 만들 때까지 결과에서 뺀다.
    pub gone: Arc<HashSet<u32>>,
    /// 새 결과에서 다시 골라 둘 것들(골라 둔 항목의 경로)
    pub keep: Vec<Vec<u8>>,
    pub keep_cursor: Option<Vec<u8>>,
}

pub struct Reply {
    pub gen: u64,
    pub ix: Arc<Index>,
    pub found: Found,
    pub took: Duration,
    pub warnings: Vec<String>,
    pub marks: Vec<Mark>,
    /// `keep`에 있던 것들이 새 결과의 몇 번째 줄인지
    pub kept: Vec<usize>,
    pub cursor: Option<usize>,
}

struct Shared {
    /// (기다리는 검색, 끝내기)
    slot: Mutex<(Option<Request>, bool)>,
    wake: Condvar,
    latest: AtomicU64,
}

/// 검색 스레드. 가장 나중에 부탁한 검색만 한다.
pub struct Searcher(Arc<Shared>);

impl Searcher {
    pub fn start(tx: Sender<Msg>, ctx: egui::Context) -> Searcher {
        let shared = Arc::new(Shared { slot: Mutex::new((None, false)), wake: Condvar::new(), latest: AtomicU64::new(0) });
        let s = shared.clone();
        spawn("find-search", move || loop {
            let req = {
                let mut g = s.slot.lock().unwrap();
                loop {
                    if g.1 {
                        return;
                    }
                    if let Some(r) = g.0.take() {
                        break r;
                    }
                    g = s.wake.wait(g).unwrap();
                }
            };
            if let Some(reply) = answer(req, &s.latest) {
                if tx.send(Msg::Found(Box::new(reply))).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Searcher(shared)
    }

    pub fn ask(&self, req: Request) {
        self.0.latest.store(req.gen, Relaxed);
        self.0.slot.lock().unwrap().0 = Some(req);
        self.0.wake.notify_one();
    }
}

impl Drop for Searcher {
    fn drop(&mut self) {
        self.0.latest.store(u64::MAX, Relaxed);
        self.0.slot.lock().unwrap().1 = true;
        self.0.wake.notify_one();
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    // 스레드를 못 만들면 할 수 있는 일이 없다(메모리가 바닥난 상태)
    std::thread::Builder::new().name(name.into()).spawn(f).expect("스레드를 만들 수 없습니다");
}

/// 검색하고 정렬한다. 도중에 더 새 검색이 들어오면 None.
pub fn answer(req: Request, latest: &AtomicU64) -> Option<Reply> {
    let t = Instant::now();
    let ix = &*req.ix;
    let stale = || latest.load(Relaxed) != req.gen;
    let parsed = crate::query::parse(&req.query, chrono::Local::now());
    let plan = search::compile_typing(ix, &parsed, &req.opts, req.composing);
    let mut found = search::search(ix, &plan, &stale)?;
    if !req.gone.is_empty() {
        let is_gone = |mut e: u32| {
            while e != NONE {
                if req.gone.contains(&e) {
                    return true;
                }
                e = ix.parent(e);
            }
            false
        };
        let mut left = Found::default();
        for &e in found.ids.iter().filter(|&&e| !is_gone(e)) {
            left.push(ix, e);
        }
        found = left;
    }
    if stale() {
        return None;
    }
    search::sort(ix, &mut found.ids, req.sort);
    let took = t.elapsed();
    let (kept, cursor) = find_rows(ix, &found.ids, &req.keep, req.keep_cursor.as_deref());
    if stale() {
        return None;
    }
    Some(Reply { gen: req.gen, ix: req.ix.clone(), found, took, warnings: plan.warnings, marks: search::marks(&parsed, &req.opts, req.composing), kept, cursor })
}

/// 경로로 적어 둔 것들이 `ids`의 몇 번째에 있는지(없으면 빠진다).
fn find_rows(ix: &Index, ids: &[u32], keep: &[Vec<u8>], cursor: Option<&[u8]>) -> (Vec<usize>, Option<usize>) {
    if keep.is_empty() && cursor.is_none() {
        return (vec![], None);
    }
    let paths: HashSet<&[u8]> = keep.iter().map(Vec::as_slice).chain(cursor).collect();
    // 이름이 같은 것만 경로를 만들어 견준다(뿌리 항목은 이름이 경로 전체다)
    let names: HashSet<&[u8]> = paths.iter().flat_map(|p| [*p, p.rsplit(|&b| b == SEP).next().unwrap_or(p)]).collect();
    let mut kept = vec![];
    let mut at = None;
    let mut buf = vec![];
    for (row, &e) in ids.iter().enumerate() {
        if !names.contains(ix.name(e)) {
            continue;
        }
        ix.path_bytes(e, &mut buf);
        if !paths.contains(buf.as_slice()) {
            continue;
        }
        if cursor == Some(buf.as_slice()) && at.is_none() {
            at = Some(row);
        }
        if keep.iter().any(|k| k == &buf) {
            kept.push(row);
        }
    }
    (kept, at)
}

/// 보관해 둔 색인을 읽는다. `roots`: 설정에서 고른 찾을 곳(비어 있으면 기본).
pub fn load_cache(tx: Sender<Msg>, ctx: egui::Context, roots: Vec<PathBuf>) {
    spawn("find-cache", move || {
        let cache = store::load_cache();
        let wanted = scan::wanted_roots(&roots).iter().map(|r| r.display().to_string()).collect();
        let _ = tx.send(Msg::Cache(cache, wanted));
        ctx.request_repaint();
    });
}

/// 휴지통이 색인을 만든 뒤로 바뀌었는지 볼 수 있게, 지금의 모습을 알아 온다(이름만 훑는다).
pub fn check_trash(tx: Sender<Msg>, ctx: egui::Context, roots: Vec<PathBuf>) {
    spawn("find-trash", move || {
        let bins = crate::trash::system_bins(&scan::wanted_roots(&roots));
        if tx.send(Msg::TrashSig(crate::trash::signature(&bins))).is_ok() {
            ctx.request_repaint();
        }
    });
}

/// 색인을 새로 만든다. `only`가 있으면 그 폴더만 훑고 보관하지 않는다.
/// `gentle`: 급하지 않다(지금 색인으로 찾을 수 있다). 다른 일을 밀어내지 않게 낮은 순위로 훑는다.
pub fn rebuild(tx: Sender<Msg>, ctx: egui::Context, settings: &Settings, only: Option<PathBuf>, gentle: bool) -> Arc<Progress> {
    let progress = Arc::new(Progress::default());
    let p = progress.clone();
    let opts = scan::ScanOpts { gentle, ..settings.scan_opts() };
    spawn("find-index", move || {
        let built = match only {
            Some(dir) => scan::build(&scan::ScanOpts { roots: vec![dir], ..opts }, &p),
            None => store::rebuild(&opts, &p),
        };
        let _ = tx.send(Msg::Built(built.map_err(|e| format!("{e:#}"))));
        ctx.request_repaint();
    });
    progress
}

/// 파일을 건드리는 일.
pub enum Op {
    /// 휴지통의 것을 원래 자리로: (휴지통 항목, 원래 경로)
    Restore(Vec<(TrashItem, PathBuf)>),
    /// 휴지통 속의 것을 이 폴더에 복사한다(휴지통은 그대로): (지금 있는 곳, 이름)
    CopyOut(Vec<(PathBuf, OsString)>, PathBuf),
    /// 휴지통으로 보낸다: (경로, 항목 번호)
    Delete(Vec<(PathBuf, u32)>),
}

pub struct OpResult {
    /// 이제 그 자리에 없는 항목들
    pub gone: Vec<u32>,
    pub message: String,
    /// 디스크가 바뀌었다(색인을 새로 만들어야 한다)
    pub changed: bool,
}

fn report(what: &str, ok: usize, errors: &[String]) -> String {
    match (ok, errors.first()) {
        (_, None) => format!("{ok}개를 {what}"),
        (0, Some(e)) => format!("실패: {e}"),
        (_, Some(e)) => format!("{ok}개를 {what} · {}개 실패: {e}", errors.len()),
    }
}

pub fn run_op(op: Op) -> OpResult {
    let mut gone = vec![];
    let mut errors: Vec<String> = vec![];
    match op {
        Op::Restore(items) => {
            let mut last = None;
            for (item, original) in &items {
                match crate::trash::restore(item, original) {
                    Ok(to) => {
                        gone.push(item.entry);
                        last = Some(to);
                    }
                    Err(e) => errors.push(format!("{e:#}")),
                }
            }
            if !gone.is_empty() {
                crate::trash::refresh_icon();
            }
            let message = match (gone.len(), &last, errors.is_empty()) {
                (1, Some(to), true) => format!("되살렸습니다: {}", to.display()),
                _ => report("되살렸습니다", gone.len(), &errors),
            };
            OpResult { changed: !gone.is_empty(), gone, message }
        }
        Op::CopyOut(items, dir) => {
            let mut ok = 0;
            for (real, name) in &items {
                match crate::trash::copy_out(real, &dir, name) {
                    Ok(_) => ok += 1,
                    Err(e) => errors.push(format!("{e:#}")),
                }
            }
            let mut message = report("꺼냈습니다", ok, &errors);
            if ok > 0 {
                message.push_str(&format!(" → {}", dir.display()));
            }
            OpResult { gone, message, changed: ok > 0 }
        }
        Op::Delete(items) => {
            for (path, entry) in &items {
                // 이미 없는 것(같이 고른 폴더가 먼저 갔거나, 색인이 오래된 경우)은 된 것으로 친다
                if std::fs::symlink_metadata(path).is_err() {
                    gone.push(*entry);
                    continue;
                }
                match trash::delete(path) {
                    Ok(()) => gone.push(*entry),
                    Err(e) => errors.push(format!("{}: {e}", path.display())),
                }
            }
            let message = report("휴지통으로 보냈습니다", gone.len(), &errors);
            OpResult { changed: !gone.is_empty(), gone, message }
        }
    }
}

/// 파일 작업을 뒤에서 한다.
pub fn start_op(tx: Sender<Msg>, ctx: egui::Context, op: Op) {
    spawn("find-op", move || {
        let _ = tx.send(Msg::Done(run_op(op)));
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::flag::*;
    use crate::index::testutil::tiny;
    use crate::search::SortKey;

    fn ask(ix: &Arc<Index>, query: &str, gone: &[u32], keep: &[&[u8]], cursor: Option<&[u8]>, sort: Sort) -> Reply {
        let req = Request {
            gen: 7,
            ix: ix.clone(),
            query: query.into(),
            opts: Opts::default(),
            sort,
            composing: false,
            gone: Arc::new(gone.iter().copied().collect()),
            keep: keep.iter().map(|k| k.to_vec()).collect(),
            keep_cursor: cursor.map(|c| c.to_vec()),
        };
        answer(req, &AtomicU64::new(7)).unwrap()
    }

    #[test]
    fn answers_hide_what_is_gone_and_find_the_picked_rows_again() {
        let s = std::path::MAIN_SEPARATOR;
        let root = format!("{s}data");
        let ix = Arc::new(tiny(&[(&root, NONE, 0, DIR | ROOT), ("a.txt", 0, 5, 0), ("폴더", 0, 0, DIR), ("b.txt", 2, 7, 0), ("속", 2, 0, DIR), ("c.txt", 4, 9, 0), ("a.txt", 4, 1, 0)]));
        let all = ask(&ix, "", &[], &[], None, Sort::default());
        assert_eq!((all.found.ids.as_slice(), all.found.files, all.found.dirs, all.found.bytes), (&[0, 1, 2, 3, 4, 5, 6][..], 4, 3, 22));
        // 폴더(2)가 없어졌으면 그 아래도 전부 빠지고, 개수와 크기도 맞게 줄어든다
        let left = ask(&ix, "", &[2], &[], None, Sort::default());
        assert_eq!((left.found.ids.as_slice(), left.found.files, left.found.dirs, left.found.bytes), (&[0, 1][..], 1, 1, 5));
        // 골라 둔 것은 경로로 다시 찾는다: 이름이 같은 다른 파일(1번 a.txt)과 헷갈리지 않는다
        let deep = format!("{root}{s}폴더{s}속{s}a.txt").into_bytes();
        let top = format!("{root}{s}a.txt").into_bytes();
        let by_size = Sort { key: SortKey::Size, desc: true };
        let r = ask(&ix, "txt", &[], &[&deep, b"/nowhere/x.txt"], Some(&top), by_size);
        assert_eq!(r.found.ids, [5, 3, 1, 6], "큰 것부터");
        assert_eq!((r.kept, r.cursor), (vec![3], Some(2)));
        // 뿌리 항목(이름이 경로 전체)도 찾는다
        let r = ask(&ix, "", &[], &[root.as_bytes()], Some(root.as_bytes()), Sort::default());
        assert_eq!((r.kept, r.cursor), (vec![0], Some(0)));
        // 더 새 검색이 들어와 있으면 답하지 않는다
        let req = Request { gen: 7, ix: ix.clone(), query: String::new(), opts: Opts::default(), sort: Sort::default(), composing: false, gone: Arc::default(), keep: vec![], keep_cursor: None };
        assert!(answer(req, &AtomicU64::new(8)).is_none());
    }

    #[test]
    fn file_jobs_report_what_happened() {
        let t = crate::scan::tests::Tmp::new("ops");
        let gone_already = t.0.join("없는 파일.txt");
        // 이미 없는 것을 휴지통으로 보내라고 하면 된 것으로 친다(결과에서 빠진다)
        let r = run_op(Op::Delete(vec![(gone_already.clone(), 3)]));
        assert_eq!((r.gone, r.changed), (vec![3], true));
        // 휴지통에 이미 없는 것을 되살리라고 하면 실패를 알린다
        let item = TrashItem { entry: 5, real: t.0.join("$R없음.txt"), info: t.0.join("$I없음.txt"), deleted: 0 };
        let r = run_op(Op::Restore(vec![(item, gone_already)]));
        assert!(r.gone.is_empty() && !r.changed && r.message.starts_with("실패"), "{}", r.message);
        // 꺼내기: 휴지통 속의 것을 다른 폴더에 복사
        let real = t.file("bin/$RABC.txt", 10);
        let out = t.0.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let r = run_op(Op::CopyOut(vec![(real.clone(), "원래 이름.txt".into()), (real.clone(), "원래 이름.txt".into())], out.clone()));
        assert!(r.gone.is_empty() && r.changed, "{}", r.message);
        assert!(real.exists() && out.join("원래 이름.txt").exists() && out.join("원래 이름 (2).txt").exists(), "{}", r.message);
        assert_eq!(report("되살렸습니다", 2, &["오류 하나".into()]), "2개를 되살렸습니다 · 1개 실패: 오류 하나");
    }
}
