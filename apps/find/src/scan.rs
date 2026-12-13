//! 색인 만들기: 드라이브(폴더)를 여러 스레드로 훑어 [`Index`]로 정리한다.
//!
//! 폴더 하나를 읽는 일이 작업 하나다. 하위 폴더는 새 작업으로 던져 쉬는 스레드가 가져간다.
//! 읽은 것은 스레드마다 가진 바구니에 쌓고(잠금 경합 없음), 다 끝나면 한 번에 이름순으로 정리한다.
//! 링크·정션은 항목으로만 적고 따라 들어가지 않는다(돌고 도는 길 방지).

use crate::fold::{fold_vec, natural_cmp, Fold};
use crate::index::{flag, os_to_bytes, path_to_bytes, Index, Meta, Parts, TrashItem, NONE, SEP};
use anyhow::{bail, ensure, Result};
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 이름 덩어리의 한도(위치를 32비트로 적는다). 넘으면 그만 담는다.
const NAMES_LIMIT: u64 = 3 << 30;

#[derive(Default)]
pub struct Progress {
    /// 지금까지 본 항목 수
    pub seen: AtomicU64,
    /// 읽지 못한 폴더 수
    pub denied: AtomicU64,
    /// true로 바꾸면 멈춘다
    pub cancel: AtomicBool,
    /// 훑기가 끝나고 정리(정렬) 중
    pub sorting: AtomicBool,
}

#[derive(Debug, Clone, Default)]
pub struct ScanOpts {
    /// 찾을 곳. 비어 있으면 [`default_roots`].
    pub roots: Vec<PathBuf>,
    /// 들어가지 않을 폴더
    pub excludes: Vec<PathBuf>,
    /// 휴지통도 담는다
    pub trash: bool,
    /// 읽을 휴지통들. None이면 이 PC의 것([`crate::trash::system_bins`]).
    pub bins: Option<Vec<crate::trash::Bin>>,
    /// 스레드 수(0이면 알아서)
    pub threads: usize,
    /// 급하지 않다(이미 쓸 색인이 있다): 다른 일을 밀어내지 않게 낮은 순위로 훑는다
    pub gentle: bool,
}

struct Rec {
    id: u32,
    parent: u32,
    off: u32,
    len: u32,
    size: u64,
    mtime: u32,
    flags: u8,
}

#[derive(Default)]
struct Arena {
    names: Vec<u8>,
    recs: Vec<Rec>,
}

/// 폴더 하나에서 읽은 항목(이름은 따로 모아 둔 버퍼의 구간).
pub(crate) struct Item {
    pub off: u32,
    pub len: u32,
    pub size: u64,
    pub mtime: u32,
    pub flags: u8,
}

/// 훑는 스레드들이 항목을 쌓는 곳.
pub(crate) struct Sink<'a> {
    arenas: Vec<Mutex<Arena>>,
    next: AtomicU32,
    bytes: AtomicU64,
    full: AtomicBool,
    trash: Mutex<Vec<TrashItem>>,
    pub progress: &'a Progress,
}

