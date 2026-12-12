//! 폴더 기반 비동기 동기화 엔진.
//!
//! 상주 프로세스 없이 **앱을 열 때 / 닫을 때 / 수동으로** 한 번씩 돈다.
//! 원격은 "아무 폴더"다 — OneDrive·구글 드라이브·Dropbox·NAS·USB 등 그 폴더를
//! 실제로 옮기는 일은 각 클라우드 클라이언트가 맡고, 이 엔진은 3-way 비교만 한다.
//!
//! ## 판정 규칙 (L=로컬, R=원격, B=지난 동기화 때의 기준)
//!
//! | L | R | 판정 |
//! |---|---|---|
//! | = R | = L | 같음 → 기준만 갱신 |
//! | 있음 | 없음 | B 없음 → 올림 / L=B → 원격에서 지워짐 → 로컬도 보관함으로 / L≠B → 올림(데이터 보존) |
//! | 없음 | 있음 | B 없음 → 내려받음 / R=B → 로컬에서 지워짐 → 원격도 보관함으로 / R≠B → 내려받음 |
//! | 다름 | 다름 | L=B → 내려받음 / R=B → 올림 / 둘 다 바뀜 → **충돌**: 로컬본을 `(충돌 사본 기기 날짜)`로 남기고 원격본을 받음 |
//!
//! 지워지는 파일은 바로 지우지 않고 보관함(`trash/`, 원격은 `.sync/trash/`)으로 옮긴다.

use crate::basket::FileLock;
use crate::{fsutil, paths::device_name, SuitePaths};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 동기화 범위.
pub const SCOPES: &[(&str, &str)] = &[
    ("settings", "모듈 설정·설치 목록"),
    ("presets", "변환·압축 프리셋"),
    ("workspace", "메모·워크스페이스 문서"),
];

/// 기기 전용 동기화 설정(`local/sync.json`, 동기화되지 않음).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncSettings {
    /// 원격 폴더(예: `D:\OneDrive`). 이 안에 `LiteSuite/`가 만들어진다.
    pub remote_root: Option<PathBuf>,
    pub device_name: String,
    /// 켜진 범위 id
    pub scopes: Vec<String>,
    /// 이보다 큰 파일은 건너뜀(MB).
    pub max_file_mb: u64,
    /// 건너뛸 확장자(대용량 영상·압축 파일 등).
    pub exclude_exts: Vec<String>,
}

