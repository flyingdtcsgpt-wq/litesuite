//! 압축 형식별 목록·풀기·압축 구현.
//!
//! - ZIP: 읽기/쓰기, AES-256 암호(쓰기)·ZipCrypto/AES(읽기), CP949(한글 Windows) 파일명 자동 해독
//! - 7Z : 읽기/쓰기(LZMA2), AES-256 암호 + 헤더 암호화
//! - TAR / TAR.GZ: 읽기/쓰기
//! - RAR: 읽기(해제) 전용 — unrar 라이선스상 RAR 생성은 불가

use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use suite_core::fsutil;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind { Zip, SevenZ, Tar, TarGz, Rar }

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Zip => "ZIP",
            Kind::SevenZ => "7Z",
            Kind::Tar => "TAR",
            Kind::TarGz => "TAR.GZ",
            Kind::Rar => "RAR",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Zip => "zip",
            Kind::SevenZ => "7z",
            Kind::Tar => "tar",
            Kind::TarGz => "tar.gz",
            Kind::Rar => "rar",
        }
    }
    pub fn can_write(self) -> bool {
        !matches!(self, Kind::Rar)
    }
    pub fn supports_password(self) -> bool {
        matches!(self, Kind::Zip | Kind::SevenZ)
    }
}

/// 확장자 우선, 실패하면 파일 시그니처로 판별.
pub fn detect(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let by_ext = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(Kind::TarGz)
    } else {
        match fsutil::ext_lower(path).as_str() {
            "zip" => Some(Kind::Zip),
            "7z" => Some(Kind::SevenZ),
            "tar" => Some(Kind::Tar),
            "rar" => Some(Kind::Rar),
            _ => None,
        }
    };
    by_ext.or_else(|| {
        let mut head = [0u8; 8];
        let n = File::open(path).and_then(|mut f| f.read(&mut head)).ok()?;
        let h = &head[..n];
        if h.starts_with(b"PK\x03\x04") || h.starts_with(b"PK\x05\x06") {
            Some(Kind::Zip)
        } else if h.starts_with(b"7z\xBC\xAF\x27\x1C") {
            Some(Kind::SevenZ)
        } else if h.starts_with(b"Rar!") {
            Some(Kind::Rar)
        } else if h.starts_with(&[0x1f, 0x8b]) {
            Some(Kind::TarGz)
        } else {
            None
        }
    })
}

/// 암호가 필요하거나 틀렸을 때 GUI가 다시 묻도록 구분되는 오류.
#[derive(Debug)]
pub enum PasswordError { Required, Wrong }

impl std::fmt::Display for PasswordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PasswordError::Required => write!(f, "암호가 필요합니다"),
            PasswordError::Wrong => write!(f, "암호가 올바르지 않습니다"),
        }
    }
}
impl std::error::Error for PasswordError {}

pub fn password_error(e: &anyhow::Error) -> Option<&PasswordError> {
    e.downcast_ref::<PasswordError>()
}

#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub name: String,
    pub size: u64,
    pub packed: u64,
    pub is_dir: bool,
    pub encrypted: bool,
}

/// 진행 상황 공유(작업 스레드 ↔ 화면).
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub current: Mutex<String>,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn new() -> Arc<Progress> {
        Arc::new(Progress::default())
    }
    fn set_current(&self, s: &str) {
        if let Ok(mut c) = self.current.lock() {
            c.clear();
            c.push_str(s);
        }
    }
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            bail!("사용자가 취소했습니다");
        }
        Ok(())
    }
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed);
        if t == 0 { 0.0 } else { (self.done.load(Ordering::Relaxed) as f64 / t as f64).min(1.0) as f32 }
    }
}

/// 진행률을 세면서 복사(취소 확인 포함).
fn copy_progress(r: &mut dyn Read, w: &mut dyn Write, p: &Progress) -> Result<u64> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0;
    loop {
        p.check()?;
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        w.write_all(&buf[..n])?;
        total += n as u64;
        p.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    Ok(total)
}

