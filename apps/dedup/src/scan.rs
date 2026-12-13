//! 중복 파일 찾기: 크기가 같은 파일만 → 앞부분 해시 → 전체 해시(blake3) 순서로 좁힌다.
//! 내용이 바이트 단위로 같은 파일만 묶는다(이름·날짜는 보지 않음).

use anyhow::Result;
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::SystemTime;

/// 앞부분 해시에 읽는 크기
const HEAD: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub size: u64,
    pub files: Vec<FileInfo>,
}

impl Group {
    /// 하나만 남기면 되찾는 용량
    pub fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64).saturating_sub(1)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanOpts {
    pub min_size: u64,
    /// 비어 있으면 모든 확장자
    pub exts: Vec<String>,
    pub include_hidden: bool,
}

impl Default for ScanOpts {
    fn default() -> Self {
        ScanOpts { min_size: 1, exts: vec![], include_hidden: false }
    }
}

/// 진행 상황(다른 스레드에서 읽음)
#[derive(Default)]
pub struct Progress {
    pub stage: AtomicUsize,
    pub files_seen: AtomicUsize,
    pub bytes_total: AtomicU64,
    pub bytes_done: AtomicU64,
    pub cancel: AtomicBool,
}

pub const STAGE_LIST: usize = 0;
pub const STAGE_HEAD: usize = 1;
pub const STAGE_FULL: usize = 2;

impl Progress {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

pub fn is_hidden(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().starts_with('.')).unwrap_or(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        if let Ok(m) = std::fs::symlink_metadata(path) {
            if m.file_attributes() & (HIDDEN | SYSTEM) != 0 {
                return true;
            }
        }
    }
    name
}

/// 폴더·파일 목록을 펼쳐 조건에 맞는 파일을 모은다(같은 파일은 한 번만).
pub fn list_files(roots: &[PathBuf], opts: &ScanOpts, exts_override: Option<&[&str]>, p: &Progress) -> Vec<FileInfo> {
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    let want = |path: &Path| -> bool {
        let e = suite_core::fsutil::ext_lower(path);
        match exts_override {
            Some(list) => list.contains(&e.as_str()),
            None => opts.exts.is_empty() || opts.exts.iter().any(|x| x == &e),
        }
    };
    for root in roots {
        let walker = walkdir::WalkDir::new(root).follow_links(false).into_iter().filter_entry(|e| {
            e.depth() == 0 || opts.include_hidden || !is_hidden(e.path())
        });
        for e in walker.flatten() {
            if p.cancelled() {
                return out;
            }
            if !e.file_type().is_file() || !want(e.path()) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.len() < opts.min_size {
                continue;
            }
            let key = std::fs::canonicalize(e.path()).unwrap_or_else(|_| e.path().to_path_buf());
            if !seen.insert(key) {
                continue;
            }
            out.push(FileInfo { path: e.path().to_path_buf(), size: m.len(), modified: m.modified().ok() });
            p.files_seen.fetch_add(1, Ordering::Relaxed);
        }
    }
    out
}

fn hash_file(path: &Path, limit: Option<usize>, p: &Progress) -> Option<[u8; 32]> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut left = limit.unwrap_or(usize::MAX);
    while left > 0 {
        if p.cancelled() {
            return None;
        }
        let want = buf.len().min(left);
        let n = f.read(&mut buf[..want]).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        left -= n;
        p.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
    }
    Some(*h.finalize().as_bytes())
}

/// 같은 키끼리 묶고 2개 이상인 묶음만 남긴다.
fn split_by<K: std::hash::Hash + Eq + Send>(files: Vec<FileInfo>, key: impl Fn(&FileInfo) -> Option<K> + Sync) -> Vec<Vec<FileInfo>> {
    let keyed: Vec<(Option<K>, FileInfo)> = files.into_par_iter().map(|f| (key(&f), f)).collect();
    let mut map: HashMap<K, Vec<FileInfo>> = HashMap::new();
    for (k, f) in keyed {
        if let Some(k) = k {
            map.entry(k).or_default().push(f);
        }
    }
    map.into_values().filter(|v| v.len() > 1).collect()
}

/// 중복 묶음 찾기. 낭비 용량이 큰 묶음부터.
pub fn find_duplicates(files: Vec<FileInfo>, p: &Progress) -> Result<Vec<Group>> {
    // 1) 크기
    let mut by_size: HashMap<u64, Vec<FileInfo>> = HashMap::new();
    for f in files {
        by_size.entry(f.size).or_default().push(f);
    }
    let candidates: Vec<Vec<FileInfo>> = by_size.into_values().filter(|v| v.len() > 1).collect();
    // 2) 앞부분 해시(작은 파일은 이것으로 전체가 끝난다)
    p.stage.store(STAGE_HEAD, Ordering::Relaxed);
    p.bytes_total.store(candidates.iter().flatten().map(|f| f.size.min(HEAD as u64)).sum(), Ordering::Relaxed);
    p.bytes_done.store(0, Ordering::Relaxed);
    let mut heads = vec![];
    for g in candidates {
        if p.cancelled() {
            anyhow::bail!("취소됨");
        }
        heads.extend(split_by(g, |f| hash_file(&f.path, Some(HEAD), p)));
    }
    // 3) 전체 해시(앞부분보다 큰 파일만)
    p.stage.store(STAGE_FULL, Ordering::Relaxed);
    p.bytes_total.store(heads.iter().filter(|g| g[0].size > HEAD as u64).flatten().map(|f| f.size).sum(), Ordering::Relaxed);
    p.bytes_done.store(0, Ordering::Relaxed);
    let mut groups = vec![];
    for g in heads {
        if p.cancelled() {
            anyhow::bail!("취소됨");
        }
        let size = g[0].size;
        let parts = if size <= HEAD as u64 { vec![g] } else { split_by(g, |f| hash_file(&f.path, None, p)) };
        for mut files in parts {
            files.sort_by(|a, b| suite_core::fsutil::natural_cmp(&a.path.to_string_lossy(), &b.path.to_string_lossy()));
            groups.push(Group { size, files });
        }
    }
    if p.cancelled() {
        anyhow::bail!("취소됨");
    }
    groups.sort_by(|a, b| b.wasted().cmp(&a.wasted()).then_with(|| a.files[0].path.cmp(&b.files[0].path)));
    Ok(groups)
}

