//! 휴지통 읽기·되살리기.
//!
//! - **Windows**: 드라이브마다 `X:\$Recycle.Bin\<사용자 SID>\` 안에 지운 것 하나당 파일 두 개가 있다.
//!   `$I…`는 기록(원래 경로·크기·지운 때), `$R…`는 내용(이름 뒤쪽과 확장자가 같다). 지운 폴더는 `$R…`가
//!   폴더이고 그 안에 원래 내용이 그대로 있다. FAT·exFAT 드라이브는 사용자 폴더 없이 바로 들어 있다.
//! - **그 외(freedesktop)**: `~/.local/share/Trash/files/이름` + `info/이름.trashinfo`
//!   (드라이브별로는 `<맨 위>/.Trash-<uid>`).
//!
//! 기록 파일을 직접 읽으므로 빠르고, 지운 폴더 안에 든 파일 이름까지 찾을 수 있다.
//! 휴지통을 비웠거나 Shift+Delete로 지운 것은 기록이 남지 않아 찾을 수 없다.

use crate::index::{flag, os_to_bytes, path_to_bytes, TrashItem, NONE};
use crate::scan::{unix_secs, walk, Cx};
use anyhow::{ensure, Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 휴지통 하나가 있는 곳.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bin {
    /// Windows 휴지통 폴더(`X:\$Recycle.Bin`)
    #[cfg_attr(not(windows), allow(dead_code))]
    Windows(PathBuf),
    /// freedesktop 휴지통 폴더(`files/`와 `info/`가 든 곳)와, 상대 경로로 적힌 기록의 기준이 되는 맨 위 폴더
    #[cfg_attr(windows, allow(dead_code))]
    Xdg(PathBuf, PathBuf),
}

impl Bin {
    pub fn dir(&self) -> &Path {
        match self {
            Bin::Windows(d) | Bin::Xdg(d, _) => d,
        }
    }
}

/// `$I…` 기록 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// 지우기 전 전체 경로
    pub original: String,
    pub size: u64,
    /// 지운 때(유닉스 초)
    pub deleted: i64,
}

/// Windows 시각(1601년부터 100나노초 단위) → 유닉스 초.
fn filetime_secs(ft: u64) -> i64 {
    (ft / 10_000_000) as i64 - 11_644_473_600
}

/// `$I…` 파일을 읽는다. 판 1(Vista~8.1): 경로가 520바이트 고정. 판 2(Windows 10~): 글자 수 + 경로.
pub fn parse_record(b: &[u8]) -> Option<Record> {
    let u64_at = |at: usize| b.get(at..at + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()));
    let (version, size, when) = (u64_at(0)?, u64_at(8)?, u64_at(16)?);
    let text = match version {
        1 => &b[24..b.len().min(24 + 520)],
        2 => {
            let chars = u32::from_le_bytes(b.get(24..28)?.try_into().unwrap()) as usize;
            b.get(28..)?.get(..chars.checked_mul(2)?.min(b.len() - 28))?
        }
        _ => return None,
    };
    let units: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    let original = String::from_utf16_lossy(&units);
    (!original.is_empty()).then(|| Record { original, size, deleted: filetime_secs(when) })
}

/// `.trashinfo`를 읽는다: (경로 바이트, 지운 때). 경로는 %XX로 적혀 있다.
pub fn parse_trashinfo(text: &str) -> Option<(Vec<u8>, i64)> {
    let mut path = None;
    let mut deleted = 0;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("Path=") {
            let v = v.as_bytes();
            let mut out = Vec::with_capacity(v.len());
            let mut i = 0;
            while i < v.len() {
                let hex = (v[i] == b'%').then(|| v.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    None => {
                        out.push(v[i]);
                        i += 1;
                    }
                }
            }
            path = Some(out);
        } else if let Some(v) = line.strip_prefix("DeletionDate=") {
            use chrono::TimeZone;
            deleted = chrono::NaiveDateTime::parse_from_str(v.trim(), "%Y-%m-%dT%H:%M:%S").ok().and_then(|t| chrono::Local.from_local_datetime(&t).earliest()).map_or(0, |t| t.timestamp());
        }
    }
    path.filter(|p| !p.is_empty()).map(|p| (p, deleted))
}