/// 읽는 만큼 진행률을 올리는 Reader 래퍼(7z/tar 압축용).
struct CountingReader<'a, R> { inner: R, p: &'a Progress }
impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.p.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("사용자가 취소했습니다"));
        }
        let n = self.inner.read(buf)?;
        self.p.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// 압축 안 이름 → 안전한 상대 경로("../", 절대경로, 드라이브 문자 제거, Windows 금지 문자 치환).
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        let part = part.trim_end_matches([' ', '.']);
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        if part.len() == 2 && part.ends_with(':') {
            continue; // C:
        }
        let clean: String = part
            .chars()
            .map(|c| if r#"<>:"|?*"#.contains(c) || c.is_control() { '_' } else { c })
            .collect();
        out.push(clean);
    }
    let ok = out.components().all(|c| matches!(c, Component::Normal(_)));
    (ok && !out.as_os_str().is_empty()).then_some(out)
}

fn decode_zip_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        // 한글 Windows 탐색기·구형 압축 프로그램은 UTF-8 플래그 없이 CP949로 저장한다.
        Err(_) => encoding_rs::EUC_KR.decode(raw).0.into_owned(),
    }
}

fn zip_dt_to_system(dt: zip::DateTime) -> Option<std::time::SystemTime> {
    use chrono::TimeZone;
    let local = chrono::Local
        .with_ymd_and_hms(dt.year() as i32, dt.month() as u32, dt.day() as u32, dt.hour() as u32, dt.minute() as u32, dt.second() as u32)
        .single()?;
    Some(local.into())
}

// ───────────────────────────── 목록 ─────────────────────────────

pub fn list(path: &Path, password: Option<&str>) -> Result<Vec<EntryInfo>> {
    let kind = detect(path).ok_or_else(|| anyhow!("지원하지 않는 압축 형식입니다"))?;
    match kind {
        Kind::Zip => {
            let zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).context("ZIP을 읽을 수 없습니다")?;
            let mut v = Vec::with_capacity(zip.len());
            for i in 0..zip.len() {
                let e = zip.by_index_data(i)?;
                v.push(EntryInfo {
                    name: decode_zip_name(e.name_raw()),
                    size: e.size(),
                    packed: e.compressed_size(),
                    is_dir: e.is_dir(),
                    encrypted: e.encrypted(),
                });
            }
            Ok(v)
        }
        Kind::SevenZ => {
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let archive = sevenz_rust2::Archive::open_with_password(path, &pw).map_err(map_7z_err)?;
            Ok(archive
                .files
                .iter()
                .enumerate()
                .map(|(i, f)| EntryInfo {
                    name: f.name.clone(),
                    size: f.size,
                    packed: f.compressed_size,
                    is_dir: f.is_directory,
                    encrypted: archive.is_file_encrypted(i),
                })
                .collect())
        }
        Kind::Tar | Kind::TarGz => {
            let mut v = vec![];
            with_tar(path, kind, |ar| {
                for e in ar.entries()? {
                    let e = e?;
                    v.push(EntryInfo {
                        name: String::from_utf8_lossy(&e.path_bytes()).into_owned(),
                        size: e.size(),
                        packed: e.size(),
                        is_dir: e.header().entry_type().is_dir(),
                        encrypted: false,
                    });
                }
                Ok(())
            })?;
            Ok(v)
        }
        Kind::Rar => rar::list(path, password),
    }
}

fn with_tar<T>(path: &Path, kind: Kind, f: impl FnOnce(&mut tar::Archive<Box<dyn Read>>) -> Result<T>) -> Result<T> {
    let file = BufReader::new(File::open(path)?);
    let reader: Box<dyn Read> = if kind == Kind::TarGz { Box::new(flate2::read::GzDecoder::new(file)) } else { Box::new(file) };
    f(&mut tar::Archive::new(reader))
}