impl Default for SyncSettings {
    fn default() -> Self {
        SyncSettings {
            remote_root: None,
            device_name: device_name(),
            scopes: SCOPES.iter().map(|(id, _)| id.to_string()).collect(),
            max_file_mb: 20,
            exclude_exts: ["mp4", "mkv", "avi", "mov", "zip", "7z", "rar", "iso", "exe", "msi"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

impl SyncSettings {
    fn file() -> PathBuf {
        SuitePaths::get().local_dir().join("sync.json")
    }
    pub fn load() -> SyncSettings {
        fsutil::read_json_or_default(&Self::file())
    }
    pub fn save(&self) -> Result<()> {
        fsutil::write_json(&Self::file(), self)
    }
    pub fn is_configured(&self) -> bool {
        self.remote_root.as_ref().is_some_and(|p| p.is_dir())
    }
    pub fn remote_base(&self) -> Option<PathBuf> {
        self.remote_root.as_ref().map(|r| r.join("LiteSuite"))
    }
}

/// 범위 id → (로컬 폴더, 원격 폴더)
pub fn scope_dirs(scope: &str, settings: &SyncSettings) -> Result<(PathBuf, PathBuf)> {
    let paths = SuitePaths::get();
    let remote = settings.remote_base().context("원격 폴더가 설정되지 않았습니다")?;
    let local = match scope {
        "settings" => paths.config_dir(),
        "presets" => paths.presets_dir(),
        "workspace" => paths.workspace_dir(),
        other => bail!("알 수 없는 동기화 범위: {other}"),
    };
    let remote_sub = if scope == "settings" { "config" } else { scope };
    Ok((local, remote.join(remote_sub)))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Base {
    hash: String,
    lsize: u64,
    lmtime: i128,
    rsize: u64,
    rmtime: i128,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    files: BTreeMap<String, Base>,
}

#[derive(Debug, Clone)]
struct Entry {
    size: u64,
    mtime: i128,
}

#[derive(Debug, Default, Clone)]
pub struct SyncReport {
    pub scope: String,
    pub pushed: Vec<String>,
    pub pulled: Vec<String>,
    pub deleted_local: Vec<String>,
    pub deleted_remote: Vec<String>,
    pub conflicts: Vec<String>,
    /// 최신본 우선 정책으로 자동 해결된 충돌(이전본은 보관함으로)
    pub auto_resolved: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

impl SyncReport {
    pub fn changed(&self) -> usize {
        self.pushed.len() + self.pulled.len() + self.deleted_local.len() + self.deleted_remote.len()
    }
}

impl fmt::Display for SyncReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] 올림 {} · 받음 {} · 로컬 삭제 {} · 원격 삭제 {} · 충돌 {} · 자동 해결 {} · 건너뜀 {}",
            self.scope,
            self.pushed.len(),
            self.pulled.len(),
            self.deleted_local.len(),
            self.deleted_remote.len(),
            self.conflicts.len(),
            self.auto_resolved.len(),
            self.skipped.len()
        )?;
        for e in &self.errors {
            write!(f, "\n  오류: {e}")?;
        }
        for c in &self.conflicts {
            write!(f, "\n  충돌: {c}")?;
        }
        Ok(())
    }
}

/// 설정된 범위(또는 지정 범위)를 동기화.
pub fn run(only_scope: Option<&str>) -> Result<Vec<SyncReport>> {
    let settings = SyncSettings::load();
    if !settings.is_configured() {
        bail!("동기화 폴더가 설정되지 않았거나 찾을 수 없습니다. 허브 → 동기화에서 원격 폴더를 지정하세요.");
    }
    let paths = SuitePaths::get();
    let remote_base = settings.remote_base().unwrap();
    std::fs::create_dir_all(remote_base.join(".sync"))?;

    let _local_lock = FileLock::acquire(&paths.local_dir().join("sync.lock"), Duration::from_secs(20))
        .context("이 기기에서 다른 동기화가 진행 중입니다")?;
    let _remote_lock = RemoteLock::acquire(&remote_base.join(".sync").join("lock.json"), &settings.device_name)?;

    let mut reports = vec![];
    for scope in settings.scopes.iter().filter(|s| only_scope.is_none_or(|o| o == s.as_str())) {
        let (local, remote) = scope_dirs(scope, &settings)?;
        let state_file = paths.local_dir().join("sync-state").join(format!("{scope}.json"));
        let opts = Options {
            device: settings.device_name.clone(),
            max_bytes: settings.max_file_mb * 1024 * 1024,
            exclude_exts: settings.exclude_exts.iter().map(|e| e.to_lowercase()).collect(),
            local_trash: paths.trash_dir().join("sync"),
            remote_trash: remote_base.join(".sync").join("trash"),
            newer_wins: scope != "workspace",
        };
        let mut rep = sync_dirs(&local, &remote, &state_file, &opts)?;
        rep.scope = scope.clone();
        reports.push(rep);
    }
    Ok(reports)
}

/// 동기화 옵션(테스트에서 직접 지정 가능).
#[derive(Debug, Clone)]
pub struct Options {
    pub device: String,
    pub max_bytes: u64,
    pub exclude_exts: Vec<String>,
    pub local_trash: PathBuf,
    pub remote_trash: PathBuf,
    /// true: 충돌 시 수정 시각이 늦은 쪽을 남기고 다른 쪽은 보관함으로(설정·프리셋).
    /// false: 둘 다 보존(로컬본을 충돌 사본으로) — 사용자 문서(워크스페이스).
    pub newer_wins: bool,
}

/// 두 폴더를 3-way 동기화한다. 상태는 `state_file`에 저장.
pub fn sync_dirs(local: &Path, remote: &Path, state_file: &Path, opts: &Options) -> Result<SyncReport> {
    std::fs::create_dir_all(local)?;
    std::fs::create_dir_all(remote)?;
    let mut state: State = fsutil::read_json_or_default(state_file);
    let mut rep = SyncReport::default();

    let lfiles = scan(local, opts, &mut rep.skipped);
    let rfiles = scan(remote, opts, &mut rep.skipped);
    let all: BTreeSet<String> = lfiles.keys().chain(rfiles.keys()).chain(state.files.keys()).cloned().collect();
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();

    for rel in all {
        let l = lfiles.get(&rel);
        let r = rfiles.get(&rel);
        let base = state.files.get(&rel).cloned();
        let lp = join_rel(local, &rel);
        let rp = join_rel(remote, &rel);

        // 크기·수정시각이 기준과 같으면 해시를 다시 계산하지 않는다.
        let lh = l.map(|e| cached_hash(&lp, e, base.as_ref(), true));
        let rh = r.map(|e| cached_hash(&rp, e, base.as_ref(), false));
        let bh = base.as_ref().map(|b| b.hash.clone());

        let result: Result<()> = (|| {
            match (lh.as_ref(), rh.as_ref()) {
                (None, None) => {
                    state.files.remove(&rel);
                }
                (Some(Ok(a)), Some(Ok(b))) if a == b => {
                    state.files.insert(rel.clone(), base_of(a, &lp, &rp));
                }
                (Some(Ok(a)), None) => {
                    if bh.as_deref() == Some(a.as_str()) {
                        move_to_trash(&lp, &opts.local_trash.join(&stamp).join(&rel))?;
                        state.files.remove(&rel);
                        rep.deleted_local.push(rel.clone());
                    } else {
                        copy_atomic(&lp, &rp)?;
                        state.files.insert(rel.clone(), base_of(a, &lp, &rp));
                        rep.pushed.push(rel.clone());
                    }
                }
                (None, Some(Ok(b))) => {
                    if bh.as_deref() == Some(b.as_str()) {
                        move_to_trash(&rp, &opts.remote_trash.join(&stamp).join(&rel))?;
                        state.files.remove(&rel);
                        rep.deleted_remote.push(rel.clone());
                    } else {
                        copy_atomic(&rp, &lp)?;
                        state.files.insert(rel.clone(), base_of(b, &lp, &rp));
                        rep.pulled.push(rel.clone());
                    }
                }
                (Some(Ok(a)), Some(Ok(b))) => {
                    if bh.as_deref() == Some(a.as_str()) {
                        copy_atomic(&rp, &lp)?;
                        state.files.insert(rel.clone(), base_of(b, &lp, &rp));
                        rep.pulled.push(rel.clone());
                    } else if bh.as_deref() == Some(b.as_str()) {
                        copy_atomic(&lp, &rp)?;
                        state.files.insert(rel.clone(), base_of(a, &lp, &rp));
                        rep.pushed.push(rel.clone());
                    } else if opts.newer_wins {
                        let (lm, rm) = (l.map(|e| e.mtime).unwrap_or(0), r.map(|e| e.mtime).unwrap_or(0));
                        if lm >= rm {
                            move_to_trash(&rp, &opts.remote_trash.join(&stamp).join(&rel))?;
                            copy_atomic(&lp, &rp)?;
                            state.files.insert(rel.clone(), base_of(a, &lp, &rp));
                            rep.auto_resolved.push(format!("{rel} → 이 기기 쪽이 최신"));
                        } else {
                            move_to_trash(&lp, &opts.local_trash.join(&stamp).join(&rel))?;
                            copy_atomic(&rp, &lp)?;
                            state.files.insert(rel.clone(), base_of(b, &lp, &rp));
                            rep.auto_resolved.push(format!("{rel} → 원격 쪽이 최신"));
                        }
                    } else {
                        // 충돌: 로컬본을 사본으로 남기고(양쪽에 올림) 원격본을 원래 이름으로 받는다.
                        let conflict_rel = conflict_name(&rel, &opts.device);
                        let clp = join_rel(local, &conflict_rel);
                        let crp = join_rel(remote, &conflict_rel);
                        move_to_trash(&lp, &clp)?;
                        copy_atomic(&clp, &crp)?;
                        state.files.insert(conflict_rel.clone(), base_of(a, &clp, &crp));
                        copy_atomic(&rp, &lp)?;
                        state.files.insert(rel.clone(), base_of(b, &lp, &rp));
                        rep.conflicts.push(format!("{rel} → 로컬본은 {conflict_rel}"));
                    }
                }
                (Some(Err(e)), _) | (_, Some(Err(e))) => bail!("{e}"),
            }
            Ok(())
        })();
        if let Err(e) = result {
            rep.errors.push(format!("{rel}: {e:#}"));
        }
    }

    fsutil::write_json(state_file, &state)?;
    Ok(rep)
}

fn base_of(hash: &str, lp: &Path, rp: &Path) -> Base {
    let (lsize, lmtime) = stat(lp);
    let (rsize, rmtime) = stat(rp);
    Base { hash: hash.to_string(), lsize, lmtime, rsize, rmtime }
}

fn stat(p: &Path) -> (u64, i128) {
    std::fs::metadata(p).map(|m| (m.len(), mtime_of(&m))).unwrap_or((0, 0))
}

fn mtime_of(m: &std::fs::Metadata) -> i128 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

fn cached_hash(p: &Path, e: &Entry, base: Option<&Base>, local: bool) -> Result<String> {
    if let Some(b) = base {
        let (s, m) = if local { (b.lsize, b.lmtime) } else { (b.rsize, b.rmtime) };
        if s == e.size && m == e.mtime && m != 0 {
            return Ok(b.hash.clone());
        }
    }
    hash_file(p)
}

pub fn hash_file(p: &Path) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    let mut f = std::fs::File::open(p).with_context(|| format!("열기 실패: {}", p.display()))?;
    std::io::copy(&mut f, &mut hasher)?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn is_ignored_name(name: &str) -> bool {
    name.ends_with(".tmp-lite")
        || name.starts_with("~$")
        || matches!(name, ".DS_Store" | "Thumbs.db" | "desktop.ini" | ".sync")
}

fn scan(root: &Path, opts: &Options, skipped: &mut Vec<String>) -> BTreeMap<String, Entry> {
    let mut out = BTreeMap::new();
    let walker = walkdir::WalkDir::new(root).into_iter().filter_entry(|e| {
        e.depth() == 0 || !is_ignored_name(&e.file_name().to_string_lossy())
    });
    for e in walker.filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()) {
        let Ok(rel) = e.path().strip_prefix(root) else { continue };
        let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        let Ok(meta) = e.metadata() else { continue };
        let ext = fsutil::ext_lower(e.path());
        if opts.exclude_exts.contains(&ext) || meta.len() > opts.max_bytes {
            if !skipped.contains(&rel) {
                skipped.push(rel);
            }
            continue;
        }
        out.insert(rel, Entry { size: meta.len(), mtime: mtime_of(&meta) });
    }
    out
}

fn join_rel(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(root.to_path_buf(), |p, part| p.join(part))
}

fn conflict_name(rel: &str, device: &str) -> String {
    let (dir, file) = match rel.rsplit_once('/') {
        Some((d, f)) => (format!("{d}/"), f.to_string()),
        None => (String::new(), rel.to_string()),
    };
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (file.clone(), String::new()),
    };
    let when = chrono::Local::now().format("%Y-%m-%d %H%M%S");
    let device = crate::settings::sanitize_name(device);
    format!("{dir}{stem} (충돌 사본 {device} {when}){ext}")
}