impl<'a> Sink<'a> {
    fn new(slots: usize, progress: &'a Progress) -> Sink<'a> {
        Sink { arenas: (0..slots.max(1)).map(|_| Mutex::default()).collect(), next: AtomicU32::new(0), bytes: AtomicU64::new(0), full: AtomicBool::new(false), trash: Mutex::default(), progress }
    }

    pub fn stopped(&self) -> bool {
        self.progress.cancel.load(Relaxed) || self.full.load(Relaxed)
    }

    /// 한 폴더의 항목들을 넣고 첫 항목의 번호를 돌려준다(나머지는 차례로 +1). 한도를 넘었으면 None.
    pub fn add_many(&self, parent: u32, names: &[u8], items: &[Item]) -> Option<u32> {
        if items.is_empty() {
            return Some(0);
        }
        let count = items.len() as u32;
        let bytes = names.len() as u64 + count as u64;
        if self.bytes.fetch_add(bytes, Relaxed) + bytes > NAMES_LIMIT {
            self.full.store(true, Relaxed);
            return None;
        }
        // 번호 한도(부모 없음 표시와 겹치지 않게)
        let base = self.next.fetch_update(Relaxed, Relaxed, |n| n.checked_add(count).filter(|&e| e < NONE - 1));
        let Ok(base) = base else {
            self.full.store(true, Relaxed);
            return None;
        };
        let slot = rayon::current_thread_index().map_or(0, |i| i + 1) % self.arenas.len();
        let mut a = self.arenas[slot].lock().unwrap();
        a.recs.reserve(items.len());
        for (k, it) in items.iter().enumerate() {
            let off = a.names.len() as u32;
            a.names.extend_from_slice(&names[it.off as usize..(it.off + it.len) as usize]);
            a.names.push(0);
            a.recs.push(Rec { id: base + k as u32, parent, off, len: it.len, size: it.size, mtime: it.mtime, flags: it.flags });
        }
        drop(a);
        self.progress.seen.fetch_add(count as u64, Relaxed);
        Some(base)
    }

    pub fn add(&self, parent: u32, name: &[u8], size: u64, mtime: u32, flags: u8) -> Option<u32> {
        // 이름 안의 \0은 덩어리의 구분자와 겹친다(정상 파일 이름에는 없다)
        let clean: Vec<u8>;
        let name = if name.contains(&0) {
            clean = name.iter().map(|&b| if b == 0 { b'?' } else { b }).collect();
            &clean
        } else {
            name
        };
        self.add_many(parent, name, &[Item { off: 0, len: name.len() as u32, size, mtime, flags }])
    }

    /// 휴지통 항목 하나를 적는다(`entry`는 [`Sink::add`]가 준 번호).
    pub fn add_trash(&self, item: TrashItem) {
        self.trash.lock().unwrap().push(item);
    }
}

/// 훑는 동안 바뀌지 않는 것들.
pub(crate) struct Cx<'a> {
    pub sink: &'a Sink<'a>,
    skip_names: HashSet<Vec<u8>>,
    skip_paths: HashSet<Vec<u8>>,
}

impl Cx<'_> {
    fn skipped(&self, dir: &Path, name: &std::ffi::OsStr) -> bool {
        if self.skip_names.is_empty() || !self.skip_names.contains(&key_bytes(os_to_bytes(name))) {
            return false;
        }
        self.skip_paths.contains(&path_key(&dir.join(name)))
    }
}

/// 견주기용 경로: 끝의 구분자를 떼고, Windows에서는 소문자로.
fn path_key(p: &Path) -> Vec<u8> {
    let mut b = path_to_bytes(p);
    while b.len() > 1 && b.last() == Some(&SEP) {
        b.pop();
    }
    key_bytes(b)
}

fn key_bytes(b: Vec<u8>) -> Vec<u8> {
    if cfg!(windows) {
        fold_vec(&b, Fold::Lower)
    } else {
        b
    }
}

pub(crate) fn unix_secs(t: std::io::Result<SystemTime>) -> u32 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs().clamp(1, u32::MAX as u64) as u32)
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn attr_flags(meta: &std::fs::Metadata, name: &[u8]) -> u8 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let _ = name;
        let a = meta.file_attributes();
        (if a & 0x2 != 0 { flag::HIDDEN } else { 0 }) | (if a & 0x4 != 0 { flag::SYSTEM } else { 0 })
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        if name.first() == Some(&b'.') {
            flag::HIDDEN
        } else {
            0
        }
    }
}