fn map_7z_err(e: sevenz_rust2::Error) -> anyhow::Error {
    match e {
        sevenz_rust2::Error::PasswordRequired => PasswordError::Required.into(),
        sevenz_rust2::Error::MaybeBadPassword(_) => PasswordError::Wrong.into(),
        other => anyhow!("7Z 오류: {other}"),
    }
}

fn map_zip_err(e: zip::result::ZipError) -> anyhow::Error {
    match e {
        zip::result::ZipError::InvalidPassword => PasswordError::Wrong.into(),
        zip::result::ZipError::UnsupportedArchive(m) if m == zip::result::ZipError::PASSWORD_REQUIRED => {
            PasswordError::Required.into()
        }
        other => anyhow!("ZIP 오류: {other}"),
    }
}

// ───────────────────────────── 미리보기 ─────────────────────────────

/// 항목 하나를 메모리로 읽는다(미리보기용, `limit` 바이트 초과 시 오류).
pub fn read_entry(path: &Path, name: &str, password: Option<&str>, limit: u64) -> Result<Vec<u8>> {
    let kind = detect(path).ok_or_else(|| anyhow!("지원하지 않는 형식"))?;
    let mut out = vec![];
    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?))?;
            let idx = (0..zip.len())
                .find(|&i| zip.by_index_data(i).map(|e| decode_zip_name(e.name_raw()) == name).unwrap_or(false))
                .ok_or_else(|| anyhow!("항목을 찾을 수 없음"))?;
            let encrypted = zip.by_index_data(idx)?.encrypted();
            let mut f = if encrypted {
                let pw = password.ok_or(PasswordError::Required)?;
                zip.by_index_decrypt(idx, pw.as_bytes()).map_err(map_zip_err)?
            } else {
                zip.by_index(idx).map_err(map_zip_err)?
            };
            if f.size() > limit {
                bail!("미리보기 크기 제한 초과");
            }
            f.read_to_end(&mut out)?;
        }
        Kind::SevenZ => {
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let mut r = sevenz_rust2::ArchiveReader::open(path, pw).map_err(map_7z_err)?;
            out = r.read_file(name).map_err(map_7z_err)?;
        }
        Kind::Tar | Kind::TarGz => {
            with_tar(path, kind, |ar| {
                for e in ar.entries()? {
                    let mut e = e?;
                    if String::from_utf8_lossy(&e.path_bytes()) == name {
                        if e.size() > limit {
                            bail!("미리보기 크기 제한 초과");
                        }
                        e.read_to_end(&mut out)?;
                        return Ok(());
                    }
                }
                bail!("항목을 찾을 수 없음")
            })?;
        }
        Kind::Rar => out = rar::read_entry(path, name, password)?,
    }
    Ok(out)
}

// ───────────────────────────── 풀기 ─────────────────────────────

/// "알아서 풀기" 대상 폴더: 최상위가 폴더 하나뿐이면 압축 파일 옆에 그대로,
/// 아니면 `<압축파일 이름>/` 폴더를 만들어 그 안에 푼다(반디집 방식).
pub fn auto_dest(archive: &Path, entries: &[EntryInfo]) -> PathBuf {
    let parent = archive.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut tops = std::collections::BTreeSet::new();
    let mut single_root_is_dir = true;
    for e in entries {
        if let Some(rel) = safe_rel(&e.name) {
            let mut comps = rel.components();
            if let Some(first) = comps.next() {
                tops.insert(first.as_os_str().to_os_string());
                if comps.next().is_none() && !e.is_dir {
                    single_root_is_dir = false; // 최상위에 파일이 있음
                }
            }
        }
    }
    if tops.len() == 1 && single_root_is_dir {
        let top = parent.join(tops.into_iter().next().unwrap());
        if !top.exists() {
            return parent; // 그 폴더가 새로 생긴다
        }
    }
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = name
        .strip_suffix(".tar.gz")
        .or_else(|| name.rsplit_once('.').map(|(s, _)| s))
        .unwrap_or(&name)
        .to_string();
    fsutil::unique_path(&parent.join(stem))
}