/// 휴지통에서 찾은 것 하나.
struct Found {
    original: PathBuf,
    real: PathBuf,
    info: PathBuf,
    deleted: i64,
}

fn list_windows(bin: &Path, out: &mut Vec<Found>) {
    let Ok(rd) = std::fs::read_dir(bin) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            // 사용자별 폴더(S-1-5-…). 남의 것은 권한이 없어 그냥 비어 보인다.
            if name.starts_with("S-") {
                list_windows(&e.path(), out);
            }
            continue;
        }
        let Some(rest) = name.strip_prefix("$I") else { continue };
        // 기록은 1KB 안팎이다. 이상하게 큰 것은 읽지 않는다.
        if e.metadata().map_or(true, |m| m.len() > 1 << 16) {
            continue;
        }
        let Some(rec) = std::fs::read(e.path()).ok().and_then(|b| parse_record(&b)) else { continue };
        out.push(Found { original: PathBuf::from(rec.original), real: bin.join(format!("$R{rest}")), info: e.path(), deleted: rec.deleted });
    }
}

fn list_xdg(trash: &Path, top: &Path, out: &mut Vec<Found>) {
    let Ok(rd) = std::fs::read_dir(trash.join("info")) else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".trashinfo")) else {
            // UTF-8이 아닌 이름: 바이트로 다시 본다
            let b = os_to_bytes(&name);
            let Some(stem) = b.strip_suffix(b".trashinfo") else { continue };
            push_xdg(trash, top, &e.path(), &crate::index::bytes_to_path(stem), out);
            continue;
        };
        push_xdg(trash, top, &e.path(), Path::new(stem), out);
    }
}

fn push_xdg(trash: &Path, top: &Path, info: &Path, stem: &Path, out: &mut Vec<Found>) {
    let Some((path, deleted)) = std::fs::read_to_string(info).ok().and_then(|t| parse_trashinfo(&t)) else { return };
    let path = crate::index::bytes_to_path(&path);
    let original = if path.is_absolute() { path } else { top.join(path) };
    out.push(Found { original, real: trash.join("files").join(stem), info: info.to_path_buf(), deleted });
}