/// 폴더 하나를 읽어 넣고, 하위 폴더마다 새 작업을 던진다.
pub(crate) fn walk<'s>(scope: &rayon::Scope<'s>, cx: &'s Cx<'s>, dir: PathBuf, id: u32, inherit: u8) {
    if cx.sink.stopped() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(&dir) else {
        cx.sink.progress.denied.fetch_add(1, Relaxed);
        return;
    };
    // 드라이브 맨 위의 시스템 폴더는 건너뛴다(휴지통은 따로 읽는다)
    let at_volume_root = cfg!(windows) && dir.parent().is_none();
    let mut names: Vec<u8> = Vec::with_capacity(1024);
    let mut items: Vec<Item> = Vec::with_capacity(32);
    let mut subdirs: Vec<(u32, std::ffi::OsString)> = vec![];
    for e in rd {
        let Ok(e) = e else { continue };
        let Ok(ft) = e.file_type() else { continue };
        let os_name = e.file_name();
        let name = os_to_bytes(&os_name);
        if name.is_empty() || name.contains(&0) {
            continue;
        }
        let is_dir = ft.is_dir();
        if is_dir {
            if at_volume_root && (name.eq_ignore_ascii_case(b"$Recycle.Bin") || name.eq_ignore_ascii_case(b"System Volume Information")) {
                continue;
            }
            if cx.skipped(&dir, &os_name) {
                continue;
            }
        }
        // Windows에서는 폴더를 읽을 때 같이 온 정보라 따로 디스크를 읽지 않는다
        let meta = e.metadata().ok();
        let mut flags = inherit | meta.as_ref().map_or(0, |m| attr_flags(m, &name));
        let mut size = 0;
        if is_dir {
            flags |= flag::DIR;
            subdirs.push((items.len() as u32, os_name));
        } else if ft.is_symlink() {
            flags |= flag::LINK;
        } else {
            size = meta.as_ref().map_or(0, |m| m.len());
        }
        let mtime = meta.as_ref().map_or(0, |m| unix_secs(m.modified()));
        items.push(Item { off: names.len() as u32, len: name.len() as u32, size, mtime, flags });
        names.extend_from_slice(&name);
    }
    let Some(base) = cx.sink.add_many(id, &names, &items) else { return };
    for (k, name) in subdirs {
        let path = dir.join(name);
        scope.spawn(move |s| walk(s, cx, path, base + k, inherit));
    }
}

/// 기본으로 찾을 곳: Windows는 고정 드라이브 전부, 그 외는 `/`.
pub fn default_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
        const DRIVE_FIXED: u32 = 3;
        let mask = unsafe { GetLogicalDrives() };
        let mut v = vec![];
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let root = format!("{}:\\", (b'A' + i as u8) as char);
            let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
            if unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED {
                v.push(PathBuf::from(root));
            }
        }
        v
    }
    #[cfg(not(windows))]
    {
        vec![PathBuf::from("/")]
    }
}

/// 언제나 들어가지 않는 곳: 파일이 아닌 것들이 들어 있는 가상 파일 시스템.
fn builtin_excludes() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        vec![]
    }
    #[cfg(not(windows))]
    {
        const VIRTUAL: &[&str] = &[
            "proc", "sysfs", "devtmpfs", "devpts", "cgroup", "cgroup2", "securityfs", "debugfs", "tracefs", "pstore", "bpf", "configfs", "fusectl", "mqueue", "hugetlbfs", "autofs", "binfmt_misc",
            "efivarfs", "nsfs", "rpc_pipefs", "selinuxfs",
        ];
        let mut v: Vec<PathBuf> = ["/proc", "/sys", "/dev", "/run"].iter().map(PathBuf::from).collect();
        if let Ok(text) = std::fs::read_to_string("/proc/mounts") {
            for line in text.lines() {
                let mut it = line.split(' ');
                if let (Some(_), Some(at), Some(kind)) = (it.next(), it.next(), it.next()) {
                    if VIRTUAL.contains(&kind) {
                        // 빈칸 등은 \040처럼 적혀 있다
                        v.push(PathBuf::from(at.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\")));
                    }
                }
            }
        }
        v
    }
}

/// 찾을 곳을 다듬는다: 절대 경로로, 없는 곳과 다른 곳 안에 든 곳은 뺀다.
pub fn normalize_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()).map(suite_core::basket::strip_verbatim).filter(|r| r.is_dir()).collect();
    v.sort();
    v.dedup();
    let keys: Vec<Vec<u8>> = v.iter().map(|r| path_key(r)).collect();
    let inside = |a: &[u8], b: &[u8]| a.len() > b.len() && a.starts_with(b) && (b.last() == Some(&SEP) || a[b.len()] == SEP);
    (0..v.len()).filter(|&i| !(0..v.len()).any(|j| j != i && inside(&keys[i], &keys[j]))).map(|i| v[i].clone()).collect()
}