#[derive(Debug, Default)]
pub struct ExtractStats {
    pub files: usize,
    pub bytes: u64,
    pub dest: PathBuf,
}

pub fn extract(path: &Path, dest: &Path, password: Option<&str>, p: &Progress) -> Result<ExtractStats> {
    let kind = detect(path).ok_or_else(|| anyhow!("지원하지 않는 압축 형식입니다"))?;
    std::fs::create_dir_all(dest)?;
    let entries = list(path, password)?;
    p.total.store(entries.iter().map(|e| e.size).sum(), Ordering::Relaxed);
    let mut stats = ExtractStats { dest: dest.to_path_buf(), ..Default::default() };

    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?))?;
            for i in 0..zip.len() {
                p.check()?;
                let (name, encrypted, is_dir) = {
                    let e = zip.by_index_data(i)?;
                    (decode_zip_name(e.name_raw()), e.encrypted(), e.is_dir())
                };
                let Some(rel) = safe_rel(&name) else { continue };
                let out = dest.join(&rel);
                if is_dir {
                    std::fs::create_dir_all(&out)?;
                    continue;
                }
                p.set_current(&name);
                let mut f = if encrypted {
                    let pw = password.ok_or(PasswordError::Required)?;
                    zip.by_index_decrypt(i, pw.as_bytes()).map_err(map_zip_err)?
                } else {
                    zip.by_index(i).map_err(map_zip_err)?
                };
                let mtime = f.last_modified().and_then(zip_dt_to_system);
                stats.bytes += write_out(&out, &mut f, p, mtime).map_err(|e| {
                    // AES는 끝까지 읽어야 인증 실패를 알 수 있다.
                    if e.to_string().contains("Invalid checksum") || e.to_string().contains("authentication") {
                        PasswordError::Wrong.into()
                    } else {
                        e
                    }
                })?;
                stats.files += 1;
            }
        }
        Kind::SevenZ => {
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let mut r = sevenz_rust2::ArchiveReader::open(path, pw).map_err(map_7z_err)?;
            let mut err: Option<anyhow::Error> = None;
            r.for_each_entries(|entry, reader| {
                if p.cancel.load(Ordering::Relaxed) {
                    err = Some(anyhow!("사용자가 취소했습니다"));
                    return Ok(false);
                }
                let Some(rel) = safe_rel(&entry.name) else { return Ok(true) };
                let out = dest.join(rel);
                if entry.is_directory {
                    std::fs::create_dir_all(&out)?;
                    return Ok(true);
                }
                p.set_current(&entry.name);
                match write_out(&out, reader, p, None) {
                    Ok(n) => {
                        stats.bytes += n;
                        stats.files += 1;
                        Ok(true)
                    }
                    Err(e) => {
                        err = Some(e);
                        Ok(false)
                    }
                }
            })
            .map_err(map_7z_err)?;
            if let Some(e) = err {
                return Err(e);
            }
        }
        Kind::Tar | Kind::TarGz => {
            with_tar(path, kind, |ar| {
                for e in ar.entries()? {
                    p.check()?;
                    let mut e = e?;
                    let name = String::from_utf8_lossy(&e.path_bytes()).into_owned();
                    let Some(rel) = safe_rel(&name) else { continue };
                    let out = dest.join(rel);
                    let et = e.header().entry_type();
                    if et.is_dir() {
                        std::fs::create_dir_all(&out)?;
                    } else if et.is_file() {
                        p.set_current(&name);
                        let mtime = e.header().mtime().ok().map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
                        stats.bytes += write_out(&out, &mut e, p, mtime)?;
                        stats.files += 1;
                    } // 링크·장치 파일은 안전을 위해 건너뜀
                }
                Ok(())
            })?;
        }
        Kind::Rar => {
            let n = rar::extract(path, dest, password, p)?;
            stats.files = n;
            stats.bytes = p.done.load(Ordering::Relaxed);
        }
    }
    Ok(stats)
}

