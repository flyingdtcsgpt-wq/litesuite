//! 압축 형식별 목록·풀기·압축 구현. 압축 도구(lite-zip)와 이미지 뷰어(lite-view)가 함께 쓴다.
//!
//! - ZIP: 읽기/쓰기, AES-256 암호(쓰기)·ZipCrypto/AES(읽기), CP949(한글 Windows) 파일명 자동 해독.
//!   여러 코어로 나눠 압축한다. 읽기는 Deflate64·LZMA·XZ·PPMd와 옛 방식(Implode 등)도 된다.
//! - 7Z : 읽기/쓰기(LZMA2 솔리드 묶음, 실행 파일 BCJ 필터, 다중 스레드), AES-256 암호 + 헤더 암호화
//! - TAR / TAR.GZ: 읽기/쓰기. TAR.BZ2·TAR.XZ·TAR.ZST와 파일 하나를 압축한 .gz/.bz2/.xz/.zst는 읽기만
//! - RAR: 읽기(해제) 전용 — unrar 라이선스상 RAR 생성은 불가

use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use suite_core::fsutil;

mod reader;
pub use reader::{is_cancelled, Cancelled, Reader, MAX_ENTRY};

/// `Tar*`는 "그 방식으로 압축한 흐름"이다. 안에 든 것이 tar면 여러 파일, 아니면 파일 하나로 다룬다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind { Zip, SevenZ, Tar, TarGz, TarBz2, TarXz, TarZst, Rar }

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Zip => "ZIP",
            Kind::SevenZ => "7Z",
            Kind::Tar => "TAR",
            Kind::TarGz => "TAR.GZ",
            Kind::TarBz2 => "TAR.BZ2",
            Kind::TarXz => "TAR.XZ",
            Kind::TarZst => "TAR.ZST",
            Kind::Rar => "RAR",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Zip => "zip",
            Kind::SevenZ => "7z",
            Kind::Tar => "tar",
            Kind::TarGz => "tar.gz",
            Kind::TarBz2 => "tar.bz2",
            Kind::TarXz => "tar.xz",
            Kind::TarZst => "tar.zst",
            Kind::Rar => "rar",
        }
    }
    pub fn can_write(self) -> bool {
        matches!(self, Kind::Zip | Kind::SevenZ | Kind::Tar | Kind::TarGz)
    }
    pub fn supports_password(self) -> bool {
        matches!(self, Kind::Zip | Kind::SevenZ)
    }
}

/// 이름 끝의 겹친 확장자(.tar.gz 등). 풀 폴더 이름을 정할 때 통째로 뗀다.
const TAR_SUFFIXES: &[(&str, Kind)] = &[
    (".tar.gz", Kind::TarGz), (".tgz", Kind::TarGz),
    (".tar.bz2", Kind::TarBz2), (".tbz2", Kind::TarBz2), (".tbz", Kind::TarBz2),
    (".tar.xz", Kind::TarXz), (".txz", Kind::TarXz),
    (".tar.zst", Kind::TarZst), (".tzst", Kind::TarZst),
];

/// 내용 앞머리의 표식(시그니처)을 먼저 보고, 알 수 없으면 확장자로 판별한다.
///
/// 확장자와 실제 형식이 다른 파일이 흔해서(.cbr인데 ZIP, .zip인데 RAR) 내용을 우선한다.
/// 표식이 없는 경우(자동 풀림 EXE 뒤에 붙은 ZIP 등)는 확장자를 믿는다.
pub fn detect(path: &Path) -> Option<Kind> {
    by_signature(path).or_else(|| by_extension(path))
}

fn by_extension(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    TAR_SUFFIXES.iter().find(|(suf, _)| name.ends_with(suf)).map(|(_, k)| *k).or_else(|| match fsutil::ext_lower(path).as_str() {
        "zip" | "cbz" => Some(Kind::Zip),
        "7z" | "cb7" => Some(Kind::SevenZ),
        "tar" | "cbt" => Some(Kind::Tar),
        "rar" | "cbr" => Some(Kind::Rar),
        "gz" => Some(Kind::TarGz),
        "bz2" => Some(Kind::TarBz2),
        "xz" => Some(Kind::TarXz),
        "zst" => Some(Kind::TarZst),
        _ => None,
    })
}

fn by_signature(path: &Path) -> Option<Kind> {
    let mut head = [0u8; 512];
    let mut file = File::open(path).ok()?;
    let mut n = 0;
    while n < head.len() {
        match file.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let h = &head[..n];
    if h.starts_with(b"PK\x03\x04") || h.starts_with(b"PK\x05\x06") {
        Some(Kind::Zip)
    } else if h.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Some(Kind::SevenZ)
    } else if h.starts_with(b"Rar!") {
        Some(Kind::Rar)
    } else if h.starts_with(&[0x1f, 0x8b]) {
        Some(Kind::TarGz)
    } else if h.starts_with(b"BZh") {
        Some(Kind::TarBz2)
    } else if h.starts_with(b"\xFD7zXZ\x00") {
        Some(Kind::TarXz)
    } else if h.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        Some(Kind::TarZst)
    } else if n == 512 && tar_header_ok(&head) {
        Some(Kind::Tar)
    } else {
        None
    }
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
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst if !holds_tar(path, kind)? => {
            // 파일 하나를 압축한 것: 풀어 보아야 크기를 안다
            let size = std::io::copy(&mut open_stream(path, kind)?, &mut std::io::sink()).context("압축을 읽을 수 없습니다")?;
            Ok(vec![EntryInfo { name: inner_name(path), size, packed: std::fs::metadata(path)?.len(), is_dir: false, encrypted: false }])
        }
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst => {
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

/// 압축을 풀며 읽는 흐름(tar 자체는 그대로).
fn open_stream(path: &Path, kind: Kind) -> Result<Box<dyn Read>> {
    let file = BufReader::with_capacity(256 << 10, File::open(path)?);
    Ok(match kind {
        // 여러 조각을 이어 붙인 gz/bz2/xz도 끝까지 읽는다
        Kind::TarGz => Box::new(flate2::bufread::MultiGzDecoder::new(file)),
        Kind::TarBz2 => Box::new(bzip2::bufread::MultiBzDecoder::new(file)),
        Kind::TarXz => Box::new(lzma_rust2::XzReader::new(file, true)),
        Kind::TarZst => Box::new(ruzstd::decoding::StreamingDecoder::new(file).map_err(|e| anyhow!("ZST 오류: {e}"))?),
        _ => Box::new(file),
    })
}

/// tar 머리글(512바이트)인지: POSIX/GNU 표식이 있거나, 옛 tar라면 체크섬이 맞아야 한다.
fn tar_header_ok(h: &[u8; 512]) -> bool {
    if &h[257..262] == b"ustar" {
        return true;
    }
    let text: String = h[148..156].iter().map(|&b| b as char).filter(|c| c.is_digit(8)).collect();
    let Ok(stored) = u32::from_str_radix(&text, 8) else { return false };
    let sum: u32 = h.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u32 }).sum();
    stored == sum
}

/// 압축을 푼 내용이 tar인가(아니면 파일 하나를 압축한 것).
fn holds_tar(path: &Path, kind: Kind) -> Result<bool> {
    if kind == Kind::Tar {
        return Ok(true);
    }
    let mut head = [0u8; 512];
    let mut r = open_stream(path, kind)?;
    let mut n = 0;
    while n < head.len() {
        match r.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(anyhow!("압축을 읽을 수 없습니다: {e}")),
        }
    }
    Ok(n == head.len() && tar_header_ok(&head))
}

/// 파일 하나를 압축한 흐름의 안쪽 이름: `보고서.txt.gz` → `보고서.txt`.
fn inner_name(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if stem.is_empty() { "내용".into() } else { stem }
}

fn with_tar<T>(path: &Path, kind: Kind, f: impl FnOnce(&mut tar::Archive<Box<dyn Read>>) -> Result<T>) -> Result<T> {
    f(&mut tar::Archive::new(open_stream(path, kind)?))
}

/// sevenz-rust2 오류를 사람이 읽을 말로 바꾼다(이 라이브러리의 `Display`는 디버그 덤프를 그대로 낸다).
fn describe_7z(e: &sevenz_rust2::Error) -> String {
    use sevenz_rust2::Error as E;
    match e {
        E::BadSignature(_) => "7Z 파일이 아닙니다".into(),
        E::UnsupportedVersion { major, minor } => format!("지원하지 않는 7Z 버전입니다({major}.{minor})"),
        E::ChecksumVerificationFailed | E::NextHeaderCrcMismatch => "파일이 손상되었습니다(검사합이 맞지 않음)".into(),
        // 덧붙은 설명은 안에 든 이름을 길게 늘어놓은 것이라 짧을 때만 보여 준다
        E::Io(io, ctx) if ctx.is_empty() || ctx.len() > 80 => io.to_string(),
        E::Io(io, ctx) => format!("{io} ({ctx})"),
        E::FileOpen(io, name) => format!("열 수 없음: {name}: {io}"),
        E::Other(s) | E::Unsupported(s) => s.to_string(),
        E::UnsupportedCompressionMethod(m) => format!("지원하지 않는 압축 방식입니다: {m}"),
        E::MaxMemLimited { max_kb, actaul_kb } => format!("메모리가 부족합니다(필요 {}MB, 한도 {}MB)", actaul_kb / 1024, max_kb / 1024),
        E::FileNotFound => "압축 파일 안에 그런 항목이 없습니다".into(),
        other => format!("구조가 손상되었거나 지원하지 않는 형태입니다({other:?})"),
    }
}

fn map_7z_err(e: sevenz_rust2::Error) -> anyhow::Error {
    match e {
        sevenz_rust2::Error::PasswordRequired => PasswordError::Required.into(),
        sevenz_rust2::Error::MaybeBadPassword(_) => PasswordError::Wrong.into(),
        other => anyhow!("7Z 오류: {}", describe_7z(&other)),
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

// ───────────────────────────── 항목 하나 ─────────────────────────────

/// 항목 하나의 내용을 읽기 흐름으로 `f`에 넘긴다(RAR 제외). 두 번째 인자는 풀린 크기(모르면 None).
///
/// 솔리드 7z는 같은 묶음의 앞 항목을 먼저 풀어야 하므로, 그 양을 진행률에 넣고 취소도 받는다.
fn with_entry<T>(
    path: &Path,
    kind: Kind,
    name: &str,
    password: Option<&str>,
    p: &Progress,
    f: impl FnOnce(&mut dyn Read, Option<u64>) -> Result<T>,
) -> Result<T> {
    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?))?;
            let idx = (0..zip.len())
                .find(|&i| zip.by_index_data(i).map(|e| decode_zip_name(e.name_raw()) == name).unwrap_or(false))
                .ok_or_else(|| anyhow!("항목을 찾을 수 없음"))?;
            let encrypted = zip.by_index_data(idx)?.encrypted();
            let mut e = if encrypted {
                let pw = password.ok_or(PasswordError::Required)?;
                zip.by_index_decrypt(idx, pw.as_bytes()).map_err(map_zip_err)?
            } else {
                zip.by_index(idx).map_err(map_zip_err)?
            };
            let size = e.size();
            p.total.store(size, Ordering::Relaxed);
            f(&mut e, Some(size))
        }
        Kind::SevenZ => {
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let mut file = File::open(path)?;
            let ar = sevenz_rust2::Archive::read(&mut file, &pw).map_err(map_7z_err)?;
            let idx = ar.files.iter().position(|e| e.name() == name).ok_or_else(|| anyhow!("항목을 찾을 수 없음"))?;
            let size = ar.files[idx].size();
            let Some(block) = ar.stream_map.file_block_index[idx] else {
                return f(&mut std::io::empty(), Some(0)); // 빈 파일
            };
            let first = ar.stream_map.block_first_file_index[block];
            let before: u64 = ar.files[first..idx].iter().filter(|e| e.has_stream()).map(|e| e.size()).sum();
            p.total.store(before + size, Ordering::Relaxed);
            let target: *const sevenz_rust2::ArchiveEntry = &ar.files[idx];
            let (mut f, mut out) = (Some(f), None);
            sevenz_rust2::BlockDecoder::new(1, block, &ar, &pw, &mut file)
                .for_each_entries(&mut |entry, reader| {
                    if !std::ptr::eq(entry, target) {
                        // 솔리드 묶음의 앞 항목: 풀어서 버린다
                        if let Err(e) = copy_progress(reader, &mut std::io::sink(), p) {
                            out = Some(Err(e));
                            return Ok(false);
                        }
                        return Ok(true);
                    }
                    out = f.take().map(|f| f(reader, Some(size)));
                    Ok(false)
                })
                .map_err(map_7z_err)?;
            out.unwrap_or_else(|| Err(anyhow!("항목을 찾을 수 없음")))
        }
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst if !holds_tar(path, kind)? => f(&mut open_stream(path, kind)?, None),
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst => with_tar(path, kind, |ar| {
            for e in ar.entries()? {
                p.check()?;
                let mut e = e?;
                if String::from_utf8_lossy(&e.path_bytes()) == name {
                    let size = e.size();
                    p.total.store(size, Ordering::Relaxed);
                    return f(&mut e, Some(size));
                }
            }
            bail!("항목을 찾을 수 없음")
        }),
        Kind::Rar => bail!("RAR은 따로 처리합니다"),
    }
}