/// 실제로 훑을 곳들: 고른 곳(비어 있으면 [`default_roots`])을 다듬은 것.
/// 경로를 디스크에 물어보므로(끊긴 네트워크 드라이브에서는 오래 걸릴 수 있다) 화면 스레드에서는 부르지 않는다.
pub fn wanted_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    normalize_roots(&if roots.is_empty() { default_roots() } else { roots.to_vec() })
}

/// 뿌리 항목의 이름(= 화면에 보일 경로).
fn root_name(root: &Path) -> Vec<u8> {
    let mut b = path_to_bytes(root);
    // 드라이브 맨 위(C:\)와 /만 구분자로 끝난다
    while b.len() > 1 && b.last() == Some(&SEP) && root.parent().is_some() {
        b.pop();
    }
    b
}

/// 지금 스레드의 순위를 한 단계 낮춘다(Windows). 다른 프로그램이 CPU를 쓰려 하면 양보한다.
fn step_aside() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// 색인을 만든다. 취소되면 오류.
pub fn build(opts: &ScanOpts, progress: &Progress) -> Result<Index> {
    let t0 = Instant::now();
    let roots = wanted_roots(&opts.roots);
    if roots.is_empty() {
        // 고른 곳이 지금 없다(뽑아 둔 외장 디스크, 지운 폴더)
        let wanted: Vec<String> = opts.roots.iter().map(|r| r.display().to_string()).collect();
        bail!("찾을 곳이 지금 없습니다{}", if wanted.is_empty() { String::new() } else { format!(": {}", wanted.join(", ")) });
    }
    let threads = if opts.threads > 0 { opts.threads } else { (suite_core::sys::cpu_count() * 2).clamp(4, 16) };
    let gentle = opts.gentle;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("find-walk-{i}"))
        .start_handler(move |_| {
            if gentle {
                step_aside();
            }
        })
        .build()?;
    let sink = Sink::new(threads + 1, progress);
    let mut skip: Vec<PathBuf> = opts.excludes.clone();
    skip.extend(builtin_excludes());
    let bins = match (opts.trash, &opts.bins) {
        (false, _) => vec![],
        (true, Some(b)) => b.clone(),
        (true, None) => crate::trash::system_bins(&roots),
    };
    // 휴지통 폴더는 보통 항목으로 훑지 않는다(휴지통 항목으로 따로 넣는다)
    skip.extend(bins.iter().map(|b| b.dir().to_path_buf()));
    let trash_sig = crate::trash::signature(&bins);
    let skip_paths: HashSet<Vec<u8>> = skip.iter().map(|p| path_key(p)).collect();
    let skip_names: HashSet<Vec<u8>> = skip.iter().filter_map(|p| p.file_name()).map(|n| key_bytes(os_to_bytes(n))).collect();
    let cx = Cx { sink: &sink, skip_names, skip_paths };
    pool.scope(|s| {
        for root in &roots {
            let mtime = unix_secs(std::fs::metadata(root).and_then(|m| m.modified()));
            if let Some(id) = sink.add(NONE, &root_name(root), 0, mtime, flag::DIR | flag::ROOT) {
                let (cx, root) = (&cx, root.clone());
                s.spawn(move |s| walk(s, cx, root, id, 0));
            }
        }
        crate::trash::scan(s, &cx, &roots, &bins);
    });
    drop(pool);
    if progress.cancel.load(Relaxed) {
        bail!("취소했습니다");
    }
    progress.sorting.store(true, Relaxed);
    let meta = Meta {
        built: now_secs(),
        roots: roots.iter().map(|r| r.display().to_string()).collect(),
        device: suite_core::paths::device_name(),
        denied: progress.denied.load(Relaxed),
        truncated: sink.full.load(Relaxed),
        source: "walk".into(),
        trash_sig,
        ..Meta::default()
    };
    let mut ix = finish(sink, meta)?;
    ix.meta.took_ms = t0.elapsed().as_millis() as u64;
    Ok(ix)
}