fn copy_atomic(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = fsutil::tmp_sibling(dst);
    std::fs::copy(src, &tmp).with_context(|| format!("복사 실패: {} → {}", src.display(), dst.display()))?;
    fsutil::replace_file(&tmp, dst)
}

fn move_to_trash(p: &Path, trash: &Path) -> Result<()> {
    if let Some(parent) = trash.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(p, trash).is_err() {
        std::fs::copy(p, trash)?;
        std::fs::remove_file(p)?;
    }
    Ok(())
}

/// 원격 폴더의 기기 간 잠금(`.sync/lock.json`). 2분 넘은 잠금은 무시한다.
struct RemoteLock(PathBuf);

impl RemoteLock {
    fn acquire(path: &Path, device: &str) -> Result<RemoteLock> {
        #[derive(Serialize, Deserialize)]
        struct L { device: String, pid: u32, at: u64 }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        if let Ok(existing) = fsutil::read_json::<L>(path) {
            let fresh = now.saturating_sub(existing.at) < 120;
            if fresh && existing.device != device {
                bail!("다른 기기({})가 동기화 중입니다. 잠시 후 다시 시도하세요.", existing.device);
            }
        }
        fsutil::write_json(path, &L { device: device.to_string(), pid: std::process::id(), at: now })?;
        Ok(RemoteLock(path.to_path_buf()))
    }
}