/// 항목 하나를 메모리로 읽는다(미리보기용, `limit` 바이트 초과 시 오류).
pub fn read_entry(path: &Path, name: &str, password: Option<&str>, limit: u64, p: &Progress) -> Result<Vec<u8>> {
    let kind = detect(path).ok_or_else(|| anyhow!("지원하지 않는 형식"))?;
    if kind == Kind::Rar {
        return rar::read_entry(path, name, password, limit);
    }
    with_entry(path, kind, name, password, p, |r, size| {
        if size.is_some_and(|s| s > limit) {
            bail!("미리보기 크기 제한 초과");
        }
        let mut out = vec![];
        r.take(limit.saturating_add(1)).read_to_end(&mut out)?;
        if out.len() as u64 > limit {
            bail!("미리보기 크기 제한 초과");
        }
        Ok(out)
    })
}

/// 항목 하나를 `dst` 파일로 꺼낸다. 메모리에 올리지 않고 흘려 쓰므로 몇 GB짜리도 된다.
pub fn extract_entry(path: &Path, name: &str, password: Option<&str>, dst: &Path, p: &Progress) -> Result<u64> {
    let kind = detect(path).ok_or_else(|| anyhow!("지원하지 않는 형식"))?;
    p.set_current(name);
    let tmp = fsutil::tmp_sibling(dst);
    let res = if kind == Kind::Rar {
        rar::extract_entry(path, name, password, &tmp, p)
    } else {
        with_entry(path, kind, name, password, p, |r, _| {
            let mut w = std::io::BufWriter::with_capacity(256 << 10, File::create(&tmp)?);
            let n = copy_progress(r, &mut w, p).map_err(|e| {
                // AES는 끝까지 읽어야 인증 실패를 알 수 있다.
                if e.to_string().contains("Invalid checksum") || e.to_string().contains("authentication") {
                    PasswordError::Wrong.into()
                } else {
                    e
                }
            })?;
            w.into_inner().map_err(|e| e.into_error())?;
            Ok(n)
        })
    };
    match res {
        Ok(n) => {
            fsutil::replace_file(&tmp, dst)?;
            Ok(n)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// ───────────────────────────── 검사 ─────────────────────────────

/// 압축을 디스크에 풀지 않고 끝까지 읽어 본다. 항목마다 CRC(ZIP·7Z·RAR)·암호 인증값(AES)을,
/// gz·bz2·xz·zst는 흐름 끝의 검사값까지 확인한다. 이상이 없으면 (파일 수, 풀린 바이트).
///
/// 백업을 지우기 전이나 내려받은 파일이 온전한지 볼 때 쓴다.
pub fn test(path: &Path, password: Option<&str>, p: &Progress) -> Result<(usize, u64)> {
    let kind = detect(path).ok_or_else(|| anyhow!("지원하지 않는 압축 형식입니다"))?;
    let entries = list(path, password)?;
    p.total.store(entries.iter().map(|e| e.size).sum(), Ordering::Relaxed);
    let sink = &mut std::io::sink();
    let broken = |name: &str, e: anyhow::Error| {
        if password_error(&e).is_some() || p.cancel.load(Ordering::Relaxed) {
            e
        } else {
            anyhow!("손상된 항목: {name} ({e:#})")
        }
    };
    let (mut files, mut bytes) = (0usize, 0u64);
    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?))?;
            for i in 0..zip.len() {
                p.check()?;
                let (name, encrypted, is_dir) = {
                    let e = zip.by_index_data(i)?;
                    (decode_zip_name(e.name_raw()), e.encrypted(), e.is_dir())
                };
                if is_dir {
                    continue;
                }
                p.set_current(&name);
                let mut f = if encrypted {
                    let pw = password.ok_or(PasswordError::Required)?;
                    zip.by_index_decrypt(i, pw.as_bytes()).map_err(map_zip_err)?
                } else {
                    zip.by_index(i).map_err(map_zip_err)?
                };
                bytes += copy_progress(&mut f, sink, p).map_err(|e| {
                    // 암호가 걸린 항목의 검사값 불일치는 대개 틀린 암호다
                    if encrypted && (e.to_string().contains("Invalid checksum") || e.to_string().contains("authentication")) {
                        PasswordError::Wrong.into()
                    } else {
                        broken(&name, e)
                    }
                })?;
                files += 1;
            }
        }
        Kind::SevenZ => {
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let mut r = sevenz_rust2::ArchiveReader::open(path, pw).map_err(map_7z_err)?;
            let mut err: Option<anyhow::Error> = None;
            let res = r.for_each_entries(|entry, reader| {
                if entry.is_directory {
                    return Ok(true);
                }
                p.set_current(&entry.name);
                match copy_progress(reader, sink, p) {
                    Ok(n) => {
                        bytes += n;
                        files += 1;
                        Ok(true)
                    }
                    Err(e) => {
                        err = Some(broken(&entry.name, e));
                        Ok(false)
                    }
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
            // CRC 불일치는 다음 항목으로 넘어갈 때 라이브러리가 알려 준다
            res.map_err(|e| match map_7z_err(e) {
                e if password_error(&e).is_some() => e,
                e => anyhow!("손상된 압축 파일입니다 ({e:#})"),
            })?;
        }
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst if !holds_tar(path, kind)? => {
            let name = inner_name(path);
            p.set_current(&name);
            bytes += copy_progress(&mut open_stream(path, kind)?, sink, p).map_err(|e| broken(&name, e))?;
            files += 1;
        }
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst => {
            let mut ar = tar::Archive::new(open_stream(path, kind)?);
            for e in ar.entries()? {
                p.check()?;
                let mut e = e.map_err(|e| anyhow!("손상된 압축 파일입니다 ({e})"))?;
                if !e.header().entry_type().is_file() {
                    continue;
                }
                let name = String::from_utf8_lossy(&e.path_bytes()).into_owned();
                p.set_current(&name);
                bytes += copy_progress(&mut e, sink, p).map_err(|e| broken(&name, e))?;
                files += 1;
            }
            // tar 끝 표시 뒤에 있는 압축 흐름의 검사값(gz의 CRC 등)까지 읽는다
            std::io::copy(&mut ar.into_inner(), sink).map_err(|e| anyhow!("손상된 압축 파일입니다 ({e})"))?;
        }
        Kind::Rar => {
            files = rar::test(path, password, p)?;
            bytes = p.done.load(Ordering::Relaxed);
        }
    }
    Ok((files, bytes))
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
    } else if entries.len() == 1 && !entries[0].is_dir {
        return parent; // 파일 하나뿐이면 폴더를 만들지 않는다(같은 이름이 있으면 번호가 붙는다)
    }
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = name.to_lowercase();
    let stem = TAR_SUFFIXES
        .iter()
        .find(|(suf, _)| lower.ends_with(suf))
        .map(|(suf, _)| &name[..name.len() - suf.len()])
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
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst if !holds_tar(path, kind)? => {
            let name = inner_name(path);
            p.set_current(&name);
            if let Some(rel) = safe_rel(&name) {
                stats.bytes += write_out(&dest.join(rel), &mut open_stream(path, kind)?, p, None)?;
                stats.files += 1;
            }
        }
        Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst => {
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

/// 담지 못하고 건너뛴 항목(끊어진 바로 가기, 다른 프로그램이 잠근 파일 등)과 그 까닭.
#[derive(Debug, Clone)]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

/// 압축 결과.
#[derive(Debug)]
pub struct CompressStats {
    /// 만들어진 압축 파일의 크기
    pub size: u64,
    /// 담은 파일 수(폴더 제외)
    pub files: usize,
    /// 담지 못한 항목. 비어 있지 않으면 사용자에게 꼭 알려야 한다.
    pub skipped: Vec<Skipped>,
}

/// 압축하는 동안 모으는 기록: 담은 파일 수와 건너뛴 항목.
#[derive(Default)]
struct Tally {
    files: AtomicUsize,
    skipped: Mutex<Vec<Skipped>>,
}

impl Tally {
    fn stored(&self, n: usize) {
        self.files.fetch_add(n, Ordering::Relaxed);
    }
    fn skip(&self, name: &str, reason: String) {
        if let Ok(mut v) = self.skipped.lock() {
            v.push(Skipped { name: name.to_string(), reason });
        }
    }
    /// 항목 하나를 건너뛴다. 진행률은 남은 만큼을 다 한 것으로 친다(`read`는 이미 센 양).
    fn skip_item(&self, p: &Progress, it: &Item, read: u64, e: &std::io::Error) {
        p.done.fetch_add(it.size.saturating_sub(read), Ordering::Relaxed);
        self.skip(&it.name, io_reason(e));
    }
}

/// 읽기 오류를 사용자가 알아볼 말로.
fn io_reason(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match (e.kind(), e.raw_os_error()) {
        (K::NotFound, _) => "파일이 없음(끊어진 바로 가기이거나 그 사이 지워짐)".into(),
        // Windows: 32 = 다른 프로세스가 사용 중, 33 = 다른 프로세스가 일부를 잠금
        (_, Some(32 | 33)) if cfg!(windows) => "다른 프로그램이 쓰는 중".into(),
        (K::PermissionDenied, _) => "읽을 권한이 없음".into(),
        _ => e.to_string(),
    }
}

/// 이미 쓴 것을 되돌릴 수 없는 곳에서 원본을 읽다가 실패했다는 표시.
/// [`compress`]가 받아서 그 항목만 빼고 처음부터 다시 만든다.
#[derive(Debug)]
struct SourceFailed {
    index: usize,
    reason: String,
}

impl std::fmt::Display for SourceFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "원본을 읽지 못했습니다: {}", self.reason)
    }
}
impl std::error::Error for SourceFailed {}

/// 압축할 원본 파일.
struct Source {
    file: File,
    /// 테스트 전용: 이 위치부터는 읽기가 실패한다(다른 프로그램이 일부를 잠근 파일을 흉내 낸다).
    #[cfg(test)]
    fail_from: Option<u64>,
    #[cfg(test)]
    pos: u64,
}

impl Source {
    fn open(path: &Path) -> std::io::Result<Source> {
        // 테스트에서는 이름이 `__fail_open__`으로 시작하면 열기가, `__fail_from_숫자__`로 시작하면 그 바이트부터 읽기가 실패한다
        #[cfg(test)]
        if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("__fail_open__")) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let file = File::open(path)?;
        #[cfg(test)]
        let source = Source {
            file,
            fail_from: path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("__fail_from_")?.split("__").next()?.parse().ok()),
            pos: 0,
        };
        #[cfg(not(test))]
        let source = Source { file };
        Ok(source)
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        #[cfg(test)]
        {
            if let Some(limit) = self.fail_from {
                if self.pos >= limit {
                    return Err(std::io::Error::other("테스트: 읽기 실패"));
                }
                let room = ((limit - self.pos) as usize).min(buf.len());
                let n = self.file.read(&mut buf[..room])?;
                self.pos += n as u64;
                return Ok(n);
            }
        }
        self.file.read(buf)
    }
}

impl Seek for Source {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let pos = self.file.seek(to)?;
        #[cfg(test)]
        {
            self.pos = pos;
        }
        Ok(pos)
    }
}

/// 원본 복사가 멈춘 까닭: 원본을 읽다가(그 파일만 건너뛸 수 있다) / 결과를 쓰다가·취소(전체를 멈춘다).
enum CopyStop {
    Source(u64, std::io::Error),
    Fatal(anyhow::Error),
}

const COPY_BUF: usize = 256 * 1024;

/// 원본을 읽어 압축 쪽에 쓴다. 읽기 오류와 쓰기 오류를 구분해서 돌려준다.
fn copy_source(r: &mut dyn Read, w: &mut dyn Write, p: &Progress, buf: &mut [u8]) -> std::result::Result<u64, CopyStop> {
    let mut total = 0u64;
    loop {
        p.check().map_err(CopyStop::Fatal)?;
        let n = match r.read(buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CopyStop::Source(total, e)),
        };
        w.write_all(&buf[..n]).map_err(|e| CopyStop::Fatal(e.into()))?;
        total += n as u64;
        p.done.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// 이미 압축된 형식. 다시 압축해도 줄지 않으므로 그대로 담는다(ZIP은 저장, 7Z는 복사 묶음).
const PACKED_EXTS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "gif", "webp", "avif", "heic", "heif", "jxl",
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "3gp",
    "mp3", "aac", "m4a", "ogg", "oga", "opus", "flac", "wma", "ape",
    "zip", "7z", "rar", "gz", "tgz", "bz2", "xz", "zst", "lz4", "lzma", "cab", "egg", "alz",
];
/// 실행 파일일 만한 확장자. 실제로 어떤 CPU용인지는 [`exe_arch`]가 파일 머리를 보고 정한다.
const EXE_EXTS: &[&str] = &["exe", "dll", "sys", "ocx", "scr", "cpl", "drv", "efi", "pyd", "so", "dylib", "node", "mui"];

/// 실행 파일의 기계어 종류. 7Z에서 종류에 맞는 필터를 거치면 점프 주소가 규칙적으로 바뀌어 더 잘 줄어든다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arch {
    X86,
    Arm64,
}