/// 이 PC의 휴지통들(찾을 곳이 놓인 드라이브의 것).
pub fn system_bins(roots: &[PathBuf]) -> Vec<Bin> {
    let mut v: Vec<Bin> = vec![];
    #[cfg(windows)]
    for r in roots {
        // 드라이브 맨 위(C:\)의 휴지통
        if let Some(top) = r.ancestors().last() {
            let bin = Bin::Windows(top.join("$Recycle.Bin"));
            if bin.dir().is_dir() && !v.contains(&bin) {
                v.push(bin);
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::os::unix::fs::MetadataExt;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        if let Some(d) = data {
            v.push(Bin::Xdg(d.join("Trash"), PathBuf::from("/")));
        }
        if let Some(uid) = home.and_then(|h| std::fs::metadata(h).ok()).map(|m| m.uid()) {
            for r in roots {
                for dir in [r.join(format!(".Trash-{uid}")), r.join(".Trash").join(uid.to_string())] {
                    v.push(Bin::Xdg(dir, r.clone()));
                }
            }
        }
        v.retain(|b| b.dir().join("info").is_dir());
    }
    let _ = roots;
    v
}

/// 휴지통들에 지금 무엇이 들어 있는지를 나타내는 값. 지우거나 되살리거나 비우면 값이 바뀐다.
/// 기록 파일을 읽지 않고 이름만 훑으므로 빠르다: 창으로 돌아올 때마다 불러 "그사이 휴지통이 바뀌었는지" 본다.
pub fn signature(bins: &[Bin]) -> u64 {
    // 이름마다 값을 내어 더한다(폴더를 읽는 순서는 정해져 있지 않으므로 순서와 상관없는 합으로)
    fn add(sig: &mut u64, name: &[u8]) {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in name {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
        *sig = sig.wrapping_add(h | 1);
    }
    fn windows(dir: &Path, users: bool, sig: &mut u64) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("$I") {
                add(sig, name.as_bytes());
            } else if users && name.starts_with("S-") && e.file_type().is_ok_and(|t| t.is_dir()) {
                windows(&e.path(), false, sig);
            }
        }
    }
    let mut sig = 0;
    for bin in bins {
        match bin {
            Bin::Windows(dir) => windows(dir, true, &mut sig),
            Bin::Xdg(dir, _) => {
                for e in std::fs::read_dir(dir.join("info")).into_iter().flatten().flatten() {
                    add(&mut sig, &os_to_bytes(&e.file_name()));
                }
            }
        }
    }
    sig
}

fn under(path: &Path, roots: &[PathBuf]) -> bool {
    if cfg!(windows) {
        let p = path.to_string_lossy().to_lowercase();
        roots.iter().any(|r| Path::new(&p).starts_with(r.to_string_lossy().to_lowercase()))
    } else {
        roots.iter().any(|r| path.starts_with(r))
    }
}

/// 휴지통들을 읽어 색인에 넣는다. 지운 폴더 안은 보통 폴더처럼 훑는다.
pub(crate) fn scan<'s>(scope: &rayon::Scope<'s>, cx: &'s Cx<'s>, roots: &[PathBuf], bins: &[Bin]) {
    let mut found = vec![];
    for bin in bins {
        match bin {
            Bin::Windows(dir) => list_windows(dir, &mut found),
            Bin::Xdg(dir, top) => list_xdg(dir, top, &mut found),
        }
    }
    // 원래 있던 폴더마다 자리 표시 항목 하나
    let mut holders: HashMap<PathBuf, Option<u32>> = HashMap::new();
    for f in found {
        if cx.sink.stopped() {
            return;
        }
        let (Some(dir), Some(name)) = (f.original.parent(), f.original.file_name()) else { continue };
        if !under(&f.original, roots) {
            continue;
        }
        // 내용이 없는 기록(이미 되살렸거나 지워진 것)은 넘어간다
        let Ok(meta) = std::fs::symlink_metadata(&f.real) else { continue };
        let holder = *holders.entry(dir.to_path_buf()).or_insert_with(|| cx.sink.add(NONE, &path_to_bytes(dir), 0, 0, flag::DIR | flag::HOLDER | flag::TRASH));
        let Some(holder) = holder else { return };
        let is_dir = meta.is_dir();
        let kind = if is_dir {
            flag::DIR
        } else if meta.file_type().is_symlink() {
            flag::LINK
        } else {
            0
        };
        let size = if kind == 0 { meta.len() } else { 0 };
        let Some(id) = cx.sink.add(holder, &os_to_bytes(name), size, unix_secs(meta.modified()), flag::TRASH | kind) else { return };
        cx.sink.add_trash(TrashItem { entry: id, real: f.real.clone(), info: f.info, deleted: f.deleted });
        if is_dir {
            scope.spawn(move |s| walk(s, cx, f.real, id, flag::TRASH));
        }
    }
}

fn copy_any(src: &Path, dst: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_any(&e.path(), &dst.join(e.file_name()))?;
        }
    } else if meta.file_type().is_symlink() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)?;
    } else {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

/// 탐색기의 휴지통 아이콘(비었는지 찼는지)을 지금 상태에 맞춘다. 휴지통 속 파일을 직접 옮긴 뒤에 부른다.
pub fn refresh_icon() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::FreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        // `SHUpdateRecycleBinIcon`은 이름으로 찾아 부른다(없는 Windows라면 그냥 넘어간다. 아이콘만 늦게 바뀐다)
        let dll: Vec<u16> = "shell32.dll".encode_utf16().chain(Some(0)).collect();
        let lib = LoadLibraryW(dll.as_ptr());
        if !lib.is_null() {
            if let Some(f) = GetProcAddress(lib, c"SHUpdateRecycleBinIcon".as_ptr().cast()) {
                let update: unsafe extern "system" fn() = std::mem::transmute(f);
                update();
            }
            FreeLibrary(lib);
        }
    }
}