/// 쌓인 항목들을 이름순 색인으로 정리한다.
fn finish(sink: Sink, mut meta: Meta) -> Result<Index> {
    let n = sink.next.load(Relaxed) as usize;
    let arenas: Vec<Arena> = sink.arenas.into_iter().map(|m| m.into_inner().unwrap()).collect();
    let mut trash = sink.trash.into_inner().unwrap();

    // 1) 임시 번호 순으로 펼친다
    let mut raw: Vec<u8> = Vec::with_capacity(arenas.iter().map(|a| a.names.len()).sum());
    let mut off = vec![0u32; n];
    let mut len = vec![u32::MAX; n];
    let mut parent = vec![NONE; n];
    let mut size = vec![0u64; n];
    let mut mtime = vec![0u32; n];
    let mut flags = vec![0u8; n];
    for a in arenas {
        let base = raw.len() as u32;
        raw.extend_from_slice(&a.names);
        for r in a.recs {
            let i = r.id as usize;
            off[i] = base + r.off;
            len[i] = r.len;
            parent[i] = r.parent;
            size[i] = r.size;
            mtime[i] = r.mtime;
            flags[i] = r.flags;
        }
    }
    ensure!(len.iter().all(|&l| l != u32::MAX), "색인을 만드는 중 빠진 항목이 있습니다");
    let name = |i: u32| &raw[off[i as usize] as usize..(off[i as usize] + len[i as usize]) as usize];

    // 2) 견줄 때 쓸 접은 이름(정렬이 끝나면 버린다)
    let folded = fold_vec(&raw, Fold::Lower);
    let key = |i: u32| &folded[off[i as usize] as usize..(off[i as usize] + len[i as usize]) as usize];
    let by_name = |a: &u32, b: &u32| natural_cmp(key(*a), key(*b)).then_with(|| name(*a).cmp(name(*b)));

    // 3) 부모별로 자식을 모은다(세기 정렬). n번 칸은 뿌리들.
    let slot = |p: u32| if p == NONE { n } else { p as usize };
    let mut head = vec![0u32; n + 2];
    for &p in &parent {
        ensure!(p == NONE || (p as usize) < n, "부모 번호가 올바르지 않습니다");
        head[slot(p) + 1] += 1;
    }
    for k in 0..=n {
        head[k + 1] += head[k];
    }
    let mut fill = head[..=n].to_vec();
    let mut kids = vec![0u32; n];
    for (i, &p) in parent.iter().enumerate() {
        let k = slot(p);
        kids[fill[k] as usize] = i as u32;
        fill[k] += 1;
    }
    drop(fill);

    // 4) 폴더마다 이름순으로
    {
        let mut rest = &mut kids[..];
        let mut groups: Vec<&mut [u32]> = vec![];
        for k in 0..=n {
            let c = (head[k + 1] - head[k]) as usize;
            if c > 0 {
                let (a, b) = std::mem::take(&mut rest).split_at_mut(c);
                rest = b;
                if c > 1 {
                    groups.push(a);
                }
            }
        }
        groups.par_iter_mut().for_each(|g| g.sort_unstable_by(by_name));
    }

    // 5) 경로 순서(뿌리부터, 폴더 안은 이름순)
    let mut order: Vec<u32> = Vec::with_capacity(n);
    let mut stack = vec![(head[n], head[n + 1])];
    while let Some((cur, end)) = stack.last_mut() {
        if cur == end {
            stack.pop();
            continue;
        }
        let e = kids[*cur as usize];
        *cur += 1;
        order.push(e);
        let (a, b) = (head[e as usize], head[e as usize + 1]);
        if a != b {
            stack.push((a, b));
        }
    }
    ensure!(order.len() == n, "뿌리에 닿지 않는 항목이 있습니다");
    drop(kids);
    drop(head);

    // 6) 폴더 크기 = 안에 든 것의 합(경로 순서를 거꾸로 가면 자식이 먼저 나온다)
    for &e in order.iter().rev() {
        let p = parent[e as usize];
        if p != NONE {
            size[p as usize] = size[p as usize].saturating_add(size[e as usize]);
        }
    }

    // 7) 전체를 이름순으로. 같은 이름끼리는 경로 순서가 남는다(안정 정렬).
    order.par_sort_by(by_name);
    drop(folded);

    // 8) 새 번호로 옮겨 적는다
    let mut new_id = vec![0u32; n];
    for (new, &old) in order.iter().enumerate() {
        new_id[old as usize] = new as u32;
    }
    let mut names: Vec<u8> = Vec::with_capacity(raw.len() + 1);
    names.push(0);
    let mut start: Vec<u32> = Vec::with_capacity(n + 1);
    start.push(1);
    for &old in &order {
        names.extend_from_slice(name(old));
        names.push(0);
        start.push(names.len() as u32);
    }
    let pick32 = |v: &[u32]| -> Vec<u32> { order.iter().map(|&o| v[o as usize]).collect() };
    let parent: Vec<u32> = order.iter().map(|&o| parent[o as usize]).map(|p| if p == NONE { NONE } else { new_id[p as usize] }).collect();
    let mtime = pick32(&mtime);
    let size: Vec<u64> = order.iter().map(|&o| size[o as usize]).collect();
    let flags: Vec<u8> = order.iter().map(|&o| flags[o as usize]).collect();
    for t in &mut trash {
        t.entry = new_id[t.entry as usize];
    }
    trash.sort_by_key(|t| t.entry);

    for &f in &flags {
        if f & flag::HOLDER != 0 {
        } else if f & flag::TRASH != 0 {
            meta.trashed += 1;
        } else if f & flag::DIR != 0 {
            meta.dirs += 1;
        } else {
            meta.files += 1;
        }
    }
    Index::from_parts(Parts { names, start, parent, size, mtime, flags, trash, meta })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 테스트용 임시 폴더(끝나면 지운다).
    pub struct Tmp(pub PathBuf);

    impl Tmp {
        pub fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("lite-find-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(std::fs::canonicalize(&p).unwrap())
        }

        pub fn file(&self, rel: &str, bytes: usize) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, vec![b'x'; bytes]).unwrap();
            p
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn scan(roots: &[&Path], excludes: &[&Path]) -> Index {
        let opts = ScanOpts { roots: roots.iter().map(|p| p.to_path_buf()).collect(), excludes: excludes.iter().map(|p| p.to_path_buf()).collect(), trash: false, bins: None, threads: 3, gentle: true };
        build(&opts, &Progress::default()).unwrap()
    }

    fn find(ix: &Index, path: &Path) -> u32 {
        (0..ix.len() as u32).find(|&i| ix.path(i) == path).unwrap_or_else(|| panic!("{} 없음", path.display()))
    }

    #[test]
    fn walking_a_tree_gives_a_sorted_index_with_folder_sizes() {
        let t = Tmp::new("walk");
        t.file("문서/보고서 10.hwp", 100);
        t.file("문서/보고서 2.hwp", 20);
        t.file("문서/옛것/메모.txt", 3);
        t.file("사진/IMG_0001.JPG", 4000);
        t.file("사진/img_0002.jpg", 5000);
        t.file("readme.md", 7);
        t.file(".숨김/설정", 1);
        std::fs::create_dir_all(t.0.join("빈 폴더")).unwrap();
        let ix = scan(&[&t.0], &[]);
        assert_eq!((ix.meta.files, ix.meta.dirs, ix.meta.trashed), (7, 6, 0));
        assert_eq!(ix.len(), 13);
        // 이름순(숫자는 수로, 대소문자 무시)
        let names: Vec<String> = (0..ix.len() as u32).filter(|&i| ix.flags(i) & flag::ROOT == 0).map(|i| ix.name_str(i).into_owned()).collect();
        assert_eq!(names, [".숨김", "IMG_0001.JPG", "img_0002.jpg", "readme.md", "메모.txt", "문서", "보고서 2.hwp", "보고서 10.hwp", "빈 폴더", "사진", "설정", "옛것"]);
        let at = |rel: &str| find(&ix, &t.0.join(rel));
        assert_eq!(ix.size(at("문서/보고서 10.hwp")), 100);
        assert_eq!(ix.size(at("문서/옛것")), 3);
        assert_eq!(ix.size(at("문서")), 123);
        assert_eq!(ix.size(at("사진")), 9000);
        assert_eq!(ix.size(at("빈 폴더")), 0);
        let root = find(&ix, &t.0);
        assert_eq!(ix.size(root), 9131);
        assert_eq!(ix.flags(root), flag::DIR | flag::ROOT);
        assert_eq!(ix.parent(root), NONE);
        assert!(ix.is_dir(at("문서")) && !ix.is_dir(at("readme.md")));
        assert_eq!(ix.parent(at("문서/옛것/메모.txt")), at("문서/옛것"));
        assert!(ix.mtime(at("readme.md")) > 1_600_000_000);
        if cfg!(unix) {
            assert_ne!(ix.flags(at(".숨김")) & flag::HIDDEN, 0);
            assert_eq!(ix.flags(at("문서")) & flag::HIDDEN, 0);
        }
        // 경로 순서: 폴더 다음에 그 안의 것들
        let r = ix.ranks();
        assert!(r[at("문서") as usize] < r[at("문서/보고서 2.hwp") as usize]);
        assert!(r[at("문서/보고서 2.hwp") as usize] < r[at("문서/보고서 10.hwp") as usize]);
        assert!(r[at("문서/옛것/메모.txt") as usize] < r[at("사진") as usize]);
    }

    #[test]
    fn excluded_folders_and_links_are_not_entered() {
        let t = Tmp::new("skip");
        t.file("keep/a.txt", 1);
        t.file("skip/b.txt", 1);
        t.file("keep/skip/c.txt", 1);
        #[cfg(unix)]
        std::os::unix::fs::symlink(t.0.join("keep"), t.0.join("link")).unwrap();
        let ix = scan(&[&t.0], &[&t.0.join("skip")]);
        let names: Vec<String> = (0..ix.len() as u32).filter(|&i| ix.flags(i) & flag::ROOT == 0).map(|i| ix.name_str(i).into_owned()).collect();
        if cfg!(unix) {
            // skip 폴더는 통째로 빠지고(같은 이름의 다른 폴더는 남는다), 링크는 항목으로만 남는다
            assert_eq!(names, ["a.txt", "c.txt", "keep", "link", "skip"]);
            let link = find(&ix, &t.0.join("link"));
            assert_eq!(ix.flags(link) & (flag::LINK | flag::DIR), flag::LINK);
        } else {
            assert_eq!(names, ["a.txt", "c.txt", "keep", "skip"]);
        }
    }

    #[test]
    fn roots_inside_other_roots_are_dropped() {
        let t = Tmp::new("roots");
        t.file("a/b/c.txt", 1);
        t.file("ab/d.txt", 1);
        let got = normalize_roots(&[t.0.join("a").join("b"), t.0.join("a"), t.0.join("ab"), t.0.join("a"), t.0.join("없는 곳"), t.0.join("a/b/c.txt")]);
        assert_eq!(got, [t.0.join("a"), t.0.join("ab")]);
        // 두 뿌리를 함께 색인
        let ix = scan(&[&t.0.join("a"), &t.0.join("ab")], &[]);
        assert_eq!((ix.meta.files, ix.meta.dirs), (2, 3));
        assert_eq!(ix.meta.roots.len(), 2);
    }

    #[test]
    fn cancelling_stops_the_scan() {
        let t = Tmp::new("cancel");
        t.file("a/b.txt", 1);
        let p = Progress::default();
        p.cancel.store(true, Relaxed);
        let opts = ScanOpts { roots: vec![t.0.clone()], ..Default::default() };
        assert!(build(&opts, &p).is_err());
    }

    #[test]
    fn same_names_keep_path_order() {
        let t = Tmp::new("ties");
        for d in ["b", "a", "c/x"] {
            t.file(&format!("{d}/index.js"), 1);
        }
        let ix = scan(&[&t.0], &[]);
        let dirs: Vec<PathBuf> = (0..ix.len() as u32).filter(|&i| ix.name(i) == b"index.js").map(|i| ix.path(i).parent().unwrap().strip_prefix(&t.0).unwrap().to_path_buf()).collect();
        assert_eq!(dirs, [PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c").join("x")]);
    }
}