impl Drop for RemoteLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        _dir: tempdir::Dir,
        a: PathBuf,
        b: PathBuf,
        remote: PathBuf,
        sa: PathBuf,
        sb: PathBuf,
        opts: Options,
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new(tag: &str) -> Dir {
                let p = std::env::temp_dir().join(format!("litesuite-test-{tag}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn env(tag: &str) -> Env {
        let d = tempdir::Dir::new(tag);
        let root = d.0.clone();
        Env {
            a: root.join("pcA"),
            b: root.join("pcB"),
            remote: root.join("cloud"),
            sa: root.join("stateA.json"),
            sb: root.join("stateB.json"),
            opts: Options {
                device: "PC-A".into(),
                max_bytes: 1024,
                exclude_exts: vec!["mp4".into()],
                local_trash: root.join("trash"),
                remote_trash: root.join("cloud-trash"),
                newer_wins: false,
            },
            _dir: d,
        }
    }

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }
    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn push_pull_between_two_devices() {
        let e = env("pp");
        write(&e.a.join("note.md"), "hello");
        write(&e.a.join("sub/deep.md"), "deep");
        let r = sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        assert_eq!(r.pushed.len(), 2);
        let r = sync_dirs(&e.b, &e.remote, &e.sb, &e.opts).unwrap();
        assert_eq!(r.pulled.len(), 2);
        assert_eq!(read(&e.b.join("sub/deep.md")), "deep");
        // 아무 변화 없으면 다시 돌려도 0
        let r = sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        assert_eq!(r.changed(), 0);
    }

    #[test]
    fn delete_propagates_to_trash() {
        let e = env("del");
        write(&e.a.join("x.md"), "x");
        sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        sync_dirs(&e.b, &e.remote, &e.sb, &e.opts).unwrap();
        std::fs::remove_file(e.b.join("x.md")).unwrap();
        let r = sync_dirs(&e.b, &e.remote, &e.sb, &e.opts).unwrap();
        assert_eq!(r.deleted_remote, vec!["x.md"]);
        let r = sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        assert_eq!(r.deleted_local, vec!["x.md"]);
        assert!(!e.a.join("x.md").exists());
    }

    #[test]
    fn both_changed_makes_conflict_copy() {
        let e = env("cf");
        write(&e.a.join("n.md"), "v1");
        sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        sync_dirs(&e.b, &e.remote, &e.sb, &e.opts).unwrap();
        write(&e.b.join("n.md"), "from B");
        sync_dirs(&e.b, &e.remote, &e.sb, &e.opts).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        write(&e.a.join("n.md"), "from A!");
        let r = sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        assert_eq!(r.conflicts.len(), 1, "{r}");
        assert_eq!(read(&e.a.join("n.md")), "from B");
        let copy = std::fs::read_dir(&e.a)
            .unwrap()
            .filter_map(|x| x.ok())
            .find(|x| x.file_name().to_string_lossy().contains("충돌 사본"))
            .expect("conflict copy");
        assert_eq!(read(&copy.path()), "from A!");
        // 충돌 사본도 원격에 올라가 다른 기기로 전달된다
        let r = sync_dirs(&e.b, &e.remote, &e.sb, &e.opts).unwrap();
        assert_eq!(r.pulled.len(), 1);
    }

    #[test]
    fn newer_wins_for_settings() {
        let mut e = env("nw");
        e.opts.newer_wins = true;
        write(&e.b.join("modules.json"), "old-from-B");
        sync_dirs(&e.b, &e.remote, &e.sb, &e.opts).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&e.a.join("modules.json"), "newer-from-A");
        // 첫 동기화(기준 없음)인데 양쪽 내용이 다름 → 최신(A) 유지, 사본 없음
        let r = sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        assert_eq!(r.auto_resolved.len(), 1, "{r}");
        assert!(r.conflicts.is_empty());
        assert_eq!(read(&e.remote.join("modules.json")), "newer-from-A");
        assert_eq!(std::fs::read_dir(&e.a).unwrap().count(), 1, "충돌 사본이 생기면 안 됨");
        assert!(e.opts.remote_trash.exists(), "이전본은 보관함으로");
    }

    #[test]
    fn excludes_large_and_blocked_ext() {
        let e = env("ex");
        write(&e.a.join("movie.mp4"), "x");
        write(&e.a.join("big.md"), &"a".repeat(2048));
        write(&e.a.join("ok.md"), "ok");
        let r = sync_dirs(&e.a, &e.remote, &e.sa, &e.opts).unwrap();
        assert_eq!(r.pushed, vec!["ok.md"]);
        assert_eq!(r.skipped.len(), 2);
    }

    #[test]
    fn conflict_name_format() {
        let n = conflict_name("dir/a.b.md", "PC:1");
        assert!(n.starts_with("dir/a.b (충돌 사본 PC_1 "));
        assert!(n.ends_with(").md"));
    }
}