/// 묶음마다 남길 파일 고르는 규칙
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Keep {
    Oldest,
    Newest,
    ShortestPath,
    LongestPath,
}

impl Keep {
    pub const ALL: [Keep; 4] = [Keep::Oldest, Keep::Newest, Keep::ShortestPath, Keep::LongestPath];
    pub fn label(self) -> &'static str {
        match self {
            Keep::Oldest => "가장 오래된 파일",
            Keep::Newest => "가장 최근 파일",
            Keep::ShortestPath => "경로가 가장 짧은 파일",
            Keep::LongestPath => "경로가 가장 긴 파일",
        }
    }
}

/// 남길 파일의 위치. `prefer`(우선 폴더)에 든 파일이 있으면 그중에서 고른다.
pub fn pick_keep(files: &[FileInfo], rule: Keep, prefer: Option<&Path>) -> usize {
    let pool: Vec<usize> = match prefer {
        Some(dir) if files.iter().any(|f| f.path.starts_with(dir)) => (0..files.len()).filter(|&i| files[i].path.starts_with(dir)).collect(),
        _ => (0..files.len()).collect(),
    };
    let len = |i: &usize| files[*i].path.as_os_str().len();
    let time = |i: &usize| files[*i].modified.unwrap_or(SystemTime::UNIX_EPOCH);
    let pick = match rule {
        Keep::Oldest => pool.iter().copied().min_by_key(|i| (time(i), *i)),
        Keep::Newest => pool.iter().copied().max_by_key(|i| (time(i), std::cmp::Reverse(*i))),
        Keep::ShortestPath => pool.iter().copied().min_by_key(|i| (len(i), *i)),
        Keep::LongestPath => pool.iter().copied().max_by_key(|i| (len(i), std::cmp::Reverse(*i))),
    };
    pick.unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lite-dedup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_groups() {
        let d = tmp("scan");
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut big2 = big.clone();
        *big2.last_mut().unwrap() ^= 1; // 끝만 다름: 앞부분 해시는 같고 전체 해시는 다름
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::create_dir_all(d.join(".hidden")).unwrap();
        std::fs::write(d.join("a.txt"), b"hello").unwrap();
        std::fs::write(d.join("sub/b.txt"), b"hello").unwrap();
        std::fs::write(d.join("c.txt"), b"world").unwrap();
        std::fs::write(d.join("big1.bin"), &big).unwrap();
        std::fs::write(d.join("sub/big2.bin"), &big).unwrap();
        std::fs::write(d.join("big3.bin"), &big2).unwrap();
        std::fs::write(d.join(".hidden/a.txt"), b"hello").unwrap();
        std::fs::write(d.join("empty1"), b"").unwrap();
        std::fs::write(d.join("empty2"), b"").unwrap();
        let p = Progress::default();
        let files = list_files(&[d.clone(), d.join("a.txt")], &ScanOpts::default(), None, &p);
        assert_eq!(files.len(), 6, "{files:?}"); // 숨김·빈 파일 제외, a.txt 두 번 넣어도 한 번
        let groups = find_duplicates(files, &p).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].size, 200_000);
        assert_eq!(groups[0].files.len(), 2);
        assert!(groups[0].files.iter().all(|f| !f.path.ends_with("big3.bin")));
        assert_eq!(groups[1].files.len(), 2);
        // 숨김 포함
        let opts = ScanOpts { include_hidden: true, ..Default::default() };
        let groups = find_duplicates(list_files(std::slice::from_ref(&d), &opts, None, &p), &p).unwrap();
        assert_eq!(groups.iter().map(|g| g.files.len()).max(), Some(3));
        // 확장자 거르기
        let opts = ScanOpts { exts: vec!["bin".into()], ..Default::default() };
        let groups = find_duplicates(list_files(std::slice::from_ref(&d), &opts, None, &p), &p).unwrap();
        assert_eq!(groups.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn keep_rules() {
        let t = |s| Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s));
        let files = vec![
            FileInfo { path: "/x/long/path/a".into(), size: 1, modified: t(5) },
            FileInfo { path: "/x/a".into(), size: 1, modified: t(9) },
            FileInfo { path: "/y/a".into(), size: 1, modified: t(1) },
        ];
        assert_eq!(pick_keep(&files, Keep::Oldest, None), 2);
        assert_eq!(pick_keep(&files, Keep::Newest, None), 1);
        assert_eq!(pick_keep(&files, Keep::ShortestPath, None), 1);
        assert_eq!(pick_keep(&files, Keep::LongestPath, None), 0);
        assert_eq!(pick_keep(&files, Keep::Newest, Some(Path::new("/x/long"))), 0);
        assert_eq!(pick_keep(&files, Keep::Oldest, Some(Path::new("/x"))), 0);
    }
}