fn write_out(out: &Path, r: &mut dyn Read, p: &Progress, mtime: Option<std::time::SystemTime>) -> Result<u64> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let out = if out.exists() { fsutil::unique_path(out) } else { out.to_path_buf() };
    let mut f = std::io::BufWriter::new(File::create(&out).with_context(|| format!("만들기 실패: {}", out.display()))?);
    let res = copy_progress(r, &mut f, p);
    let f = f.into_inner().map_err(|e| e.into_error())?;
    match res {
        Ok(n) => {
            if let Some(t) = mtime {
                let _ = f.set_modified(t);
            }
            Ok(n)
        }
        Err(e) => {
            drop(f);
            let _ = std::fs::remove_file(&out);
            Err(e)
        }
    }
}

// ───────────────────────────── 압축 ─────────────────────────────

#[derive(Debug, Clone)]
pub struct CompressOptions {
    pub kind: Kind,
    /// 0(저장)~9(최대)
    pub level: u8,
    pub password: Option<String>,
}

/// 이미 압축된 형식은 다시 압축해도 줄지 않으므로 저장(Stored)만 한다.
const STORED_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "mp4", "mkv", "mp3", "aac", "zip", "7z", "rar", "gz", "pdf", "docx", "xlsx", "pptx", "hwpx"];

struct Item { abs: PathBuf, name: String, is_dir: bool, size: u64 }

/// 소스 목록 → (압축 안 이름, 실제 경로). 폴더는 폴더 이름을 포함해 재귀로.
fn collect_items(sources: &[PathBuf], exclude: &Path) -> Result<Vec<Item>> {
    let mut items = vec![];
    for src in sources {
        let base = src.parent().unwrap_or(Path::new(""));
        if src.is_dir() {
            for e in walkdir::WalkDir::new(src).sort_by_file_name() {
                let e = e?;
                if e.path() == exclude {
                    continue;
                }
                let rel = e.path().strip_prefix(base).unwrap_or(e.path());
                let name = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                let is_dir = e.file_type().is_dir();
                let size = if is_dir { 0 } else { e.metadata().map(|m| m.len()).unwrap_or(0) };
                items.push(Item { abs: e.path().to_path_buf(), name, is_dir, size });
            }
        } else if src.is_file() {
            let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
            items.push(Item { abs: src.clone(), name, is_dir: false, size: std::fs::metadata(src)?.len() });
        } else {
            bail!("찾을 수 없음: {}", src.display());
        }
    }
    Ok(items)
}

/// 기본 출력 경로: 파일 1개 → `이름.zip`, 여러 개 → `폴더이름.zip`.
pub fn default_output(sources: &[PathBuf], kind: Kind) -> PathBuf {
    let first = &sources[0];
    let dir = first.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = if sources.len() == 1 {
        if first.is_dir() {
            first.file_name().unwrap_or_default().to_string_lossy().into_owned()
        } else {
            first.file_stem().unwrap_or_default().to_string_lossy().into_owned()
        }
    } else {
        dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "압축".into())
    };
    fsutil::unique_path(&dir.join(format!("{stem}.{}", kind.ext())))
}