/// 파일 머리(PE·ELF·Mach-O)로 x86/x64인지 ARM64인지 알아낸다. 그 밖의 CPU나 실행 파일이 아닌 것은 `None`.
fn arch_of(head: &[u8]) -> Option<Arch> {
    let u16le = |at: usize| head.get(at..)?.get(..2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32le = |at: usize| head.get(at..)?.get(..4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if head.starts_with(b"MZ") {
        // PE: 0x3C에 적힌 위치에 "PE\0\0"과 기계 종류가 있다
        let pe = head.get(u32le(0x3C)? as usize..)?;
        if !pe.starts_with(b"PE\0\0") {
            return None;
        }
        return match u16::from_le_bytes([*pe.get(4)?, *pe.get(5)?]) {
            0x014C | 0x8664 => Some(Arch::X86),
            0xAA64 | 0xA641 | 0xA64E => Some(Arch::Arm64),
            _ => None,
        };
    }
    if head.starts_with(b"\x7fELF") {
        // ELF: 5번째 바이트가 바이트 순서(1 = 리틀 엔디언), 18번째부터 기계 종류
        let machine = match head.get(5)? {
            1 => u16le(18)?,
            _ => u16le(18)?.swap_bytes(),
        };
        return match machine {
            3 | 62 => Some(Arch::X86),
            183 => Some(Arch::Arm64),
            _ => None,
        };
    }
    // Mach-O(64비트, 리틀 엔디언): 4번째부터 CPU 종류
    match (u32le(0)?, u32le(4)?) {
        (0xFEED_FACF, 0x0100_0007) => Some(Arch::X86),
        (0xFEED_FACF, 0x0100_000C) => Some(Arch::Arm64),
        _ => None,
    }
}

/// 실행 파일이면 그 기계어 종류. 실행 파일일 만한 이름만 열어 본다(파일마다 열어 보면 느리다).
/// Windows 실행 파일은 늘 확장자가 있고, 유닉스 계열은 확장자가 없거나 `libx.so.1`처럼 버전이 붙는다.
fn exe_arch(it: &Item) -> Option<Arch> {
    let ext = fsutil::ext_lower(&it.abs);
    let by_name = EXE_EXTS.contains(&ext.as_str())
        || it.name.rsplit('/').next().is_some_and(|n| n.contains(".so."))
        || (cfg!(unix) && ext.is_empty() && it.size >= 4096);
    if !by_name {
        return None;
    }
    let mut head = [0u8; 4096];
    let mut filled = 0;
    let mut f = File::open(&it.abs).ok()?;
    while filled < head.len() {
        match f.read(&mut head[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled += n,
        }
    }
    arch_of(&head[..filled])
}

/// 확장자로 알 수 없는 큰 파일은 두 군데를 조금 압축해 보고, 1%도 줄지 않으면 저장만 한다.
/// (문서·PDF처럼 조금이라도 줄어드는 것은 압축한다.) 끝나면 읽는 위치를 처음으로 돌려놓는다.
fn sample_incompressible(f: &mut Source, size: u64) -> std::io::Result<bool> {
    const N: usize = 64 * 1024;
    if size < 1 << 20 {
        return Ok(false); // 작은 파일은 그냥 압축해도 금방이다
    }
    let mut buf = vec![0u8; N];
    let mut out = Vec::with_capacity(N + 1024);
    let mut packed = true;
    for pos in [size / 3, size * 2 / 3] {
        f.seek(SeekFrom::Start(pos))?;
        match f.read_exact(&mut buf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                packed = false; // 그 사이 줄어든 파일
                break;
            }
            Err(e) => return Err(e),
        }
        out.clear();
        let mut c = flate2::Compress::new(flate2::Compression::fast(), false);
        if c.compress_vec(&buf, &mut out, flate2::FlushCompress::Finish).is_err() || (c.total_out() as usize) < N * 99 / 100 {
            packed = false;
            break;
        }
    }
    f.seek(SeekFrom::Start(0))?;
    Ok(packed)
}

struct Item {
    abs: PathBuf,
    name: String,
    is_dir: bool,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

/// 소스 목록 → 담을 항목. 폴더는 폴더 이름을 포함해 재귀로 훑는다.
///
/// 바로 가기(심볼릭 링크·정션)는 가리키는 내용을 담는다(Windows 탐색기와 7-Zip의 기본 동작과 같다).
/// 끊어진 바로 가기, 자기 위 폴더를 가리키는 바로 가기, 열어 볼 수 없는 폴더, 일반 파일이 아닌 것(파이프·장치)은
/// 전체를 실패시키지 않고 `skipped`에 적어 두고 넘어간다.
fn collect_items(sources: &[PathBuf], exclude: &Path, skipped: &mut Vec<Skipped>) -> Result<Vec<Item>> {
    // 결과 파일 자신은 담지 않는다. 같은 파일을 다른 표기(./a.zip 과 a.zip)로 만날 수 있어 실제 경로로도 견준다.
    let exclude_real = exclude.canonicalize().ok();
    let is_excluded = |path: &Path| {
        path == exclude || (exclude_real.is_some() && path.file_name() == exclude.file_name() && path.canonicalize().ok() == exclude_real)
    };
    let mut items = vec![];
    for src in sources {
        let base = src.parent().unwrap_or(Path::new(""));
        let name_of = |path: &Path| {
            let rel = path.strip_prefix(base).unwrap_or(path);
            rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
        };
        let meta = std::fs::metadata(src).map_err(|e| anyhow!("{}: {}", src.display(), io_reason(&e)))?;
        if meta.is_dir() {
            for e in walkdir::WalkDir::new(src).follow_links(true).sort_by_file_name() {
                let e = match e {
                    Ok(e) => e,
                    Err(err) => {
                        let name = err.path().map(&name_of).unwrap_or_else(|| src.display().to_string());
                        let reason = match err.io_error() {
                            _ if err.loop_ancestor().is_some() => "자기 위 폴더를 가리키는 바로 가기".to_string(),
                            Some(io) => io_reason(io),
                            None => err.to_string(),
                        };
                        skipped.push(Skipped { name, reason });
                        continue;
                    }
                };
                if is_excluded(e.path()) {
                    continue;
                }
                let name = name_of(e.path());
                let kind = e.file_type();
                if !kind.is_dir() && !kind.is_file() {
                    skipped.push(Skipped { name, reason: "일반 파일이 아님(파이프·장치 등)".into() });
                    continue;
                }
                match e.metadata() {
                    Ok(m) => items.push(Item {
                        abs: e.into_path(),
                        name,
                        is_dir: kind.is_dir(),
                        size: if kind.is_dir() { 0 } else { m.len() },
                        modified: m.modified().ok(),
                    }),
                    Err(err) => skipped.push(Skipped { name, reason: err.io_error().map(io_reason).unwrap_or_else(|| err.to_string()) }),
                }
            }
        } else if meta.is_file() {
            let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
            items.push(Item { abs: src.clone(), name, is_dir: false, size: meta.len(), modified: meta.modified().ok() });
        } else {
            bail!("압축할 수 없는 종류입니다(파이프·장치 등): {}", src.display());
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

/// 압축한다. 읽을 수 없는 파일은 건너뛰고 [`CompressStats::skipped`]로 알려 준다
/// (하나도 담지 못했으면 오류). 결과는 임시 파일에 만든 뒤 한 번에 바꿔치기한다.
pub fn compress(sources: &[PathBuf], out: &Path, opts: &CompressOptions, p: &Progress) -> Result<CompressStats> {
    if !opts.kind.can_write() {
        bail!("{} 형식으로는 압축할 수 없습니다", opts.kind.label());
    }
    let mut early = vec![];
    let mut items = collect_items(sources, out, &mut early)?;
    let tmp = fsutil::tmp_sibling(out);
    let (result, tally) = loop {
        let tally = Tally::default();
        p.total.store(items.iter().map(|i| i.size).sum(), Ordering::Relaxed);
        p.done.store(0, Ordering::Relaxed);
        let result = match opts.kind {
            Kind::Zip => compress_zip(&items, &tmp, opts, p, &tally),
            Kind::SevenZ => compress_7z(&items, &tmp, opts, p, &tally),
            Kind::Tar | Kind::TarGz => compress_tar(&items, &tmp, opts, p, &tally),
            _ => unreachable!("can_write에서 걸러진다"),
        };
        match result.map_err(|e| e.downcast::<SourceFailed>()) {
            // 되돌릴 수 없는 곳에서 읽기가 실패했다: 그 파일만 빼고 처음부터 다시 만든다
            Err(Ok(failed)) => early.push(Skipped { name: items.remove(failed.index).name, reason: failed.reason }),
            Err(Err(e)) => break (Err(e), tally),
            Ok(()) => break (Ok(()), tally),
        }
    };
    let mut skipped = early;
    skipped.extend(tally.skipped.into_inner().unwrap_or_default());
    skipped.sort_by(|a, b| a.name.cmp(&b.name));
    let files = tally.files.load(Ordering::Relaxed);
    let result = result.and_then(|()| match skipped.first() {
        Some(first) if files == 0 => Err(anyhow!("담을 수 있는 파일이 없습니다({}: {})", first.name, first.reason)),
        _ => Ok(()),
    });
    match result {
        Ok(()) => {
            fsutil::replace_file(&tmp, out)?;
            Ok(CompressStats { size: std::fs::metadata(out)?.len(), files, skipped })
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn zip_time(t: std::time::SystemTime) -> Option<zip::DateTime> {
    use chrono::{Datelike, Timelike};
    let t: chrono::DateTime<chrono::Local> = t.into();
    zip::DateTime::from_date_and_time(t.year() as u16, t.month() as u8, t.day() as u8, t.hour() as u8, t.minute() as u8, t.second() as u8).ok()
}

/// 이 크기부터 ZIP64로 적는다. 4GiB 바로 아래 파일도 압축하다 조금 커지거나 그 사이 자랄 수 있어 여유를 둔다.
const ZIP64_FROM: u64 = 0xF000_0000;

/// 항목 하나를 ZIP에 쓴다(본 파일과 병렬 작업용 임시 ZIP이 같이 쓴다).
///
/// 열 수 없는 파일은 항목을 만들기 전에 건너뛴다. 읽다가 실패하면 쓰던 항목을 지우고 `true`를 돌려준다
/// (그 뒤에 남은 찌꺼기는 부른 쪽이 잘라 낸다).
fn zip_write_item<W: Write + Seek>(
    zw: &mut zip::ZipWriter<W>,
    it: &Item,
    opts: &CompressOptions,
    p: &Progress,
    tally: &Tally,
    buf: &mut [u8],
) -> Result<bool> {
    use zip::write::SimpleFileOptions;
    p.check()?;
    let mut o = SimpleFileOptions::default().large_file(it.size >= ZIP64_FROM);
    if let Some(t) = it.modified.and_then(zip_time) {
        o = o.last_modified_time(t);
    }
    if it.is_dir {
        zw.add_directory(format!("{}/", it.name), o.compression_method(zip::CompressionMethod::Stored))?;
        return Ok(false);
    }
    p.set_current(&it.name);
    let opened = Source::open(&it.abs).and_then(|mut src| {
        let stores = opts.level == 0 || PACKED_EXTS.contains(&fsutil::ext_lower(&it.abs).as_str()) || sample_incompressible(&mut src, it.size)?;
        Ok((src, stores))
    });
    let (mut src, stores) = match opened {
        Ok(x) => x,
        Err(e) => {
            tally.skip_item(p, it, 0, &e);
            return Ok(false);
        }
    };
    o = if stores {
        o.compression_method(zip::CompressionMethod::Stored)
    } else {
        o.compression_method(zip::CompressionMethod::Deflated).compression_level(Some(opts.level.clamp(1, 9) as i64))
    };
    match opts.password.as_deref().filter(|s| !s.is_empty()) {
        Some(pw) => zw.start_file(&it.name, o.with_aes_encryption(zip::AesMode::Aes256, pw))?,
        None => zw.start_file(&it.name, o)?,
    }
    match copy_source(&mut src, zw, p, buf) {
        Ok(_) => {
            tally.stored(1);
            Ok(false)
        }
        Err(CopyStop::Source(read, e)) => {
            zw.abort_file()?;
            tally.skip_item(p, it, read, &e);
            Ok(true)
        }
        Err(CopyStop::Fatal(e)) => Err(e),
    }
}

/// 메모리에 만드는 작은 ZIP. 쓰던 항목을 지운 뒤 남은 찌꺼기를 잘라 낼 수 있게 바깥에서도 손잡이를 하나 쥔다.
#[derive(Clone, Default)]
struct MemZip(std::rc::Rc<std::cell::RefCell<std::io::Cursor<Vec<u8>>>>);

impl MemZip {
    fn cut_here(&self) {
        let mut c = self.0.borrow_mut();
        let pos = c.position() as usize;
        c.get_mut().truncate(pos);
    }
    fn into_bytes(self) -> Vec<u8> {
        std::mem::take(self.0.borrow_mut().get_mut())
    }
}

impl Write for MemZip {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Seek for MemZip {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.0.borrow_mut().seek(to)
    }
}

/// ZIP은 파일마다 따로 압축되므로 여러 코어로 나눠 압축한 뒤 원래 순서대로 이어 붙인다.
/// 큰 파일은 메모리에 올리지 않고 바로 쓴다. 한 번에 메모리에 올리는 양은 남은 메모리에 맞춘다.
fn compress_zip(items: &[Item], tmp: &Path, opts: &CompressOptions, p: &Progress, tally: &Tally) -> Result<()> {
    use rayon::prelude::*;
    let file = File::create(tmp)?;
    // 읽다가 실패한 파일의 찌꺼기를 잘라 내려고 같은 파일을 가리키는 손잡이를 하나 더 둔다(쓰는 위치를 함께 쓴다)
    let cutter = file.try_clone()?;
    let mut zw = zip::ZipWriter::new(std::io::BufWriter::with_capacity(1 << 20, file));
    let mut buf = vec![0u8; COPY_BUF];
    let mut direct = |zw: &mut zip::ZipWriter<std::io::BufWriter<File>>, it: &Item| -> Result<()> {
        if zip_write_item(zw, it, opts, p, tally, &mut buf)? {
            let pos = (&cutter).stream_position()?;
            cutter.set_len(pos)?;
        }
        Ok(())
    };
    let threads = suite_core::sys::cpu_count();
    let batch_limit = (suite_core::sys::memory_budget() / 8).clamp(32 << 20, 256 << 20);
    let big = batch_limit / 4;
    let mut i = 0;
    while i < items.len() {
        let start = i;
        let mut bytes = 0u64;
        while i < items.len() && items[i].size <= big && bytes < batch_limit {
            bytes += items[i].size;
            i += 1;
        }
        let batch = &items[start..i];
        if threads < 2 || opts.level == 0 || batch.len() < 4 || bytes < 1 << 20 {
            for it in batch {
                direct(&mut zw, it)?;
            }
        } else {
            // 순서를 지키며 바이트 수가 비슷한 조각으로 나눈다(코어당 4조각이면 큰 파일이 섞여도 고르게 돈다).
            let target = (bytes / (threads as u64 * 4)).max(256 << 10);
            let mut parts: Vec<&[Item]> = vec![];
            let (mut from, mut acc) = (0, 0u64);
            for (k, it) in batch.iter().enumerate() {
                acc += it.size;
                if acc >= target {
                    parts.push(&batch[from..=k]);
                    from = k + 1;
                    acc = 0;
                }
            }
            if from < batch.len() {
                parts.push(&batch[from..]);
            }
            let minis: Vec<Result<Vec<u8>>> = parts
                .par_iter()
                .map(|part| {
                    let mut buf = vec![0u8; COPY_BUF];
                    let mem = MemZip::default();
                    let mut mz = zip::ZipWriter::new(mem.clone());
                    for it in part.iter() {
                        if zip_write_item(&mut mz, it, opts, p, tally, &mut buf)? {
                            mem.cut_here();
                        }
                    }
                    drop(mz.finish()?);
                    Ok(mem.into_bytes())
                })
                .collect();
            for m in minis {
                let m = m?;
                // 담을 것이 하나도 없던 조각(모두 건너뜀)은 붙일 것이 없다
                let mini = zip::ZipArchive::new(std::io::Cursor::new(m))?;
                if !mini.is_empty() {
                    zw.merge_archive(mini)?;
                }
            }
        }
        if i < items.len() && items[i].size > big {
            direct(&mut zw, &items[i])?;
            i += 1;
        }
    }
    p.check()?;
    zw.finish()?.flush()?;
    Ok(())
}

/// 7Z 묶음에 넣을 때 처음 읽는 순간에 파일을 연다(수천 개를 한꺼번에 열어 두지 않는다).
/// 원본을 열거나 읽다가 실패하면 `failed`에 몇 번째 파일인지와 까닭을 남기고 오류를 돌려준다.
struct LazyFile<'a> {
    it: &'a Item,
    slot: usize,
    file: Option<BufReader<Source>>,
    done: bool,
    p: &'a Progress,
    failed: &'a Mutex<Option<(usize, String)>>,
}

impl Read for LazyFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.p.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("사용자가 취소했습니다"));
        }
        let read = (|| loop {
            if self.file.is_none() {
                self.p.set_current(&self.it.name);
                self.file = Some(BufReader::with_capacity(128 << 10, Source::open(&self.it.abs)?));
            }
            match self.file.as_mut().unwrap().read(buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                other => return other,
            }
        })();
        match read {
            Ok(n) => {
                if n == 0 {
                    self.done = true;
                    self.file = None;
                }
                self.p.done.fetch_add(n as u64, Ordering::Relaxed);
                Ok(n)
            }
            Err(e) => {
                if let Ok(mut slot) = self.failed.lock() {
                    *slot = Some((self.slot, io_reason(&e)));
                }
                Err(e)
            }
        }
    }
}

/// 7Z 단계별 LZMA2 설정.
struct LzmaLevel {
    /// 탐색 방식. 0~3은 해시 사슬(빠름), 4부터는 이진 트리(느리지만 잘 줄인다)
    preset: u32,
    /// 사전 크기. 클수록 멀리 떨어진 비슷한 자료까지 찾지만 메모리를 사전의 8~12배쯤 쓴다
    dict: u64,
    /// 코어를 다 쓰려고 조각을 더 잘게 나눌 때의 아래 한계(사전의 몇 배). 4면 더 나누지 않는다.
    /// 조각마다 한 스레드가 맡으므로 잘게 나눌수록 빠르지만, 조각끼리는 서로 참조하지 못해
    /// 비슷한 큰 파일이 여럿이면 결과가 커진다
    min_chunk: u64,
    /// 이 길이만큼 겹치면 더 찾지 않고 받아들인다. 0이면 프리셋 기본값
    nice: u32,
}

/// 조각의 위 한계(사전의 몇 배). 7-Zip과 같다.
const MAX_CHUNK: u64 = 4;
/// 사본 묶음의 조각 위 한계. 조각 경계에 걸친 사본 한 벌은 겹침을 찾지 못하므로 조각을 크게 잡아 경계를 줄인다
/// (사본 묶음의 사전은 파일 하나 크기라서 조각을 키워도 메모리가 많이 들지 않는다).
const TWIN_CHUNK: u64 = 16;

/// 단계 → 설정. 6(보통)은 7-Zip의 "보통"(사전 16MB), 8은 "최고"(64MB)와 같고 9는 거기서 탐색만 더 깊게 한다.
///
/// 재 보고 정한 값이다.
/// - 빠른 단계도 사전은 16MB로 둔다. 사전을 줄여도 시간은 거의 줄지 않는데 비슷한 큰 파일이 여럿이면 결과가 두 배가 된다.
/// - 해시 사슬을 깊게 뒤지는 프리셋 3은 뺐다. 프리셋 2보다 1.5배 느리면서 1%밖에 못 줄인다.
/// - 1~2단계는 조각을 잘게 나눠 코어를 다 쓴다. 3단계부터는 조각 수를 가장 적게 잡아 압축률을 지킨다
///   (실행 파일 5개 54MB, 프리셋 0: 조각 16MB 15.8MB/2.0초, 32MB 12.2MB/2.8초, 한 조각 9.4MB/4.2초).
fn lzma_level(level: u8) -> LzmaLevel {
    const MB: u64 = 1 << 20;
    let (preset, dict, min_chunk, nice) = match level {
        0 | 1 => (0, 16 * MB, 1, 0),
        2 => (0, 16 * MB, 2, 0),
        3 => (1, 16 * MB, MAX_CHUNK, 0),
        4 => (2, 16 * MB, MAX_CHUNK, 0),
        5 => (4, 16 * MB, MAX_CHUNK, 0),
        6 => (5, 16 * MB, MAX_CHUNK, 0),
        7 => (6, 32 * MB, MAX_CHUNK, 0),
        8 => (6, 64 * MB, MAX_CHUNK, 0),
        _ => (6, 64 * MB, MAX_CHUNK, 273),
    };
    LzmaLevel { preset, dict, min_chunk, nice }
}

/// 스레드 하나(조각 하나)가 쓰는 메모리 어림값: 이진 트리(프리셋 4 이상)는 사전의 약 11.5배,
/// 해시 사슬은 약 7.5배, 여기에 조각의 입력·출력 버퍼.
fn lzma_thread_memory(preset: u32, dict: u64, chunk: u64) -> u64 {
    dict * if preset >= 4 { 23 } else { 15 } / 2 + chunk * 2
}

/// 메모리가 허락하는 스레드 수(코어 수 이하, 1 이상).
fn lzma_threads(preset: u32, dict: u64, chunk: u64) -> u64 {
    let cpus = suite_core::sys::cpu_count() as u64;
    cpus.min(suite_core::sys::memory_budget() / lzma_thread_memory(preset, dict, chunk)).max(1)
}

/// 묶음 하나의 크기 한계. 묶음이 사전보다 훨씬 커도 더 줄지는 않고, 묶음을 나눠 두면 파일 하나만 꺼낼 때
/// 앞부분을 덜 풀어도 된다. 다만 조각 수가 쓸 수 있는 스레드 수보다 적으면 코어가 놀기 때문에
/// 코어가 많은 컴퓨터에서는 그만큼 크게 잡는다.
fn block_limit(preset: u32, dict: u64, max_chunk: u64) -> u64 {
    let threads = lzma_threads(preset, dict, dict * max_chunk).max(4);
    (dict * max_chunk * threads).clamp(64 << 20, MAX_BLOCK)
}

/// 묶음 크기의 위 한계. 묶음 안의 파일 하나를 꺼내려면 묶음 처음부터 풀어야 하므로 끝없이 키우지 않는다.
const MAX_BLOCK: u64 = 4 << 30;

/// 묶음을 몇 조각으로 나눌지 정한다. 조각 수는 되도록 적게(조각의 위 한계 = 사전의 `max_chunk`배) 잡되 크기를 고르게 나눈다.
/// 고르게 나누지 않으면 66MB 묶음이 64MB + 2MB가 되어 사실상 스레드 하나로 돈다.
/// 코어가 남으면 그만큼 더 잘게(아래 한계 = 사전의 `min_chunk`배까지) 나눈다.
fn chunk_size(block_bytes: u64, dict: u64, min_chunk: u64, max_chunk: u64) -> u64 {
    let cpus = suite_core::sys::cpu_count() as u64;
    let fewest = block_bytes.div_ceil(dict * max_chunk);
    let faster = cpus.min(block_bytes / (dict * min_chunk));
    block_bytes.div_ceil(fewest.max(faster).max(1)).max(dict)
}

/// LZMA2 인코더 설정을 만든다: 스레드 수는 코어 수, 남은 메모리, 조각 수 가운데 가장 작은 것.
fn lzma2_config(preset: u32, dict: u64, chunk: u64, nice: u32, block_bytes: u64) -> sevenz_rust2::EncoderConfiguration {
    use sevenz_rust2::encoder_options::Lzma2Options;
    let threads = lzma_threads(preset, dict, chunk).min(block_bytes.div_ceil(chunk));
    let mut o = if threads > 1 { Lzma2Options::from_level_mt(preset, threads as u32, chunk) } else { Lzma2Options::from_level(preset) };
    o.set_dictionary_size(dict as u32);
    if nice > 0 {
        o.set_nice_len(nice);
    }
    o.into()
}

/// 묶음 하나에 쓸 LZMA2 설정. 사전은 자료보다 크게 잡지 않는다.
fn lzma2_for(level: u8, block_bytes: u64) -> sevenz_rust2::EncoderConfiguration {
    let lv = lzma_level(level);
    let dict = lv.dict.min(block_bytes.next_power_of_two()).max(1 << 20);
    lzma2_config(lv.preset, dict, chunk_size(block_bytes, dict, lv.min_chunk, MAX_CHUNK), lv.nice, block_bytes)
}

/// 사본 묶음에 쓸 사전의 한계. 사전이 파일 하나를 덮어야 사본이 통째로 겹치는데, 사전이 크면 메모리도 그만큼 든다.
fn twin_dict_limit() -> u64 {
    let limit = (suite_core::sys::memory_budget() / 12).clamp(8 << 20, 128 << 20);
    1 << limit.ilog2()
}

/// 사본 묶음용 LZMA2 설정. 사본은 앞의 것과 맞닿게 늘어놓으므로 사전이 가장 큰 파일 하나만 덮으면 된다
/// (사전이 작을수록 빠르다: 줄지 않는 자료에서는 탐색 표가 캐시에 들어가느냐가 속도를 정한다).
/// 어차피 줄지 않는 자료라 탐색은 가장 얕게 한다(겹치는 사본만 찾으면 된다).
fn lzma2_for_twins(block_bytes: u64, largest: u64) -> sevenz_rust2::EncoderConfiguration {
    let dict = twin_dict(largest);
    let cpus = suite_core::sys::cpu_count() as u64;
    // 조각은 크게 잡을수록 경계에 걸려 겹침을 놓치는 사본이 줄지만 스레드마다 조각 두 개만큼 메모리를 쓴다.
    // 메모리 때문에 스레드 수가 줄어든다면 조각을 줄인다.
    let chunk = [TWIN_CHUNK, TWIN_CHUNK / 2, MAX_CHUNK]
        .into_iter()
        .map(|most| chunk_size(block_bytes, dict, MAX_CHUNK, most))
        .find(|&chunk| lzma_threads(0, dict, chunk) >= cpus.min(block_bytes.div_ceil(chunk)))
        .unwrap_or_else(|| chunk_size(block_bytes, dict, MAX_CHUNK, MAX_CHUNK));
    lzma2_config(0, dict, chunk, 0, block_bytes)
}

/// 가장 큰 사본 하나(와 달라진 머리말만큼의 여유)를 덮는 사전 크기.
fn twin_dict(largest: u64) -> u64 {
    (largest + (64 << 10)).next_power_of_two().clamp(1 << 20, twin_dict_limit())
}

/// 파일 끝부분의 지문. 내용이 똑같은 사본은 물론이고 머리말(꼬리표·압축한 시각)만 고친 사본도 끝부분은 같다.
/// 이미 압축된 파일 가운데 이런 짝이 있는 것만 골라 LZMA2로 묶는 데 쓴다.
///
/// 작은 파일은 뒤쪽 절반을 통째로, 큰 파일은 맨 끝 4KB와 끝에서 64KB 앞의 4KB를 본다(큰 파일을 다 읽으면
/// 압축을 한 번 더 하는 셈이 된다). 맨 끝만 보면 기기가 파일마다 똑같이 붙이는 꼬리 정보에 속아 서로 다른 파일을
/// 사본으로 잘못 보고, 줄지도 않는 자료를 느린 길로 보내게 된다.
fn tail_key(it: &Item) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    const SAMPLE: u64 = 4096;
    const BACK: u64 = 64 << 10;
    if it.size < 64 {
        return None;
    }
    let small = it.size < 4 * (BACK + SAMPLE);
    let len = if small { it.size / 2 } else { SAMPLE };
    let mut f = File::open(&it.abs).ok()?;
    let mut part = vec![0u8; len as usize];
    f.seek(SeekFrom::End(-(len as i64))).ok()?;
    f.read_exact(&mut part).ok()?;
    if part.iter().all(|&b| b == part[0]) {
        return None; // 빈칸으로 채운 끝은 지문이 못 된다
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    part.hash(&mut h);
    if !small {
        f.seek(SeekFrom::End(-((BACK + SAMPLE) as i64))).ok()?;
        f.read_exact(&mut part).ok()?;
        part.hash(&mut h);
    }
    Some(h.finish())
}

/// 이미 압축된 파일들 가운데 사본끼리 짝을 지어 준다. 돌려주는 값은 파일마다의 짝 번호(0 = 짝 없음).
///
/// 크기가 똑같은 파일끼리만 끝부분 지문을 견준다. 그래서 사본이 없는 보통 폴더에서는 디스크를 거의 읽지 않는다
/// (하드디스크에서는 파일마다 끝을 한 번 더 읽는 것만으로도 압축 시간이 눈에 띄게 는다).
/// 사전으로 덮을 수 없을 만큼 큰 파일은 사본이어도 그냥 복사한다.
fn find_twins(packed: &[&Item]) -> Vec<u64> {
    use rayon::prelude::*;
    let limit = twin_dict_limit();
    let mut by_size = std::collections::HashMap::<u64, Vec<usize>>::new();
    for (i, it) in packed.iter().enumerate() {
        if it.size <= limit {
            by_size.entry(it.size).or_default().push(i);
        }
    }
    let same_size: Vec<usize> = by_size.into_values().filter(|v| v.len() > 1).flatten().collect();
    let mut keyed: Vec<(u64, u64, usize)> = same_size.par_iter().filter_map(|&i| Some((packed[i].size, tail_key(packed[i])?, i))).collect();
    keyed.sort_unstable(); // 크기 → 지문 → 차례. 번호가 실행할 때마다 달라지지 않는다
    let mut twin = vec![0u64; packed.len()];
    let mut next = 0;
    for set in keyed.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
        if set.len() > 1 {
            next += 1;
            set.iter().for_each(|&(_, _, i)| twin[i] = next);
        }
    }
    twin
}

/// 7Z: 비슷한 파일끼리 한 묶음(솔리드)으로 압축한다. 파일마다 따로 압축하는 것보다 훨씬 작아진다.
/// - 이미 압축된 형식은 복사만 하는 묶음으로(시간을 아낀다). 다만 그 가운데 사본이 있는 것은
///   LZMA2 묶음에 나란히 넣어 한 번만 담기게 한다
/// - 실행 파일은 CPU 종류에 맞는 필터(x86/x64는 BCJ, ARM64는 ARM64) + LZMA2 묶음으로
/// - 나머지는 확장자·경로 순으로 정렬해 LZMA2 묶음으로
///
/// 묶음을 압축하다가 원본 하나를 읽지 못하면 그 묶음만 그 파일을 빼고 다시 만든다.
fn compress_7z(items: &[Item], tmp: &Path, opts: &CompressOptions, p: &Progress, tally: &Tally) -> Result<()> {
    use sevenz_rust2::{encoder_options::AesEncoderOptions, ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password, SourceReader};
    let write_err = |e: sevenz_rust2::Error| anyhow!("7Z 쓰기 실패: {}", describe_7z(&e));
    // 읽기도 되게 연다: 묶음을 다시 만든 경우 끝에서 머리말을 되읽어 찌꺼기를 잘라 낸다
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(tmp)?;
    let mut w = ArchiveWriter::new(std::io::BufWriter::with_capacity(1 << 20, file)).map_err(write_err)?;
    let password = opts.password.as_deref().filter(|s| !s.is_empty());
    if password.is_some() {
        w.set_encrypt_header(true);
    }
    let with_aes = |mut methods: Vec<EncoderConfiguration>| {
        if let Some(pw) = password {
            methods.insert(0, AesEncoderOptions::new(Password::from(pw)).into()); // 맨 바깥(마지막에 적용)
        }
        methods
    };

    #[derive(Clone, Copy, PartialEq)]
    enum Group {
        Copy,
        Twins,
        Plain,
        Exe(Arch),
    }
    // (항목, 사본 짝 번호). 짝 번호는 사본 묶음에서만 쓰고 나머지는 0이다.
    let mut packed: Vec<&Item> = vec![];
    type Batch<'a> = Vec<(&'a Item, u64)>;
    let (mut plain, mut x86, mut arm64): (Batch, Batch, Batch) = (vec![], vec![], vec![]);
    for it in items {
        p.check()?;
        if it.is_dir || it.size == 0 {
            // 폴더와 빈 파일은 자료 없이 이름만
            w.push_archive_entry::<&[u8]>(ArchiveEntry::from_path(&it.abs, it.name.clone()), None).map_err(write_err)?;
            tally.stored(usize::from(!it.is_dir));
        } else if opts.level == 0 || PACKED_EXTS.contains(&fsutil::ext_lower(&it.abs).as_str()) {
            packed.push(it);
        } else {
            match exe_arch(it) {
                None => plain.push((it, 0)),
                Some(Arch::X86) => x86.push((it, 0)),
                Some(Arch::Arm64) => arm64.push((it, 0)),
            }
        }
    }

    // 이미 압축된 파일 가운데 사본이 있는 것은 사본 묶음으로, 나머지는 복사 묶음으로("저장만"이면 모두 복사)
    let (mut copy, mut twins): (Batch, Batch) = (vec![], vec![]);
    let twin_of = if opts.level == 0 { vec![0; packed.len()] } else { find_twins(&packed) };
    for (it, twin) in packed.into_iter().zip(twin_of) {
        if twin == 0 { copy.push((it, 0)) } else { twins.push((it, twin)) }
    }
    p.check()?;

    let level = lzma_level(opts.level);
    // 읽지 못하는 파일을 한 번 만난 뒤로는 묶음을 압축하기 전에 미리 열어 본다(같은 폴더에 더 있기 쉽고,
    // 묶음을 압축하다 만나면 그 묶음을 처음부터 다시 해야 한다). 평소에는 파일을 두 번 여는 값을 치르지 않는다.
    let mut precheck = false;
    let mut redone = false;
    let groups = [(Group::Copy, copy), (Group::Twins, twins), (Group::Plain, plain), (Group::Exe(Arch::X86), x86), (Group::Exe(Arch::Arm64), arm64)];
    for (group, mut files) in groups {
        match group {
            Group::Copy => {}
            // 사본끼리 맞닿게: 짝 번호 → 크기 → 이름
            Group::Twins => files.sort_by(|a, b| (a.1, a.0.size, &a.0.name).cmp(&(b.1, b.0.size, &b.0.name))),
            _ => files.sort_by_cached_key(|(it, _)| (fsutil::ext_lower(&it.abs), it.name.clone())),
        }
        let mut i = 0;
        while i < files.len() {
            let start = i;
            // 사본 묶음은 크기순이다. 사전 크기(가장 큰 파일을 덮는 2의 거듭제곱)가 같은 것끼리만 한 묶음에 담아
            // 작은 파일들이 큰 파일 때문에 큰 사전(느리다)을 쓰지 않게 한다. 한 벌은 크기가 같으니 갈라지지 않는다.
            let twin_dict_here = twin_dict(files[start].0.size);
            let limit = match group {
                Group::Twins => block_limit(0, twin_dict_here, TWIN_CHUNK),
                _ => block_limit(level.preset, level.dict, MAX_CHUNK),
            };
            let mut bytes = 0u64;
            // 한계에 닿을 때까지 담는다(마지막 파일만큼은 넘어도 된다: 한계 바로 앞에서 끊으면 123MB + 143MB처럼
            // 조각 수가 모자란 묶음 둘이 되어 코어가 논다). 사본 한 벌은 묶음 경계로 갈라놓지 않는다
            // (같은 파일이 수천 개라 한 벌이 묶음 한계를 넘는 경우만 빼고).
            while i < files.len() && (bytes < limit || (bytes < MAX_BLOCK && files[i].1 != 0 && files[i].1 == files[i - 1].1)) {
                if group == Group::Twins && twin_dict(files[i].0.size) != twin_dict_here {
                    break;
                }
                bytes += files[i].0.size;
                i += 1;
            }
            let mut block: Vec<&Item> = files[start..i].iter().map(|(it, _)| *it).collect();
            loop {
                if precheck {
                    block.retain(|it| match Source::open(&it.abs) {
                        Ok(_) => true,
                        Err(e) => {
                            tally.skip_item(p, it, 0, &e);
                            false
                        }
                    });
                }
                if block.is_empty() {
                    break;
                }
                let bytes = block.iter().map(|it| it.size).sum();
                let largest = block.iter().map(|it| it.size).max().unwrap_or(0);
                w.set_content_methods(with_aes(match group {
                    Group::Copy => vec![EncoderMethod::COPY.into()],
                    Group::Twins => vec![lzma2_for_twins(bytes, largest)],
                    Group::Plain => vec![lzma2_for(opts.level, bytes)],
                    Group::Exe(Arch::X86) => vec![lzma2_for(opts.level, bytes), EncoderMethod::BCJ_X86_FILTER.into()],
                    Group::Exe(Arch::Arm64) => vec![lzma2_for(opts.level, bytes), EncoderMethod::BCJ_ARM64_FILTER.into()],
                }));
                let failed = Mutex::new(None);
                let before = p.done.load(Ordering::Relaxed);
                let entries: Vec<ArchiveEntry> = block.iter().map(|it| ArchiveEntry::from_path(&it.abs, it.name.clone())).collect();
                let readers: Vec<SourceReader<LazyFile>> = block
                    .iter()
                    .enumerate()
                    .map(|(slot, it)| SourceReader::new(LazyFile { it, slot, file: None, done: false, p, failed: &failed }))
                    .collect();
                let Err(e) = w.push_archive_entries(entries, readers) else {
                    tally.stored(block.len());
                    break;
                };
                p.check()?;
                let Some((slot, reason)) = failed.into_inner().ok().flatten() else {
                    return Err(write_err(e)); // 원본 탓이 아니다(디스크가 가득 참 등)
                };
                // 라이브러리가 쓰던 묶음을 되감아 두었다. 읽지 못한 파일만 빼고 이 묶음을 다시 만든다.
                let bad = block.remove(slot);
                p.done.store(before + bad.size, Ordering::Relaxed);
                tally.skip(&bad.name, reason);
                precheck = true;
                redone = true;
            }
        }
    }
    p.check()?;
    let mut out = w.finish()?;
    out.flush()?;
    if redone {
        // 다시 만든 묶음이 처음보다 짧으면 끝에 찌꺼기가 남는다. 머리말에 적힌 실제 끝에서 잘라 낸다.
        let mut file = out.into_inner().map_err(|e| anyhow!("7Z 쓰기 실패: {}", e.error()))?;
        let mut head = [0u8; 32];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut head)?;
        let at = |i: usize| u64::from_le_bytes(head[i..i + 8].try_into().unwrap());
        let end = 32 + at(12) + at(20); // 시작 머리말 32바이트 + 끝 머리말의 위치 + 길이
        if end < file.metadata()?.len() {
            file.set_len(end)?;
        }
    }
    Ok(())
}

/// TAR 항목의 자료. 머리말에 적은 크기까지만 읽고, 원본 읽기 오류는 따로 적어 둔다(쓰기 오류와 구분하려고).
struct TarSource<'a> {
    inner: std::io::Take<BufReader<Source>>,
    p: &'a Progress,
    got: u64,
    failed: Option<std::io::Error>,
}