/// 휴지통 항목을 원래 자리로 되돌린다. 그 자리에 같은 이름이 생겼으면 `이름 (2)`로 놓는다.
/// 되돌린 경로를 돌려준다.
pub fn restore(item: &TrashItem, original: &Path) -> Result<PathBuf> {
    ensure!(std::fs::symlink_metadata(&item.real).is_ok(), "휴지통에 이미 없습니다: {}", original.display());
    let dest = suite_core::fsutil::unique_path(original);
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("폴더를 만들 수 없습니다: {}", dir.display()))?;
    }
    // 휴지통은 같은 드라이브에 있어 보통 이름만 바꾸면 된다. 안 되면(다른 드라이브) 복사 후 지운다.
    if std::fs::rename(&item.real, &dest).is_err() {
        copy_any(&item.real, &dest).with_context(|| format!("되살리지 못했습니다: {}", dest.display()))?;
        let gone = if dest.is_dir() { std::fs::remove_dir_all(&item.real) } else { std::fs::remove_file(&item.real) };
        gone.with_context(|| format!("휴지통의 원본을 지우지 못했습니다: {}", item.real.display()))?;
    }
    if !item.info.as_os_str().is_empty() {
        let _ = std::fs::remove_file(&item.info);
    }
    Ok(dest)
}