pub fn compress(sources: &[PathBuf], out: &Path, opts: &CompressOptions, p: &Progress) -> Result<u64> {
    if !opts.kind.can_write() {
        bail!("{} 형식으로는 압축할 수 없습니다", opts.kind.label());
    }
    let items = collect_items(sources, out)?;
    p.total.store(items.iter().map(|i| i.size).sum(), Ordering::Relaxed);
    let tmp = fsutil::tmp_sibling(out);
    let result = (|| -> Result<()> {
        match opts.kind {
            Kind::Zip => compress_zip(&items, &tmp, opts, p),
            Kind::SevenZ => compress_7z(&items, &tmp, opts, p),
            Kind::Tar | Kind::TarGz => compress_tar(&items, &tmp, opts, p),
            Kind::Rar => unreachable!(),
        }
    })();
    match result {
        Ok(()) => {
            fsutil::replace_file(&tmp, out)?;
            Ok(std::fs::metadata(out)?.len())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn zip_time(path: &Path) -> Option<zip::DateTime> {
    use chrono::{Datelike, Timelike};
    let t: chrono::DateTime<chrono::Local> = std::fs::metadata(path).ok()?.modified().ok()?.into();
    zip::DateTime::from_date_and_time(t.year() as u16, t.month() as u8, t.day() as u8, t.hour() as u8, t.minute() as u8, t.second() as u8).ok()
}

fn compress_zip(items: &[Item], tmp: &Path, opts: &CompressOptions, p: &Progress) -> Result<()> {
    use zip::write::SimpleFileOptions;
    let mut zw = zip::ZipWriter::new(std::io::BufWriter::new(File::create(tmp)?));
    for it in items {
        p.check()?;
        let mut o = SimpleFileOptions::default().large_file(it.size >= u32::MAX as u64);
        if let Some(t) = zip_time(&it.abs) {
            o = o.last_modified_time(t);
        }
        let stored = opts.level == 0 || STORED_EXTS.contains(&fsutil::ext_lower(&it.abs).as_str());
        o = if stored {
            o.compression_method(zip::CompressionMethod::Stored)
        } else {
            o.compression_method(zip::CompressionMethod::Deflated).compression_level(Some(opts.level.clamp(1, 9) as i64))
        };
        if it.is_dir {
            zw.add_directory(format!("{}/", it.name), o)?;
            continue;
        }
        p.set_current(&it.name);
        match opts.password.as_deref().filter(|s| !s.is_empty()) {
            Some(pw) => zw.start_file(&it.name, o.with_aes_encryption(zip::AesMode::Aes256, pw))?,
            None => zw.start_file(&it.name, o)?,
        }
        copy_progress(&mut BufReader::new(File::open(&it.abs)?), &mut zw, p)?;
    }
    zw.finish()?.flush()?;
    Ok(())
}

fn compress_7z(items: &[Item], tmp: &Path, opts: &CompressOptions, p: &Progress) -> Result<()> {
    use sevenz_rust2::{encoder_options::{AesEncoderOptions, Lzma2Options}, ArchiveEntry, ArchiveWriter, Password};
    let mut w = ArchiveWriter::create(tmp).map_err(|e| anyhow!("7Z 만들기 실패: {e}"))?;
    let lzma: sevenz_rust2::EncoderConfiguration = Lzma2Options::from_level(opts.level.clamp(1, 9) as u32).into();
    match opts.password.as_deref().filter(|s| !s.is_empty()) {
        Some(pw) => {
            w.set_content_methods(vec![AesEncoderOptions::new(Password::from(pw)).into(), lzma]);
            w.set_encrypt_header(true);
        }
        None => {
            w.set_content_methods(vec![lzma]);
        }
    }
    for it in items {
        p.check()?;
        let entry = ArchiveEntry::from_path(&it.abs, it.name.clone());
        if it.is_dir {
            w.push_archive_entry::<&[u8]>(entry, None).map_err(|e| anyhow!("{e}"))?;
        } else {
            p.set_current(&it.name);
            let r = CountingReader { inner: BufReader::new(File::open(&it.abs)?), p };
            w.push_archive_entry(entry, Some(r)).map_err(|e| anyhow!("{e}"))?;
        }
    }
    p.check()?;
    w.finish()?;
    Ok(())
}

fn compress_tar(items: &[Item], tmp: &Path, opts: &CompressOptions, p: &Progress) -> Result<()> {
    let file = std::io::BufWriter::new(File::create(tmp)?);
    let writer: Box<dyn Write> = if opts.kind == Kind::TarGz {
        Box::new(flate2::write::GzEncoder::new(file, flate2::Compression::new(opts.level.clamp(1, 9) as u32)))
    } else {
        Box::new(file)
    };
    let mut b = tar::Builder::new(writer);
    for it in items {
        p.check()?;
        if it.is_dir {
            b.append_dir(&it.name, &it.abs)?;
            continue;
        }
        p.set_current(&it.name);
        let meta = std::fs::metadata(&it.abs)?;
        let mut h = tar::Header::new_gnu();
        h.set_metadata(&meta);
        let mut r = CountingReader { inner: BufReader::new(File::open(&it.abs)?), p };
        b.append_data(&mut h, &it.name, &mut r)?;
    }
    b.into_inner()?.flush()?;
    Ok(())
}

// ───────────────────────────── RAR ─────────────────────────────

#[cfg(feature = "rar")]
mod rar {
    use super::*;
    use unrar::error::Code;

    fn map(e: unrar::error::UnrarError) -> anyhow::Error {
        match e.code {
            Code::MissingPassword => PasswordError::Required.into(),
            Code::BadPassword => PasswordError::Wrong.into(),
            _ => anyhow!("RAR 오류: {e}"),
        }
    }

    fn open<'a>(path: &'a Path, pw: &'a Option<Vec<u8>>) -> unrar::Archive<'a> {
        match pw {
            Some(p) => unrar::Archive::with_password(path, p),
            None => unrar::Archive::new(path),
        }
    }

    pub fn list(path: &Path, password: Option<&str>) -> Result<Vec<EntryInfo>> {
        let pw = password.map(|s| s.as_bytes().to_vec());
        let mut v = vec![];
        for h in open(path, &pw).open_for_listing().map_err(map)? {
            let h = h.map_err(map)?;
            v.push(EntryInfo {
                name: h.filename.to_string_lossy().replace('\\', "/"),
                size: h.unpacked_size,
                packed: h.unpacked_size,
                is_dir: h.is_directory(),
                encrypted: h.is_encrypted(),
            });
        }
        Ok(v)
    }

    pub fn read_entry(path: &Path, name: &str, password: Option<&str>) -> Result<Vec<u8>> {
        let pw = password.map(|s| s.as_bytes().to_vec());
        let mut ar = open(path, &pw).open_for_processing().map_err(map)?;
        while let Some(h) = ar.read_header().map_err(map)? {
            if h.entry().filename.to_string_lossy().replace('\\', "/") == name {
                return Ok(h.read().map_err(map)?.0);
            }
            ar = h.skip().map_err(map)?;
        }
        bail!("항목을 찾을 수 없음")
    }

    pub fn extract(path: &Path, dest: &Path, password: Option<&str>, p: &Progress) -> Result<usize> {
        let pw = password.map(|s| s.as_bytes().to_vec());
        let mut ar = open(path, &pw).open_for_processing().map_err(map)?;
        let mut n = 0;
        while let Some(h) = ar.read_header().map_err(map)? {
            p.check()?;
            let name = h.entry().filename.to_string_lossy().replace('\\', "/");
            let size = h.entry().unpacked_size;
            match safe_rel(&name) {
                Some(rel) if !h.entry().is_directory() => {
                    p.set_current(&name);
                    let out = dest.join(rel);
                    if let Some(parent) = out.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let out = if out.exists() { fsutil::unique_path(&out) } else { out };
                    ar = h.extract_to(&out).map_err(map)?;
                    p.done.fetch_add(size, Ordering::Relaxed);
                    n += 1;
                }
                Some(rel) => {
                    std::fs::create_dir_all(dest.join(rel))?;
                    ar = h.skip().map_err(map)?;
                }
                None => ar = h.skip().map_err(map)?,
            }
        }
        Ok(n)
    }
}

#[cfg(not(feature = "rar"))]
mod rar {
    use super::*;
    pub fn list(_: &Path, _: Option<&str>) -> Result<Vec<EntryInfo>> { bail!("이 빌드는 RAR을 지원하지 않습니다") }
    pub fn read_entry(_: &Path, _: &str, _: Option<&str>) -> Result<Vec<u8>> { bail!("이 빌드는 RAR을 지원하지 않습니다") }
    pub fn extract(_: &Path, _: &Path, _: Option<&str>, _: &Progress) -> Result<usize> { bail!("이 빌드는 RAR을 지원하지 않습니다") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_paths() {
        assert_eq!(safe_rel("../../etc/passwd"), Some(PathBuf::from("etc").join("passwd")));
        assert_eq!(safe_rel("C:\\Windows\\x.dll"), Some(PathBuf::from("Windows").join("x.dll")));
        assert_eq!(safe_rel("/abs/a"), Some(PathBuf::from("abs").join("a")));
        assert_eq!(safe_rel("a/b?c.txt"), Some(PathBuf::from("a").join("b_c.txt")));
        assert_eq!(safe_rel("../.."), None);
    }

    #[test]
    fn cp949_names() {
        let (bytes, _, _) = encoding_rs::EUC_KR.encode("한글.txt");
        assert_eq!(decode_zip_name(&bytes), "한글.txt");
        assert_eq!(decode_zip_name("utf8 한글".as_bytes()), "utf8 한글");
    }

    fn roundtrip(kind: Kind, password: Option<&str>) {
        let dir = std::env::temp_dir().join(format!("litezip-{}-{}-{}", kind.ext(), password.is_some(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("자료");
        std::fs::create_dir_all(src.join("하위")).unwrap();
        std::fs::write(src.join("a.txt"), "안녕하세요 ".repeat(1000)).unwrap();
        std::fs::write(src.join("하위/b.bin"), vec![7u8; 5000]).unwrap();
        let out = dir.join(format!("out.{}", kind.ext()));
        let p = Progress::new();
        let opts = CompressOptions { kind, level: 6, password: password.map(String::from) };
        compress(&[src.clone()], &out, &opts, &p).unwrap();
        assert!((p.fraction() - 1.0).abs() < 1e-6);

        let names: Vec<String> = list(&out, password).unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.iter().any(|n| n == "자료/하위/b.bin"), "{names:?}");

        if password.is_some() {
            let err = extract(&out, &dir.join("x"), None, &Progress::new()).unwrap_err();
            assert!(password_error(&err).is_some(), "{err:#}");
            let err = extract(&out, &dir.join("y"), Some("wrong-pw"), &Progress::new()).unwrap_err();
            assert!(password_error(&err).is_some(), "wrong pw: {err:#}");
        }
        let entries = list(&out, password).unwrap();
        assert_ne!(auto_dest(&out, &entries), dir, "existing folder must not be merged into");
        std::fs::remove_dir_all(&src).unwrap();
        let dest = auto_dest(&out, &entries);
        assert_eq!(dest, dir, "single top folder → extract next to archive");
        let st = extract(&out, &dest, password, &Progress::new()).unwrap();
        assert_eq!(st.files, 2);
        assert_eq!(std::fs::read(src.join("하위/b.bin")).unwrap(), vec![7u8; 5000]);
        let preview = read_entry(&out, "자료/a.txt", password, 1 << 20).unwrap();
        assert!(String::from_utf8(preview).unwrap().starts_with("안녕하세요"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test] fn zip_plain() { roundtrip(Kind::Zip, None) }
    #[test] fn zip_aes() { roundtrip(Kind::Zip, Some("비밀번호1")) }
    #[test] fn sevenz_plain() { roundtrip(Kind::SevenZ, None) }
    #[test] fn sevenz_aes() { roundtrip(Kind::SevenZ, Some("pw")) }
    #[test] fn targz() { roundtrip(Kind::TarGz, None) }
}

/// 출력 파일 이름으로 쓸 형식(아직 없는 파일이므로 확장자만 본다).
pub fn detect_for_output(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return Some(Kind::TarGz);
    }
    match fsutil::ext_lower(path).as_str() {
        "zip" => Some(Kind::Zip),
        "7z" => Some(Kind::SevenZ),
        "tar" => Some(Kind::Tar),
        _ => None,
    }
}