impl Read for TarSource<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.p.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("사용자가 취소했습니다"));
        }
        match self.inner.read(buf) {
            Ok(n) => {
                self.got += n as u64;
                self.p.done.fetch_add(n as u64, Ordering::Relaxed);
                Ok(n)
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Err(e),
            Err(e) => {
                self.failed = Some(std::io::Error::new(e.kind(), e.to_string()));
                Err(e)
            }
        }
    }
}

fn compress_tar(items: &[Item], tmp: &Path, opts: &CompressOptions, p: &Progress, tally: &Tally) -> Result<()> {
    let file = std::io::BufWriter::new(File::create(tmp)?);
    let writer: Box<dyn Write> = if opts.kind == Kind::TarGz {
        Box::new(flate2::write::GzEncoder::new(file, flate2::Compression::new(opts.level.clamp(1, 9) as u32)))
    } else {
        Box::new(file)
    };
    let mut b = tar::Builder::new(writer);
    for (index, it) in items.iter().enumerate() {
        p.check()?;
        p.set_current(&it.name);
        // 머리말을 쓰기 전에 먼저 연다: 열 수 없는 것은 흔적 없이 건너뛴다
        let mut h = tar::Header::new_gnu();
        if it.is_dir {
            match std::fs::metadata(&it.abs) {
                Ok(meta) => {
                    h.set_metadata(&meta);
                    b.append_data(&mut h, &it.name, std::io::empty())?;
                }
                Err(e) => tally.skip_item(p, it, 0, &e),
            }
            continue;
        }
        let opened = Source::open(&it.abs).and_then(|src| {
            let meta = src.file.metadata()?;
            Ok((src, meta))
        });
        let (src, meta) = match opened {
            Ok(x) => x,
            Err(e) => {
                tally.skip_item(p, it, 0, &e);
                continue;
            }
        };
        h.set_metadata(&meta);
        // TAR는 머리말에 적은 크기만큼 정확히 담아야 한다. 그 사이 파일이 자랐으면 적어 둔 크기까지만 담고,
        // 읽다가 실패하거나 줄어들었으면 이미 쓴 것을 되돌릴 수 없으므로 그 파일을 빼고 처음부터 다시 만든다.
        let size = meta.len();
        let mut data = TarSource { inner: BufReader::with_capacity(256 << 10, src).take(size), p, got: 0, failed: None };
        let wrote = b.append_data(&mut h, &it.name, &mut data);
        p.check()?;
        if let Some(e) = data.failed {
            return Err(SourceFailed { index, reason: io_reason(&e) }.into());
        }
        wrote?;
        if data.got < size {
            return Err(SourceFailed { index, reason: "압축하는 동안 파일이 줄어듦".into() }.into());
        }
        tally.stored(1);
    }
    b.into_inner()?.flush()?;
    Ok(())
}