/// 휴지통 속의 것(지운 폴더 안의 파일 하나도 된다)을 `dir`에 `name`으로 복사한다. 휴지통은 그대로 둔다.
pub fn copy_out(real: &Path, dir: &Path, name: &std::ffi::OsStr) -> Result<PathBuf> {
    let dest = suite_core::fsutil::unique_path(&dir.join(name));
    copy_any(real, &dest).with_context(|| format!("꺼내지 못했습니다: {}", dest.display()))?;
    Ok(dest)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::index::Index;
    use crate::scan::tests::Tmp;
    use crate::scan::{build, Progress, ScanOpts};

    /// Windows 10 형식의 `$I` 내용.
    pub fn record_v2(original: &str, size: u64, deleted_unix: i64) -> Vec<u8> {
        let mut b = vec![];
        b.extend_from_slice(&2u64.to_le_bytes());
        b.extend_from_slice(&size.to_le_bytes());
        b.extend_from_slice(&(((deleted_unix + 11_644_473_600) as u64) * 10_000_000).to_le_bytes());
        let units: Vec<u16> = original.encode_utf16().chain(Some(0)).collect();
        b.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for u in units {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b
    }

    /// 가짜 Windows 휴지통에 항목 하나를 만든다(내용은 `make`가 `$R…` 자리에 만든다).
    pub fn put_windows(bin: &Path, tag: &str, original: &Path, deleted: i64, make: impl FnOnce(&Path)) {
        let user = bin.join("S-1-5-21-1111-2222-3333-1001");
        std::fs::create_dir_all(&user).unwrap();
        let ext = original.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        std::fs::write(user.join(format!("$I{tag}{ext}")), record_v2(&original.to_string_lossy(), 0, deleted)).unwrap();
        make(&user.join(format!("$R{tag}{ext}")));
    }

    #[test]
    fn recycle_bin_records() {
        let v2 = record_v2(r"C:\Users\나\Desktop\보고서 최종.hwp", 123_456, 1_700_000_000);
        assert_eq!(parse_record(&v2), Some(Record { original: r"C:\Users\나\Desktop\보고서 최종.hwp".into(), size: 123_456, deleted: 1_700_000_000 }));
        // 판 1: 경로 칸이 520바이트 고정
        let mut v1 = vec![];
        v1.extend_from_slice(&1u64.to_le_bytes());
        v1.extend_from_slice(&77u64.to_le_bytes());
        v1.extend_from_slice(&((1_400_000_000u64 + 11_644_473_600) * 10_000_000).to_le_bytes());
        let mut path = [0u8; 520];
        for (i, u) in r"D:\old\a.txt".encode_utf16().enumerate() {
            path[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        v1.extend_from_slice(&path);
        assert_eq!(v1.len(), 544);
        assert_eq!(parse_record(&v1), Some(Record { original: r"D:\old\a.txt".into(), size: 77, deleted: 1_400_000_000 }));
        // 깨진 것들
        assert_eq!(parse_record(&[]), None);
        assert_eq!(parse_record(&v2[..20]), None);
        assert_eq!(parse_record(&v2[..27]), None);
        let mut odd = v2.clone();
        odd[0] = 9;
        assert_eq!(parse_record(&odd), None);
        let mut huge = v2.clone();
        huge[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_record(&huge).map(|r| r.original), Some(r"C:\Users\나\Desktop\보고서 최종.hwp".into()), "길이가 터무니없어도 있는 만큼만");
        let empty = record_v2("", 0, 0);
        assert_eq!(parse_record(&empty), None);
    }

    #[test]
    fn trashinfo_records() {
        let t = "[Trash Info]\nPath=/home/me/%EB%B3%B4%EA%B3%A0%EC%84%9C%20final%25.txt\nDeletionDate=2024-05-01T12:34:56\n";
        let (path, when) = parse_trashinfo(t).unwrap();
        assert_eq!(String::from_utf8(path).unwrap(), "/home/me/보고서 final%.txt");
        use chrono::TimeZone;
        assert_eq!(when, chrono::Local.with_ymd_and_hms(2024, 5, 1, 12, 34, 56).unwrap().timestamp());
        assert_eq!(parse_trashinfo("[Trash Info]\nPath=rel/a%zz.txt\n").unwrap(), (b"rel/a%zz.txt".to_vec(), 0));
        assert_eq!(parse_trashinfo("[Trash Info]\nDeletionDate=2024-05-01T12:34:56\n"), None);
        assert_eq!(parse_trashinfo("Path=\n"), None);
    }

    fn scan_with(root: &Path, bins: Vec<Bin>) -> Index {
        build(&ScanOpts { roots: vec![root.to_path_buf()], excludes: vec![], trash: true, bins: Some(bins), threads: 2, gentle: false }, &Progress::default()).unwrap()
    }

    fn by_name(ix: &Index, name: &str) -> u32 {
        let hits: Vec<u32> = (0..ix.len() as u32).filter(|&i| ix.name(i) == name.as_bytes() && ix.flags(i) & flag::HOLDER == 0).collect();
        assert_eq!(hits.len(), 1, "{name}: {hits:?}");
        hits[0]
    }

    #[test]
    fn deleted_files_are_indexed_with_their_old_paths_and_can_come_back() {
        let t = Tmp::new("bin");
        let live = t.0.join("live");
        let bin = t.0.join("$Recycle.Bin");
        std::fs::create_dir_all(live.join("문서")).unwrap();
        std::fs::write(live.join("문서").join("남은 것.txt"), "살아 있음").unwrap();
        put_windows(&bin, "AAAAAA", &live.join("문서").join("지운 보고서.hwp"), 1_700_000_000, |r| std::fs::write(r, "보고서").unwrap());
        put_windows(&bin, "BBBBBB", &live.join("문서").join("남은 것.txt"), 1_700_000_100, |r| std::fs::write(r, "옛 판").unwrap());
        put_windows(&bin, "CCCCCC", &live.join("없어진 폴더").join("사진첩"), 1_700_000_200, |r| {
            std::fs::create_dir_all(r.join("여름")).unwrap();
            std::fs::write(r.join("여름").join("바다.jpg"), vec![1u8; 500]).unwrap();
            std::fs::write(r.join("목록.txt"), "x").unwrap();
        });
        // 범위 밖에서 지운 것, 내용이 없는 기록, 남의 폴더
        put_windows(&bin, "DDDDDD", &t.0.join("다른 곳").join("밖.txt"), 1, |r| std::fs::write(r, "x").unwrap());
        put_windows(&bin, "EEEEEE", &live.join("내용 없음.txt"), 1, |_| {});
        std::fs::write(bin.join("S-1-5-21-1111-2222-3333-1001").join("desktop.ini"), "x").unwrap();

        let ix = scan_with(&live, vec![Bin::Windows(bin.clone())]);
        assert_eq!((ix.meta.files, ix.meta.dirs, ix.meta.trashed), (1, 2, 6), "산 것: 파일 1 + 폴더 2(뿌리 포함), 지운 것: 6");
        // 휴지통의 모습을 적어 둔다: 그대로면 같은 값, 바뀌면 다른 값
        let sig = signature(&[Bin::Windows(bin.clone())]);
        assert_eq!(ix.meta.trash_sig, sig);
        assert_ne!(sig, 0);
        assert_eq!(signature(&[Bin::Windows(bin.clone())]), sig);
        assert_eq!(signature(&[]), 0);
        assert_eq!(ix.trash_items().len(), 3);

        let report = by_name(&ix, "지운 보고서.hwp");
        assert_eq!(ix.flags(report), flag::TRASH);
        assert_eq!(ix.path(report), live.join("문서").join("지운 보고서.hwp"), "경로는 지우기 전 자리");
        assert_eq!(ix.real_path(report), bin.join("S-1-5-21-1111-2222-3333-1001").join("$RAAAAAA.hwp"));
        assert_eq!(ix.deleted(report), 1_700_000_000);
        assert_eq!(ix.size(report), "보고서".len() as u64);

        // 지운 폴더 안의 파일도 찾고, 원래 경로와 실제 위치를 둘 다 안다
        let sea = by_name(&ix, "바다.jpg");
        assert_eq!(ix.flags(sea), flag::TRASH);
        assert_eq!(ix.path(sea), live.join("없어진 폴더").join("사진첩").join("여름").join("바다.jpg"));
        assert_eq!(ix.real_path(sea), bin.join("S-1-5-21-1111-2222-3333-1001").join("$RCCCCCC").join("여름").join("바다.jpg"));
        assert_eq!(ix.deleted(sea), 1_700_000_200);
        let album = by_name(&ix, "사진첩");
        assert_eq!(ix.flags(album), flag::TRASH | flag::DIR);
        assert_eq!(ix.size(album), 501, "지운 폴더의 크기 = 안에 든 것의 합");

        // 살아 있는 파일과 같은 이름의 지운 파일이 따로 잡힌다
        let same: Vec<u8> = (0..ix.len() as u32).filter(|&i| ix.name(i) == "남은 것.txt".as_bytes()).map(|i| ix.flags(i)).collect();
        assert_eq!(same.len(), 2);
        assert!(same.contains(&0) && same.contains(&flag::TRASH));
        // 휴지통 폴더 자체는 보통 항목으로 훑지 않는다
        assert!((0..ix.len() as u32).all(|i| !ix.name_str(i).starts_with("$R") && !ix.name_str(i).starts_with("$I")));

        // 되살리기: 원래 자리로, 기록은 지워진다
        let (item, rel) = ix.trash_of(report).unwrap();
        assert!(rel.as_os_str().is_empty());
        let back = restore(item, &ix.path(report)).unwrap();
        assert_eq!(back, live.join("문서").join("지운 보고서.hwp"));
        assert_eq!(std::fs::read_to_string(&back).unwrap(), "보고서");
        assert!(!item.real.exists() && !item.info.exists());
        assert!(restore(item, &ix.path(report)).is_err(), "두 번은 안 된다");

        // 같은 이름이 이미 있으면 덮어쓰지 않고 옆에 놓는다
        let old = (0..ix.len() as u32).find(|&i| ix.name(i) == "남은 것.txt".as_bytes() && ix.flags(i) & flag::TRASH != 0).unwrap();
        let back = restore(ix.trash_of(old).unwrap().0, &ix.path(old)).unwrap();
        assert_eq!(back, live.join("문서").join("남은 것 (2).txt"));
        assert_eq!(std::fs::read_to_string(live.join("문서").join("남은 것.txt")).unwrap(), "살아 있음");
        assert_eq!(std::fs::read_to_string(&back).unwrap(), "옛 판");

        // 지운 폴더 안의 파일 하나만 꺼내기(휴지통은 그대로)
        let out = copy_out(&ix.real_path(sea), &live, std::ffi::OsStr::new("바다.jpg")).unwrap();
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 500);
        assert!(ix.real_path(sea).exists());

        // 지운 폴더 통째로 되살리기: 없어진 부모 폴더도 다시 만든다
        let back = restore(ix.trash_of(album).unwrap().0, &ix.path(album)).unwrap();
        assert_eq!(back, live.join("없어진 폴더").join("사진첩"));
        assert!(back.join("여름").join("바다.jpg").is_file());

        // 되살렸으니 휴지통의 모습이 달라졌다
        assert_ne!(signature(&[Bin::Windows(bin.clone())]), sig);
        // 다시 색인하면 휴지통에는 아무것도 없다(범위 밖 것과 내용 없는 기록은 원래 안 잡힌다)
        let again = scan_with(&live, vec![Bin::Windows(bin)]);
        assert_eq!(again.meta.trashed, 0);
        assert_ne!(again.meta.trash_sig, sig);
        assert_eq!(again.meta.files, 6);
    }

    #[test]
    fn freedesktop_trash_is_read_too() {
        let t = Tmp::new("xdg");
        let live = t.0.join("home");
        let trash = t.0.join("share").join("Trash");
        std::fs::create_dir_all(trash.join("files")).unwrap();
        std::fs::create_dir_all(trash.join("info")).unwrap();
        std::fs::create_dir_all(&live).unwrap();
        let enc = |p: &Path| p.to_string_lossy().bytes().map(|b| if b.is_ascii_alphanumeric() || b"/._-".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
        std::fs::write(trash.join("files").join("메모.txt"), "abc").unwrap();
        std::fs::write(trash.join("info").join("메모.txt.trashinfo"), format!("[Trash Info]\nPath={}\nDeletionDate=2024-05-01T12:34:56\n", enc(&live.join("글 모음").join("메모.txt")))).unwrap();
        // 상대 경로 기록(드라이브별 휴지통): 기준 폴더에 붙인다
        std::fs::write(trash.join("files").join("b.txt.2"), "b").unwrap();
        std::fs::write(trash.join("info").join("b.txt.2.trashinfo"), "[Trash Info]\nPath=sub/b.txt\nDeletionDate=2024-05-02T00:00:00\n").unwrap();
        let ix = scan_with(&live, vec![Bin::Xdg(trash.clone(), live.clone())]);
        assert_eq!(ix.meta.trashed, 2);
        let sig = signature(&[Bin::Xdg(trash.clone(), live.clone())]);
        assert!(sig != 0 && ix.meta.trash_sig == sig);
        let memo = by_name(&ix, "메모.txt");
        assert_eq!(ix.path(memo), live.join("글 모음").join("메모.txt"));
        assert_eq!(ix.real_path(memo), trash.join("files").join("메모.txt"));
        assert!(ix.deleted(memo) > 1_700_000_000);
        let b = by_name(&ix, "b.txt");
        assert_eq!(ix.path(b), live.join("sub").join("b.txt"));
        assert_eq!(ix.real_path(b), trash.join("files").join("b.txt.2"));
        let back = restore(ix.trash_of(memo).unwrap().0, &ix.path(memo)).unwrap();
        assert_eq!(std::fs::read_to_string(back).unwrap(), "abc");
        assert!(!trash.join("info").join("메모.txt.trashinfo").exists());
        assert_ne!(signature(&[Bin::Xdg(trash.clone(), live.clone())]), sig);
    }
}