// ───────────────────────────── RAR ─────────────────────────────

#[cfg(feature = "rar")]
mod rar {
    use super::*;
    use unrar::error::Code;

    pub(super) fn map(e: unrar::error::UnrarError) -> anyhow::Error {
        match e.code {
            Code::MissingPassword => PasswordError::Required.into(),
            Code::BadPassword => PasswordError::Wrong.into(),
            _ => anyhow!("RAR 오류: {e}"),
        }
    }

    pub(super) fn open<'a>(path: &'a Path, pw: &'a Option<Vec<u8>>) -> unrar::Archive<'a> {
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

    pub fn read_entry(path: &Path, name: &str, password: Option<&str>, limit: u64) -> Result<Vec<u8>> {
        let pw = password.map(|s| s.as_bytes().to_vec());
        let mut ar = open(path, &pw).open_for_processing().map_err(map)?;
        while let Some(h) = ar.read_header().map_err(map)? {
            if h.entry().filename.to_string_lossy().replace('\\', "/") == name {
                if h.entry().unpacked_size > limit {
                    bail!("미리보기 크기 제한 초과");
                }
                return Ok(h.read().map_err(map)?.0);
            }
            ar = h.skip().map_err(map)?;
        }
        bail!("항목을 찾을 수 없음")
    }

    /// 항목 하나를 `out` 파일로 바로 푼다(메모리에 올리지 않는다).
    pub fn extract_entry(path: &Path, name: &str, password: Option<&str>, out: &Path, p: &Progress) -> Result<u64> {
        let pw = password.map(|s| s.as_bytes().to_vec());
        let mut ar = open(path, &pw).open_for_processing().map_err(map)?;
        while let Some(h) = ar.read_header().map_err(map)? {
            p.check()?;
            if h.entry().filename.to_string_lossy().replace('\\', "/") == name {
                let size = h.entry().unpacked_size;
                p.total.store(size, Ordering::Relaxed);
                h.extract_to(out).map_err(map)?;
                p.done.store(size, Ordering::Relaxed);
                return Ok(size);
            }
            ar = h.skip().map_err(map)?;
        }
        bail!("항목을 찾을 수 없음")
    }

    /// 풀지 않고 CRC만 확인한다.
    pub fn test(path: &Path, password: Option<&str>, p: &Progress) -> Result<usize> {
        let pw = password.map(|s| s.as_bytes().to_vec());
        let mut ar = open(path, &pw).open_for_processing().map_err(map)?;
        let mut n = 0;
        while let Some(h) = ar.read_header().map_err(map)? {
            p.check()?;
            let name = h.entry().filename.to_string_lossy().replace('\\', "/");
            let (size, is_dir) = (h.entry().unpacked_size, h.entry().is_directory());
            p.set_current(&name);
            ar = h.test().map_err(|e| match map(e) {
                e if password_error(&e).is_some() => e,
                e => anyhow!("손상된 항목: {name} ({e:#})"),
            })?;
            if !is_dir {
                p.done.fetch_add(size, Ordering::Relaxed);
                n += 1;
            }
        }
        Ok(n)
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
    pub fn read_entry(_: &Path, _: &str, _: Option<&str>, _: u64) -> Result<Vec<u8>> { bail!("이 빌드는 RAR을 지원하지 않습니다") }
    pub fn extract_entry(_: &Path, _: &str, _: Option<&str>, _: &Path, _: &Progress) -> Result<u64> { bail!("이 빌드는 RAR을 지원하지 않습니다") }
    pub fn extract(_: &Path, _: &Path, _: Option<&str>, _: &Progress) -> Result<usize> { bail!("이 빌드는 RAR을 지원하지 않습니다") }
    pub fn test(_: &Path, _: Option<&str>, _: &Progress) -> Result<usize> { bail!("이 빌드는 RAR을 지원하지 않습니다") }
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

    /// 기계 종류만 채운 최소 PE 머리말.
    fn pe_head(machine: u16) -> Vec<u8> {
        let mut h = vec![0u8; 0x100];
        h[..2].copy_from_slice(b"MZ");
        h[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        h[0x80..0x84].copy_from_slice(b"PE\0\0");
        h[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
        h
    }

    fn elf_head(machine: u16, big_endian: bool) -> Vec<u8> {
        let mut h = vec![0u8; 64];
        h[..4].copy_from_slice(b"\x7fELF");
        h[4] = 2;
        h[5] = if big_endian { 2 } else { 1 };
        h[18..20].copy_from_slice(&if big_endian { machine.to_be_bytes() } else { machine.to_le_bytes() });
        h
    }

    #[test]
    fn executable_kinds() {
        assert_eq!(arch_of(&pe_head(0x8664)), Some(Arch::X86));
        assert_eq!(arch_of(&pe_head(0x014C)), Some(Arch::X86));
        assert_eq!(arch_of(&pe_head(0xAA64)), Some(Arch::Arm64));
        assert_eq!(arch_of(&pe_head(0x01C4)), None, "32비트 ARM은 맞는 필터가 따로다");
        assert_eq!(arch_of(&elf_head(62, false)), Some(Arch::X86));
        assert_eq!(arch_of(&elf_head(3, false)), Some(Arch::X86));
        assert_eq!(arch_of(&elf_head(183, false)), Some(Arch::Arm64));
        assert_eq!(arch_of(&elf_head(20, true)), None, "PowerPC");
        assert_eq!(arch_of(&[0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0x00, 0x00, 0x01]), Some(Arch::Arm64));
        assert_eq!(arch_of(&[0xCF, 0xFA, 0xED, 0xFE, 0x07, 0x00, 0x00, 0x01]), Some(Arch::X86));
        // 실행 파일이 아니거나 잘린 것
        assert_eq!(arch_of(b""), None);
        assert_eq!(arch_of(b"MZ"), None);
        assert_eq!(arch_of(&[b"MZ".as_slice(), &[0xFF; 200]].concat()), None, "PE 위치가 파일 밖");
        assert_eq!(arch_of("MZ로 시작하지만 그냥 글입니다. ".repeat(10).as_bytes()), None);
        assert_eq!(arch_of(b"\x7fELF"), None);
    }

    /// ZIP 안에 버려진 자리(지운 항목의 찌꺼기)가 없는지: 항목들이 빈틈없이 이어지고 끝이 목록 시작과 맞닿는다.
    fn assert_zip_compact(path: &Path) {
        let mut z = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut spans: Vec<(u64, u64)> = (0..z.len())
            .map(|i| {
                let f = z.by_index_raw(i).unwrap();
                (f.header_start(), f.data_start().unwrap() + f.compressed_size())
            })
            .collect();
        spans.sort();
        let mut at = 0;
        for (start, end) in spans {
            assert_eq!(start, at, "항목 사이에 빈틈이 있다");
            at = end;
        }
        assert_eq!(at, z.central_directory_start(), "마지막 항목 뒤에 찌꺼기가 있다");
    }

    /// 7Z 끝에 찌꺼기가 없는지: 머리말에 적힌 끝이 파일 끝과 같다.
    fn assert_7z_compact(path: &Path) {
        let bytes = std::fs::read(path).unwrap();
        let at = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        assert_eq!(32 + at(12) + at(20), bytes.len() as u64, "끝에 찌꺼기가 있다");
    }

    fn assert_compact(kind: Kind, path: &Path) {
        match kind {
            Kind::Zip => assert_zip_compact(path),
            Kind::SevenZ => assert_7z_compact(path),
            _ => {}
        }
        let dir = path.parent().unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".tmp")).collect();
        assert!(leftovers.is_empty(), "임시 파일이 남았다: {leftovers:?}");
    }

    /// 끊어진 바로 가기·읽을 수 없는 파일이 섞여 있어도 나머지는 담고, 빠진 것을 알려 준다.
    fn skips_what_cannot_be_read(kind: Kind, password: Option<&str>) {
        let dir = std::env::temp_dir().join(format!("litezip-skip-{}-{}-{}", kind.ext(), password.is_some(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("자료");
        std::fs::create_dir_all(src.join("하위")).unwrap();
        let a = "안녕하세요 ".repeat(1000);
        std::fs::write(src.join("a.txt"), &a).unwrap();
        std::fs::write(src.join("하위/b.bin"), vec![7u8; 5000]).unwrap();
        std::fs::write(src.join("__fail_open__잠김.dat"), vec![1u8; 3000]).unwrap();
        std::fs::write(src.join("__fail_from_300000__일부잠김.txt"), "가나다라 ".repeat(50_000)).unwrap();
        // 줄지 않는 큰 파일이 거의 끝에서 실패한다: 쓰다 만 자료가 최종 결과보다 길어 끝에 찌꺼기가 남는 경우
        let mut seed = 0x9E3779B97F4A7C15u64;
        let noise: Vec<u8> = (0..1_000_000).map(|_| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 24) as u8 }).collect();
        std::fs::write(src.join("__fail_from_900000__사진.jpg"), noise).unwrap();
        let mut want_files = vec!["자료/a.txt", "자료/하위/b.bin"];
        let mut want_skipped = vec!["자료/__fail_from_300000__일부잠김.txt", "자료/__fail_from_900000__사진.jpg", "자료/__fail_open__잠김.dat"];
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("없는파일", src.join("끊어진링크")).unwrap();
            symlink("a.txt", src.join("링크.txt")).unwrap(); // 파일을 가리키면 그 내용을 담는다
            symlink("하위", src.join("폴더링크")).unwrap(); // 폴더를 가리키면 그 안을 담는다
            symlink("..", src.join("하위/위로")).unwrap(); // 자기 위 폴더를 가리키면 끝없이 돌므로 뺀다
            want_files.extend(["자료/링크.txt", "자료/폴더링크/b.bin"]);
            want_skipped.extend(["자료/끊어진링크", "자료/하위/위로", "자료/폴더링크/위로"]);
        }
        want_files.sort();
        want_skipped.sort();

        let out = dir.join(format!("out.{}", kind.ext()));
        let p = Progress::new();
        let st = compress(std::slice::from_ref(&src), &out, &CompressOptions { kind, level: 6, password: password.map(String::from) }, &p).unwrap();
        let skipped: Vec<&str> = st.skipped.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(skipped, want_skipped, "{:?}", st.skipped);
        assert!(st.skipped.iter().all(|s| !s.reason.is_empty()));
        assert_eq!(st.files, want_files.len());
        assert_eq!(st.size, std::fs::metadata(&out).unwrap().len());
        assert!((p.fraction() - 1.0).abs() < 1e-6, "진행률 {}", p.fraction());
        assert_compact(kind, &out);

        let mut names: Vec<String> = list(&out, password).unwrap().into_iter().filter(|e| !e.is_dir).map(|e| e.name).collect();
        names.sort();
        assert_eq!(names, want_files, "빠진 파일은 흔적도 없어야 한다");
        let (n, _) = test(&out, password, &Progress::new()).unwrap();
        assert_eq!(n, want_files.len());
        let dest = dir.join("풀기");
        extract(&out, &dest, password, &Progress::new()).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("자료/a.txt")).unwrap(), a);
        #[cfg(unix)]
        {
            assert_eq!(std::fs::read_to_string(dest.join("자료/링크.txt")).unwrap(), a);
            assert_eq!(std::fs::read(dest.join("자료/폴더링크/b.bin")).unwrap(), vec![7u8; 5000]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test] fn zip_skips_unreadable() { skips_what_cannot_be_read(Kind::Zip, None) }
    #[test] fn zip_aes_skips_unreadable() { skips_what_cannot_be_read(Kind::Zip, Some("pw")) }
    #[test] fn sevenz_skips_unreadable() { skips_what_cannot_be_read(Kind::SevenZ, None) }
    #[test] fn sevenz_aes_skips_unreadable() { skips_what_cannot_be_read(Kind::SevenZ, Some("pw")) }
    #[test] fn tar_skips_unreadable() { skips_what_cannot_be_read(Kind::Tar, None) }
    #[test] fn targz_skips_unreadable() { skips_what_cannot_be_read(Kind::TarGz, None) }

    /// 여러 코어로 나눠 압축하는 큰 묶음 한가운데에서 읽기가 실패해도 나머지는 그대로 담긴다.
    fn skips_inside_big_batches(kind: Kind) {
        let dir = std::env::temp_dir().join(format!("litezip-skipbig-{}-{}", kind.ext(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, files) = mixed_tree(&dir);
        std::fs::write(src.join("문서/__fail_from_20000__중간.txt"), "가".repeat(40_000)).unwrap();
        std::fs::write(src.join("문서/__fail_from_0__처음.txt"), "나".repeat(10_000)).unwrap();
        std::fs::write(src.join("__fail_open__잠김.csv"), "a,b\n".repeat(10_000)).unwrap();
        // 1MB가 넘고 확장자로 알 수 없는 파일은 먼저 두 군데를 읽어 보는데, 거기서 실패하는 경우
        std::fs::write(src.join("__fail_from_700000__큰것.bin"), vec![3u8; 1_500_000]).unwrap();
        std::fs::write(src.join("__fail_from_5000__도구.exe"), [pe_head(0x8664), vec![0xE8u8; 60_000]].concat()).unwrap();
        let out = dir.join(format!("out.{}", kind.ext()));
        let p = Progress::new();
        let st = compress(&[src], &out, &CompressOptions { kind, level: 6, password: None }, &p).unwrap();
        assert_eq!(st.skipped.len(), 5, "{:?}", st.skipped);
        assert_eq!(st.files, files.len());
        assert!((p.fraction() - 1.0).abs() < 1e-6, "진행률 {}", p.fraction());
        assert_compact(kind, &out);
        let entries = list(&out, None).unwrap();
        assert_eq!(entries.iter().filter(|e| !e.is_dir).count(), files.len());
        assert!(entries.iter().all(|e| !e.name.contains("__fail")), "빠진 파일은 흔적도 없어야 한다");
        let dest = dir.join("풀기");
        let ex = extract(&out, &dest, None, &Progress::new()).unwrap();
        assert_eq!(ex.files, files.len());
        for (name, data) in &files {
            assert_eq!(&std::fs::read(dest.join("섞음").join(name)).unwrap(), data, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test] fn zip_skips_inside_big_batches() { skips_inside_big_batches(Kind::Zip) }
    #[test] fn sevenz_skips_inside_big_batches() { skips_inside_big_batches(Kind::SevenZ) }
    #[test] fn targz_skips_inside_big_batches() { skips_inside_big_batches(Kind::TarGz) }

    #[test]
    fn nothing_readable_is_an_error() {
        let dir = std::env::temp_dir().join(format!("litezip-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let only = dir.join("__fail_open__하나뿐.txt");
        std::fs::write(&only, "x").unwrap();
        for kind in [Kind::Zip, Kind::SevenZ, Kind::Tar] {
            let out = dir.join(format!("out.{}", kind.ext()));
            let err = compress(std::slice::from_ref(&only), &out, &CompressOptions { kind, level: 6, password: None }, &Progress::new()).unwrap_err();
            assert!(format!("{err:#}").contains("담을 수 있는 파일이 없습니다"), "{err:#}");
            assert!(!out.exists(), "빈 압축 파일을 남기면 안 된다");
            assert_compact(Kind::Tar, &out);
        }
        // 없는 대상은 건너뛰지 않고 바로 알려 준다
        let err = compress(&[dir.join("없는것")], &dir.join("o.zip"), &CompressOptions { kind: Kind::Zip, level: 6, password: None }, &Progress::new());
        assert!(err.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_inside_source_is_not_packed() {
        let dir = std::env::temp_dir().join(format!("litezip-self-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("자료");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), "내용").unwrap();
        let opts = CompressOptions { kind: Kind::Zip, level: 6, password: None };
        // 같은 결과 파일을 다른 표기로 가리켜도 두 번째 압축에 자기 자신이 들어가면 안 된다
        compress(std::slice::from_ref(&src), &src.join("묶음.zip"), &opts, &Progress::new()).unwrap();
        let st = compress(std::slice::from_ref(&src), &src.join(".").join("묶음.zip"), &opts, &Progress::new()).unwrap();
        assert_eq!(st.files, 1);
        let names: Vec<String> = list(&src.join("묶음.zip"), None).unwrap().into_iter().map(|e| e.name).collect();
        assert!(!names.iter().any(|n| n.ends_with(".zip")), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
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
        compress(std::slice::from_ref(&src), &out, &opts, &p).unwrap();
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
        let preview = read_entry(&out, "자료/a.txt", password, 1 << 20, &Progress::new()).unwrap();
        assert!(String::from_utf8(preview).unwrap().starts_with("안녕하세요"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 여러 종류가 섞인 큰 묶음: 병렬 ZIP 경로와 7Z의 세 묶음(복사·일반·실행 파일), 빈 파일·빈 폴더를 모두 지난다.
    fn mixed_tree(dir: &Path) -> (PathBuf, Vec<(String, Vec<u8>)>) {
        let src = dir.join("섞음");
        std::fs::create_dir_all(src.join("빈폴더")).unwrap();
        std::fs::create_dir_all(src.join("문서")).unwrap();
        let mut files: Vec<(String, Vec<u8>)> = vec![];
        let mut seed = 0x2545F4914F6CDD1Du64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n).map(|_| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 24) as u8 }).collect()
        };
        for i in 0..60 {
            files.push((format!("문서/메모{i:02}.txt"), format!("{i}번 문서 ").repeat(3000 + i * 37).into_bytes()));
        }
        files.push(("사진.jpg".into(), noise(300_000)));
        files.push(("영상.mp4".into(), noise(1_500_000)));
        files.push(("도구.exe".into(), [pe_head(0x8664), noise(2000), vec![0xE8u8; 40_000], b"MZ code ".repeat(20_000)].concat()));
        files.push(("라이브러리.dll".into(), [pe_head(0x014C), b"\xE8\x00\x10\x00\x00call ".repeat(30_000)].concat()));
        files.push(("암64.dll".into(), [pe_head(0xAA64), b"\x00\x00\x00\x94bl  ".repeat(30_000)].concat())); // ARM64 필터 묶음
        files.push(("가짜.exe".into(), "실행 파일이 아닌 글 ".repeat(5_000).into_bytes())); // 머리말이 달라 일반 묶음으로
        files.push(("빈파일.txt".into(), vec![]));
        files.push(("큰자료.bin".into(), noise(1_200_000))); // 확장자로는 모르지만 줄지 않는 자료
        files.push(("표.csv".into(), "이름,값\n가나다,123\n".repeat(80_000).into_bytes()));
        for (name, data) in &files {
            std::fs::write(src.join(name), data).unwrap();
        }
        (src, files)
    }

    fn mixed_roundtrip(kind: Kind, level: u8, password: Option<&str>) {
        let dir = std::env::temp_dir().join(format!("litezip-mixed-{}-{level}-{}-{}", kind.ext(), password.is_some(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, files) = mixed_tree(&dir);
        let out = dir.join(format!("out.{}", kind.ext()));
        let p = Progress::new();
        compress(&[src], &out, &CompressOptions { kind, level, password: password.map(String::from) }, &p).unwrap();
        assert!((p.fraction() - 1.0).abs() < 1e-6, "progress {}", p.fraction());

        let entries = list(&out, password).unwrap();
        assert!(entries.iter().any(|e| e.is_dir && e.name.trim_end_matches('/') == "섞음/빈폴더"), "빈 폴더가 없음");
        assert_eq!(entries.iter().filter(|e| !e.is_dir).count(), files.len());

        let dest = dir.join("풀기");
        let st = extract(&out, &dest, password, &Progress::new()).unwrap();
        assert_eq!(st.files, files.len());
        for (name, data) in &files {
            assert_eq!(&std::fs::read(dest.join("섞음").join(name)).unwrap(), data, "{name}");
        }
        assert!(dest.join("섞음/빈폴더").is_dir());
        // 무결성 검사: 풀지 않고도 파일 수·크기가 같게 나온다
        let p = Progress::new();
        let (n, bytes) = test(&out, password, &p).unwrap();
        assert_eq!((n, bytes), (files.len(), files.iter().map(|(_, d)| d.len() as u64).sum()));
        assert!((p.fraction() - 1.0).abs() < 1e-6, "검사 진행률 {}", p.fraction());
        if password.is_some() {
            let err = test(&out, Some("틀린암호"), &Progress::new()).unwrap_err();
            assert!(password_error(&err).is_some(), "{err:#}");
        }
        // 미리보기(항목 하나만 읽기)도 솔리드 묶음에서 된다
        assert_eq!(read_entry(&out, "섞음/문서/메모07.txt", password, 1 << 20, &Progress::new()).unwrap(), files[7].1);
        assert!(read_entry(&out, "섞음/영상.mp4", password, 1 << 20, &Progress::new()).is_err(), "한도를 넘는 항목은 읽지 않는다");

        // 항목 하나만 파일로 꺼내기: 내용이 같고, 진행률이 끝까지 가고, 임시 파일이 남지 않는다
        for name in ["표.csv", "영상.mp4", "빈파일.txt", "문서/메모59.txt"] {
            let data = &files.iter().find(|(n, _)| n == name).unwrap().1;
            let one = dir.join("하나.bin");
            let p = Progress::new();
            assert_eq!(extract_entry(&out, &format!("섞음/{name}"), password, &one, &p).unwrap(), data.len() as u64, "{name}");
            assert_eq!(&std::fs::read(&one).unwrap(), data, "{name}");
            assert!(data.is_empty() || (p.fraction() - 1.0).abs() < 1e-6, "{name}: {}", p.fraction());
        }
        assert!(extract_entry(&out, "섞음/없는파일", password, &dir.join("없음.bin"), &Progress::new()).is_err());
        assert!(!dir.join("없음.bin").exists());
        if password.is_some() {
            let err = extract_entry(&out, "섞음/표.csv", Some("틀린암호"), &dir.join("틀림.bin"), &Progress::new()).unwrap_err();
            assert!(password_error(&err).is_some(), "{err:#}");
            assert!(!dir.join("틀림.bin").exists());
        }
        // 취소하면 바로 멈추고 결과 파일을 남기지 않는다
        let p = Progress::new();
        p.cancel.store(true, Ordering::Relaxed);
        assert!(extract_entry(&out, "섞음/영상.mp4", password, &dir.join("취소.bin"), &p).is_err());
        assert!(!dir.join("취소.bin").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".tmp")).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 가운데 몇 바이트를 뒤집은 압축 파일은 검사에서 걸려야 한다.
    #[test]
    fn test_detects_corruption() {
        for kind in [Kind::Zip, Kind::SevenZ, Kind::TarGz] {
            let dir = std::env::temp_dir().join(format!("litezip-bad-{}-{}", kind.ext(), std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (src, _) = mixed_tree(&dir);
            let out = dir.join(format!("out.{}", kind.ext()));
            compress(&[src], &out, &CompressOptions { kind, level: 3, password: None }, &Progress::new()).unwrap();
            assert!(test(&out, None, &Progress::new()).is_ok(), "{}", kind.ext());

            let mut bytes = std::fs::read(&out).unwrap();
            let mid = bytes.len() / 2;
            for b in &mut bytes[mid..mid + 16] {
                *b ^= 0x5A;
            }
            std::fs::write(&out, bytes).unwrap();
            let err = test(&out, None, &Progress::new()).unwrap_err();
            assert!(format!("{err:#}").contains("손상"), "{}: {err:#}", kind.ext());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test] fn zip_mixed_parallel() { mixed_roundtrip(Kind::Zip, 6, None) }
    #[test] fn zip_mixed_parallel_aes() { mixed_roundtrip(Kind::Zip, 6, Some("암호")) }
    #[test] fn zip_mixed_store_only() { mixed_roundtrip(Kind::Zip, 0, None) }
    #[test] fn sevenz_mixed_solid() { mixed_roundtrip(Kind::SevenZ, 6, None) }
    #[test] fn sevenz_mixed_solid_aes() { mixed_roundtrip(Kind::SevenZ, 3, Some("pw")) }
    #[test] fn sevenz_mixed_store_only() { mixed_roundtrip(Kind::SevenZ, 0, None) }
    #[test] fn targz_mixed() { mixed_roundtrip(Kind::TarGz, 6, None) }

    #[test]
    fn zip_keeps_order_and_skips_incompressible() {
        let dir = std::env::temp_dir().join(format!("litezip-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, files) = mixed_tree(&dir);
        let out = dir.join("o.zip");
        compress(&[src], &out, &CompressOptions { kind: Kind::Zip, level: 6, password: None }, &Progress::new()).unwrap();
        let entries = list(&out, None).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "병렬로 압축해도 이름순(걷는 순서)이 유지돼야 한다");
        let by = |n: &str| entries.iter().find(|e| e.name == format!("섞음/{n}")).unwrap();
        assert_eq!(by("사진.jpg").packed, by("사진.jpg").size, "이미 압축된 형식은 저장만");
        assert_eq!(by("큰자료.bin").packed, by("큰자료.bin").size, "줄지 않는 자료는 저장만");
        assert!(by("표.csv").packed * 20 < by("표.csv").size);
        assert_eq!(files.len(), entries.iter().filter(|e| !e.is_dir).count());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tar_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, name, *data).unwrap();
        }
        b.into_inner().unwrap()
    }

    fn pack(kind: Kind, data: &[u8]) -> Vec<u8> {
        match kind {
            Kind::TarGz => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            }
            Kind::TarBz2 => {
                let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            }
            Kind::TarXz => {
                let mut e = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(3)).unwrap();
                e.write_all(data).unwrap();
                e.finish().unwrap()
            }
            Kind::TarZst => ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest),
            _ => data.to_vec(),
        }
    }

    #[test]
    fn reads_compressed_tars_and_single_files() {
        let dir = std::env::temp_dir().join(format!("litezip-streams-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let big = "가나다라 ".repeat(50_000).into_bytes();
        let tarball = tar_bytes(&[("묶음/하나.txt", b"hello"), ("묶음/둘.bin", &big)]);

        for (kind, name) in [(Kind::Tar, "a.tar"), (Kind::TarGz, "a.tgz"), (Kind::TarBz2, "a.tar.bz2"), (Kind::TarXz, "a.txz"), (Kind::TarZst, "a.tar.zst")] {
            let path = dir.join(name);
            std::fs::write(&path, pack(kind, &tarball)).unwrap();
            assert_eq!(detect(&path), Some(kind), "{name}");
            let entries = list(&path, None).unwrap();
            assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["묶음/하나.txt", "묶음/둘.bin"], "{name}");
            let dest = dir.join(format!("x-{name}"));
            let st = extract(&path, &dest, None, &Progress::new()).unwrap();
            assert_eq!((st.files, st.bytes), (2, 5 + big.len() as u64), "{name}");
            assert_eq!(std::fs::read(dest.join("묶음/둘.bin")).unwrap(), big);
            assert_eq!(read_entry(&path, "묶음/하나.txt", None, 100, &Progress::new()).unwrap(), b"hello");
            // 확장자가 없어도 내용으로 알아본다
            let bare = dir.join(format!("bare-{}", kind.ext().replace('.', "-")));
            std::fs::copy(&path, &bare).unwrap();
            assert_eq!(detect(&bare), Some(kind), "시그니처 {name}");
        }

        // 파일 하나를 압축한 것: 안쪽 이름은 확장자 하나를 뗀 것, 폴더를 만들지 않고 옆에 푼다
        for (kind, name) in [(Kind::TarGz, "보고서.txt.gz"), (Kind::TarBz2, "보고서.txt.bz2"), (Kind::TarXz, "보고서.txt.xz"), (Kind::TarZst, "보고서.txt.zst")] {
            let sub = dir.join(format!("single-{}", kind.ext().replace('.', "-")));
            std::fs::create_dir_all(&sub).unwrap();
            let path = sub.join(name);
            std::fs::write(&path, pack(kind, &big)).unwrap();
            let entries = list(&path, None).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!((entries[0].name.as_str(), entries[0].size), ("보고서.txt", big.len() as u64), "{name}");
            let dest = auto_dest(&path, &entries);
            assert_eq!(dest, sub, "파일 하나는 옆에 푼다");
            extract(&path, &dest, None, &Progress::new()).unwrap();
            assert_eq!(std::fs::read(sub.join("보고서.txt")).unwrap(), big, "{name}");
            assert_eq!(read_entry(&path, "보고서.txt", None, 1 << 20, &Progress::new()).unwrap(), big);
            assert!(read_entry(&path, "보고서.txt", None, 100, &Progress::new()).is_err(), "미리보기 한도");
        }

        // 여러 조각을 이어 붙인 gz도 끝까지 읽는다
        let multi = dir.join("이어붙임.log.gz");
        std::fs::write(&multi, [pack(Kind::TarGz, b"first\n"), pack(Kind::TarGz, b"second\n")].concat()).unwrap();
        assert_eq!(read_entry(&multi, "이어붙임.log", None, 100, &Progress::new()).unwrap(), b"first\nsecond\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lzma_settings_fit_data() {
        // 6단계는 7-Zip의 "보통"(이진 트리, 사전 16MB), 8·9단계는 "최고"의 사전(64MB)
        let (six, nine) = (lzma_level(6), lzma_level(9));
        assert_eq!((six.preset, six.dict, six.min_chunk), (5, 16 << 20, 4));
        assert_eq!((nine.dict, nine.nice), (64 << 20, 273));
        // 단계가 오를수록 탐색은 깊어지고 사전·조각은 줄지 않는다
        for lv in 1..9u8 {
            let (a, b) = (lzma_level(lv), lzma_level(lv + 1));
            assert!(a.preset <= b.preset && a.dict <= b.dict && a.min_chunk <= b.min_chunk, "{lv}단계");
        }
        // 설정을 만들 수 있고(메모리 한도 안에서 스레드 1개 이상) 작은 자료에도 문제없다
        for lv in 0..=9 {
            let _ = lzma2_for(lv, 10_000);
            let _ = lzma2_for(lv, 5 << 30);
        }
        let _ = lzma2_for_twins(1 << 30, 500 << 20);
        let _ = lzma2_for_twins(100, 50);
        assert!(twin_dict_limit().is_power_of_two());
        // 조각: 되도록 적게, 고르게. 사전(16MB)보다 작아지지 않고 사전의 4배를 넘지 않는다
        const MB: u64 = 1 << 20;
        let cpus = suite_core::sys::cpu_count() as u64;
        assert_eq!(chunk_size(54 * MB, 16 * MB, MAX_CHUNK, MAX_CHUNK), 54 * MB, "64MB 이하는 한 조각");
        assert_eq!(chunk_size(66 * MB, 16 * MB, MAX_CHUNK, MAX_CHUNK), 33 * MB, "64MB + 2MB가 아니라 반반");
        assert_eq!(chunk_size(267 * MB, 16 * MB, MAX_CHUNK, MAX_CHUNK), (267 * MB).div_ceil(5));
        for block in [1, 5 * MB, 20 * MB, 54 * MB, 66 * MB, 267 * MB, 3 << 30] {
            for min in [1, 2, MAX_CHUNK] {
                let chunk = chunk_size(block, 16 * MB, min, MAX_CHUNK);
                assert!((16 * MB..=64 * MB).contains(&chunk), "{block} {min} → {chunk}");
                assert!(block.div_ceil(chunk) <= (block.div_ceil(64 * MB)).max(cpus), "{block} {min}: 조각이 너무 많다");
            }
        }
        assert!(chunk_size(200 * MB, 16 * MB, 1, MAX_CHUNK) <= chunk_size(200 * MB, 16 * MB, MAX_CHUNK, MAX_CHUNK));
        assert!(block_limit(5, 16 * MB, MAX_CHUNK) >= 256 * MB);
        // 사본 묶음: 조각을 크게(경계를 적게) 잡되 코어는 다 쓴다
        let twin = chunk_size(400 * MB, 4 * MB, MAX_CHUNK, TWIN_CHUNK);
        assert!((16 * MB..=64 * MB).contains(&twin), "{twin}");
        assert!((400 * MB).div_ceil(twin) >= cpus.min(7), "{twin}");
        assert_eq!(chunk_size(6 * MB, 4 * MB, MAX_CHUNK, TWIN_CHUNK), 6 * MB, "작은 사본 묶음은 한 조각");
    }

    /// 이미 압축된 파일(사진 등)은 복사만 하지만, 사본이 있으면 한 번만 담는다.
    #[test]
    fn sevenz_packs_copies_of_packed_files_once() {
        let dir = std::env::temp_dir().join(format!("litezip-twins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("사진");
        std::fs::create_dir_all(src.join("사본")).unwrap();
        let mut seed = 0xD1B54A32D192ED03u64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n).map(|_| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 24) as u8 }).collect()
        };
        let (photo, other, big, small) = (noise(300_000), noise(300_000), noise(3_000_000), noise(50_000));
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("가.jpg", photo.clone()),
            ("사본/가 - 복사본.jpg", photo.clone()),
            // 꼬리표(머리말)만 고친 사본: 앞부분은 다르지만 크기와 그림 자료는 같다
            ("사본/가 - 별점.jpg", [noise(700), photo[700..].to_vec()].concat()),
            ("다른 사진.jpg", other),
            ("큰 영상.mp4", big.clone()),
            ("사본/큰 영상 (1).mp4", big),
            ("작은 그림.png", small.clone()),
            ("사본/작은 그림.png", [noise(100), small[100..].to_vec()].concat()),
            ("글.txt", "사본이 아닌 보통 글 ".repeat(2_000).into_bytes()),
        ];
        // 기기가 붙인 꼬리 정보처럼 끝만 같은 서로 다른 사진(크고 작은 것), 끝은 같지만 크기가 다른 파일은 사본이 아니다
        let trailer = noise(8_000);
        let with_trailer = |body: Vec<u8>| [body, trailer.clone()].concat();
        let lone_data = [with_trailer(noise(400_000)), with_trailer(noise(400_000)), with_trailer(noise(20_000)), with_trailer(noise(20_000)), with_trailer(noise(200_000))];
        let lone: Vec<Item> = [("꼬리같음1.jpg", &lone_data[0]), ("꼬리같음2.jpg", &lone_data[1]), ("짧은것1.jpg", &lone_data[2]), ("짧은것2.jpg", &lone_data[3]), ("긴것.jpg", &lone_data[4])]
            .into_iter()
            .chain(files.iter().map(|(name, data)| (*name, data)))
            .map(|(name, data)| {
                let abs = dir.join(name.replace('/', "_"));
                std::fs::write(&abs, data).unwrap();
                Item { abs, name: name.into(), is_dir: false, size: data.len() as u64, modified: None }
            })
            .collect();
        let twin = find_twins(&lone.iter().collect::<Vec<_>>());
        assert_eq!(twin[..5], [0; 5], "끝만 같은 파일을 사본으로 보면 안 된다");
        let of = |name: &str| twin[lone.iter().position(|it| it.name == name).unwrap()];
        assert!(of("가.jpg") != 0 && of("가.jpg") == of("사본/가 - 복사본.jpg") && of("가.jpg") == of("사본/가 - 별점.jpg"), "머리말만 다른 사본도 한 벌이다: {twin:?}");
        assert!(of("큰 영상.mp4") != 0 && of("큰 영상.mp4") == of("사본/큰 영상 (1).mp4"), "{twin:?}");
        assert!(of("작은 그림.png") != 0 && of("작은 그림.png") == of("사본/작은 그림.png"), "{twin:?}");
        assert!(of("가.jpg") != of("큰 영상.mp4") && of("가.jpg") != of("작은 그림.png"), "{twin:?}");
        assert_eq!((of("다른 사진.jpg"), of("글.txt")), (0, 0), "{twin:?}");
        assert_eq!(find_twins(&lone.iter().collect::<Vec<_>>()), twin, "번호는 실행할 때마다 같아야 한다");
        for (name, data) in &files {
            std::fs::write(src.join(name), data).unwrap();
        }
        let total: u64 = files.iter().map(|(_, d)| d.len() as u64).sum();
        let unique = 300_000 + 300_000 + 3_000_000 + 50_000; // 서로 다른 자료만
        for (level, password) in [(6u8, None), (1, None), (6, Some("pw")), (0, None)] {
            let out = dir.join(format!("out{level}{}.7z", password.is_some()));
            let st = compress(std::slice::from_ref(&src), &out, &CompressOptions { kind: Kind::SevenZ, level, password: password.map(String::from) }, &Progress::new()).unwrap();
            assert_eq!((st.files, st.skipped.len()), (files.len(), 0));
            if level == 0 {
                assert!(st.size >= total, "저장만: {} < {total}", st.size);
            } else {
                assert!(st.size < unique + 60_000, "{level}단계: 사본을 한 번만 담아야 한다({} ≥ {unique})", st.size);
                assert!(st.size > unique - 60_000, "{level}단계: 줄지 않는 자료가 줄 수는 없다({})", st.size);
            }
            let dest = dir.join(format!("풀기{level}{}", password.is_some()));
            let ex = extract(&out, &dest, password, &Progress::new()).unwrap();
            assert_eq!(ex.files, files.len());
            for (name, data) in &files {
                assert_eq!(&std::fs::read(dest.join("사진").join(name)).unwrap(), data, "{level}단계 {name}");
            }
            assert_eq!(test(&out, password, &Progress::new()).unwrap().0, files.len());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test] fn zip_plain() { roundtrip(Kind::Zip, None) }
    #[test] fn zip_aes() { roundtrip(Kind::Zip, Some("비밀번호1")) }
    #[test] fn sevenz_plain() { roundtrip(Kind::SevenZ, None) }
    #[test] fn sevenz_aes() { roundtrip(Kind::SevenZ, Some("pw")) }
    #[test] fn targz() { roundtrip(Kind::TarGz, None) }
}
