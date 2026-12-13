//! 공용 엔진 내려받기·설치(PDFium, FFmpeg, libmpv). 운영체제 인증서 저장소와 시스템 프록시를 따른다.
//! 받은 파일은 엔진 폴더의 임시 파일에 흘려 쓰고(메모리에 다 올리지 않음), tgz/zip/7z에서 필요한 파일만 꺼낸다.
//!
//! 내려받기는 끊기면 받은 데까지 이어받고(Range), GitHub가 알려 주는 SHA-256과 맞는지 확인한다.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use suite_core::engines::{self, EngineDef, Source};

/// 받을 수 있는 최대 크기(FFmpeg 전체 빌드가 200MB 남짓)
const MAX_BYTES: u64 = 600 * 1024 * 1024;
/// 끊겼을 때 이어받기를 시도하는 횟수
const RETRIES: u32 = 3;

#[derive(Default)]
pub struct DlProgress {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

pub fn find(id: &str) -> Option<EngineDef> {
    engines::ENGINES.iter().copied().find(|e| e.id == id)
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_global(Some(Duration::from_secs(1800)))
        .build()
        .into()
}

/// 내려받을 파일 하나: 주소, 이름, (알 수 있으면) 릴리스 꼬리표와 SHA-256.
#[derive(Debug, Clone, PartialEq)]
struct Asset {
    url: String,
    name: String,
    tag: String,
    sha256: Option<String>,
}

/// GitHub 릴리스 정보(JSON)에서 조건에 맞는 첨부 파일을 고른다.
/// `digest`("sha256:…")는 2025년 중반 이후 올라온 파일에 붙어 있다.
fn pick_asset(release: &serde_json::Value, pick: impl Fn(&str) -> bool) -> Option<Asset> {
    let tag = release["tag_name"].as_str().unwrap_or_default().to_string();
    release["assets"].as_array()?.iter().find_map(|a| {
        let name = a["name"].as_str()?;
        if !pick(name) {
            return None;
        }
        let sha256 = a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).filter(|h| h.len() == 64).map(str::to_lowercase);
        Some(Asset { url: a["browser_download_url"].as_str()?.to_string(), name: name.to_string(), tag: tag.clone(), sha256 })
    })
}

fn github_release(agent: &ureq::Agent, api: &str, timeout: Duration) -> Result<serde_json::Value> {
    let text = agent
        .get(api)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .header("User-Agent", "LiteSuite")
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("릴리스 정보를 받지 못했습니다: {api}"))?
        .body_mut()
        .read_to_string()?;
    Ok(serde_json::from_str(&text)?)
}

/// `https://github.com/<소유자>/<저장소>/releases/…/<파일>` 꼴의 고정 주소를 (API 주소, 파일 이름)으로.
fn github_api_for(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://github.com/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [owner, repo, "releases", "latest", "download", name] => {
            Some((format!("https://api.github.com/repos/{owner}/{repo}/releases/latest"), name.to_string()))
        }
        [owner, repo, "releases", "download", tag, name] => {
            Some((format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/{tag}"), name.to_string()))
        }
        _ => None,
    }
}

fn resolve(agent: &ureq::Agent, def: &EngineDef) -> Result<Asset> {
    match def.source {
        Source::Manual => bail!("{}은(는) 자동 설치를 지원하지 않습니다. {} (엔진 폴더: {})", def.name, def.credit, def.install_dir().display()),
        Source::GithubLatest { repo, prefix, suffix } => {
            let api = format!("https://api.github.com/repos/{repo}/releases/latest");
            let release = github_release(agent, &api, Duration::from_secs(60))?;
            pick_asset(&release, |n| n.starts_with(prefix) && n.ends_with(suffix))
                .with_context(|| format!("{repo} 최신 릴리스에서 {prefix}…{suffix} 파일을 찾지 못했습니다"))
        }
        Source::Url(u) => {
            let name = u.rsplit('/').next().unwrap_or(u).to_string();
            // 해시·버전은 있으면 좋은 정보일 뿐이다. API가 막혀도(요청 한도·사내망) 내려받기는 계속한다.
            let info = github_api_for(u).and_then(|(api, name)| {
                let release = github_release(agent, &api, Duration::from_secs(10)).ok()?;
                pick_asset(&release, |n| n == name)
            });
            Ok(Asset { url: u.to_string(), name, tag: info.as_ref().map(|a| a.tag.clone()).unwrap_or_default(), sha256: info.and_then(|a| a.sha256) })
        }
    }
}

/// 엔진 폴더에 남기는 설치 기록(`install.json`). 허브가 "언제 무엇을 받았는지" 보여 주는 데 쓴다.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallRecord {
    pub file: String,
    pub tag: String,
    pub sha256: String,
    pub bytes: u64,
    pub installed_at: String,
}

impl InstallRecord {
    pub fn load(def: &EngineDef) -> Option<InstallRecord> {
        suite_core::fsutil::read_json(&def.install_dir().join("install.json")).ok()
    }

    /// "2026-12-13 · chromium/7543 · pdfium-win-x64.tgz"
    pub fn label(&self) -> String {
        [self.installed_at.as_str(), self.tag.as_str(), self.file.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
    }
}

pub fn install(id: &str, progress: Arc<DlProgress>) -> Result<PathBuf> {
    let def = find(id).with_context(|| format!("알 수 없는 엔진: {id}"))?;
    let agent = agent();
    let asset = resolve(&agent, &def)?;

    let dir = def.install_dir();
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(".download.tmp");
    let result = (|| {
        let (sha256, bytes) = download(&agent, &asset.url, &tmp, &progress, asset.sha256.as_deref())?;
        extract(&def, &asset.name, &tmp, &dir)?;
        Ok::<_, anyhow::Error>(InstallRecord {
            file: asset.name.clone(),
            tag: asset.tag.clone(),
            sha256,
            bytes,
            installed_at: chrono::Local::now().format("%Y-%m-%d").to_string(),
        })
    })();
    let _ = std::fs::remove_file(&tmp);
    let record = result?;
    let _ = suite_core::fsutil::write_json(&dir.join("install.json"), &record);
    def.locate().with_context(|| format!("설치 후에도 {}을(를) 찾지 못했습니다", def.file))
}

/// 다시 시도해 볼 만한 오류인지(끊김·시간 초과·서버 쪽 일시 오류).
fn is_transient(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::StatusCode(code) => *code >= 500 || *code == 408 || *code == 429,
        ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::Protocol(_) => true,
        _ => false,
    }
}

enum PartError {
    /// 이어받기로 다시 시도할 수 있음
    Retry(anyhow::Error),
    Fatal(anyhow::Error),
}

/// 한 번의 요청으로 받을 수 있는 만큼 받는다. `done`바이트부터 이어받기를 요청하고,
/// 서버가 범위 요청을 무시하면(200) 처음부터 다시 받는다.
fn download_part(agent: &ureq::Agent, url: &str, file: &mut std::fs::File, hasher: &mut Sha256, done: &mut u64, progress: &DlProgress) -> Result<(), PartError> {
    let mut req = agent.get(url).header("User-Agent", "LiteSuite").header("Accept-Encoding", "identity");
    if *done > 0 {
        req = req.header("Range", format!("bytes={done}-"));
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(e) if is_transient(&e) => return Err(PartError::Retry(anyhow::Error::new(e).context(format!("내려받기 실패: {url}")))),
        Err(e) => return Err(PartError::Fatal(anyhow::Error::new(e).context(format!("내려받기 실패: {url}")))),
    };
    let fatal = |e: std::io::Error| PartError::Fatal(e.into());
    if *done > 0 && resp.status().as_u16() != 206 {
        file.set_len(0).map_err(fatal)?;
        file.seek(SeekFrom::Start(0)).map_err(fatal)?;
        *hasher = Sha256::new();
        *done = 0;
    }
    let length: Option<u64> = resp.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok());
    let total = length.map(|len| *done + len);
    progress.total.store(total.unwrap_or(0), Ordering::Relaxed);
    progress.done.store(*done, Ordering::Relaxed);

    let mut reader = resp.body_mut().with_config().limit(MAX_BYTES).reader();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return Err(PartError::Retry(anyhow::Error::new(e).context("내려받는 중 연결이 끊겼습니다"))),
        };
        file.write_all(&buf[..n]).map_err(fatal)?;
        hasher.update(&buf[..n]);
        *done += n as u64;
        progress.done.store(*done, Ordering::Relaxed);
    }
    match total {
        Some(t) if *done < t => Err(PartError::Retry(anyhow::anyhow!("내려받는 중 연결이 끊겼습니다({}/{} 바이트)", *done, t))),
        _ => Ok(()),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 파일로 내려받고 (SHA-256, 크기)를 돌려준다. `expect`가 있으면 해시가 같아야 한다.
fn download(agent: &ureq::Agent, url: &str, out: &Path, progress: &DlProgress, expect: Option<&str>) -> Result<(String, u64)> {
    let mut file = std::fs::File::create(out)?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut attempt = 0;
    loop {
        match download_part(agent, url, &mut file, &mut hasher, &mut done, progress) {
            Ok(()) => break,
            Err(PartError::Retry(_)) if attempt < RETRIES => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(u64::from(attempt) * if cfg!(test) { 10 } else { 2000 }));
            }
            Err(PartError::Retry(e)) | Err(PartError::Fatal(e)) => return Err(e),
        }
    }
    file.flush()?;
    let sha256 = hex(&hasher.finalize());
    if let Some(want) = expect {
        if !want.eq_ignore_ascii_case(&sha256) {
            bail!("내려받은 파일이 원본과 다릅니다(SHA-256 불일치). 다시 시도하세요.");
        }
    }
    Ok((sha256, done))
}

fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit(['/', '\\']).next().unwrap_or(path)
}

/// 꺼낸 내용을 임시 이름으로 쓰고 바꿔 넣는다(엔진을 쓰는 앱이 켜져 있으면 실패).
fn place(dir: &Path, name: &str, reader: &mut dyn Read) -> Result<()> {
    let target = dir.join(name);
    let tmp = suite_core::fsutil::tmp_sibling(&target);
    {
        let mut f = std::fs::File::create(&tmp)?;
        std::io::copy(reader, &mut f)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    suite_core::fsutil::replace_file(&tmp, &target).context("엔진을 쓰는 앱(PDF 도구·미디어 변환·플레이어 등)을 닫고 다시 시도하세요")
}

fn extract(def: &EngineDef, name: &str, archive: &Path, dir: &Path) -> Result<()> {
    let lower = name.to_lowercase();
    let mut found: Vec<String> = vec![];
    let mut want = |path: &str| -> Option<String> {
        let b = base_name(path);
        if def.members.contains(&b) && !found.iter().any(|f| f == b) {
            found.push(b.to_string());
            return Some(b.to_string());
        }
        // 배포 라이선스를 엔진 옆에 함께 보관
        let up = b.to_uppercase();
        (up == "LICENSE" || up == "LICENSE.TXT" || up == "COPYING.TXT").then(|| "LICENSE.txt".to_string())
    };

    if lower.ends_with(".tgz") || lower.ends_with(".tar.gz") {
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(std::fs::File::open(archive)?));
        for entry in ar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_string_lossy().into_owned();
            if let Some(n) = want(&path) {
                place(dir, &n, &mut entry)?;
            }
        }
    } else if lower.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
        for i in 0..zip.len() {
            let mut f = zip.by_index(i)?;
            if f.is_dir() {
                continue;
            }
            let path = f.name().map(|n| n.to_string()).unwrap_or_default();
            if let Some(n) = want(&path) {
                place(dir, &n, &mut f)?;
            }
        }
    } else if lower.ends_with(".7z") {
        let mut sz = sevenz_rust2::ArchiveReader::open(archive, sevenz_rust2::Password::empty()).map_err(|e| anyhow::anyhow!("7z 열기 실패: {e}"))?;
        let mut err = None;
        sz.for_each_entries(|entry, reader| {
            if !entry.is_directory() {
                if let Some(n) = want(&entry.name) {
                    if let Err(e) = place(dir, &n, reader) {
                        err = Some(e);
                        return Ok(false);
                    }
                    return Ok(true);
                }
            }
            // 건너뛰는 항목도 끝까지 읽어야 다음 항목으로 넘어간다
            std::io::copy(reader, &mut std::io::sink())?;
            Ok(true)
        })
        .map_err(|e| anyhow::anyhow!("7z 풀기 실패: {e}"))?;
        if let Some(e) = err {
            return Err(e);
        }
    } else {
        bail!("알 수 없는 압축 형식: {name}");
    }
    let missing: Vec<&str> = def.members.iter().copied().filter(|m| !found.iter().any(|f| f == m)).collect();
    if missing.len() == def.members.len() {
        bail!("내려받은 파일에서 {}을(를) 찾지 못했습니다", missing.join(", "));
    }
    Ok(())
}

pub fn remove(id: &str) -> Result<()> {
    let def = find(id).context("알 수 없는 엔진")?;
    let dir = def.install_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).context("엔진을 쓰는 앱을 닫고 다시 시도하세요")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEF: EngineDef = EngineDef { id: "t", name: "t", used_by: "", file: "tool.exe", source: Source::Manual, members: &["tool.exe", "probe.exe"], credit: "" };

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ls-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 시험용 HTTP 서버. 첫 요청은 `cut`바이트만 보내고 끊는다. `ranges`가 참이면 이어받기(206)를
    /// 지원하고, 거짓이면 Range를 무시하고 처음부터(200) 보낸다. 받은 요청의 Range 헤더를 돌려준다.
    fn serve(body: Vec<u8>, cut: usize, ranges: bool) -> (String, std::thread::JoinHandle<Vec<Option<u64>>>) {
        use std::io::BufRead;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/engine.zip", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = vec![];
            for (n, stream) in listener.incoming().enumerate() {
                let mut stream = stream.unwrap();
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut range = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        range = v.trim().trim_end_matches('-').parse::<u64>().ok();
                    }
                }
                seen.push(range);
                let from = if ranges { range.unwrap_or(0) as usize } else { 0 };
                let head = if from > 0 {
                    format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len() - 1, body.len(), body.len() - from)
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                };
                stream.write_all(head.as_bytes()).unwrap();
                let end = if n == 0 { cut } else { body.len() };
                let _ = stream.write_all(&body[from..end.max(from)]);
                let _ = stream.flush();
                if n > 0 {
                    break;
                }
            }
            seen
        });
        (url, handle)
    }

    fn body(len: usize) -> Vec<u8> {
        let mut x = 0x2545_f491u32;
        (0..len).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect()
    }

    #[test]
    fn download_resumes_and_checks_hash() {
        let d = dir("dl");
        let data = body(700_000);
        let want = hex(&Sha256::digest(&data));
        let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();

        // 중간에 끊겨도 받은 데부터 이어받는다
        let (url, server) = serve(data.clone(), 300_000, true);
        let out = d.join("a.bin");
        let progress = DlProgress::default();
        let (sha, bytes) = download(&agent, &url, &out, &progress, Some(&want)).unwrap();
        assert_eq!((sha.as_str(), bytes), (want.as_str(), 700_000));
        assert_eq!(std::fs::read(&out).unwrap(), data);
        assert_eq!(progress.done.load(Ordering::Relaxed), 700_000);
        let seen = server.join().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], None);
        assert!(matches!(seen[1], Some(n) if n > 0 && n <= 300_000), "{seen:?}");

        // 서버가 이어받기를 모르면 처음부터 다시 받아도 내용이 맞아야 한다
        let (url, server) = serve(data.clone(), 123_456, false);
        let out = d.join("b.bin");
        download(&agent, &url, &out, &DlProgress::default(), Some(&want)).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
        server.join().unwrap();

        // 해시가 다르면 실패
        let (url, server) = serve(data.clone(), 10, true);
        let err = download(&agent, &url, &d.join("c.bin"), &DlProgress::default(), Some(&"0".repeat(64))).unwrap_err();
        assert!(format!("{err:#}").contains("SHA-256"), "{err:#}");
        server.join().unwrap();
    }

    #[test]
    fn github_release_parsing() {
        let release: serde_json::Value = serde_json::from_str(
            r#"{"tag_name":"chromium/7543","assets":[
                {"name":"pdfium-linux-x64.tgz","browser_download_url":"https://x/l.tgz","digest":null},
                {"name":"pdfium-win-x64.tgz","browser_download_url":"https://x/w.tgz","digest":"sha256:ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789"}]}"#,
        )
        .unwrap();
        let a = pick_asset(&release, |n| n == "pdfium-win-x64.tgz").unwrap();
        assert_eq!(a.url, "https://x/w.tgz");
        assert_eq!(a.tag, "chromium/7543");
        assert_eq!(a.sha256.as_deref(), Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"));
        assert_eq!(pick_asset(&release, |n| n.starts_with("pdfium-linux")).unwrap().sha256, None);
        assert!(pick_asset(&release, |n| n == "none").is_none());

        assert_eq!(
            github_api_for("https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-win-x64.tgz"),
            Some(("https://api.github.com/repos/bblanchon/pdfium-binaries/releases/latest".into(), "pdfium-win-x64.tgz".into()))
        );
        assert_eq!(
            github_api_for("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip"),
            Some(("https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/tags/latest".into(), "ffmpeg-master-latest-win64-gpl.zip".into()))
        );
        assert_eq!(github_api_for("https://example.com/a.zip"), None);
        // 모든 엔진의 고정 주소가 이 규칙에 맞는지(해시 확인이 조용히 빠지지 않도록)
        for e in engines::ENGINES {
            if let Source::Url(u) = e.source {
                assert!(github_api_for(u).is_some(), "{u}");
            }
        }
    }

    #[test]
    fn zip_members_by_name() {
        let d = dir("zip");
        let ar = d.join("a.zip");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&ar).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            for (n, body) in [("pkg-1.0/bin/tool.exe", "T"), ("pkg-1.0/bin/probe.exe", "P"), ("pkg-1.0/bin/other.exe", "X"), ("pkg-1.0/LICENSE.txt", "L")] {
                z.start_file(n, o).unwrap();
                z.write_all(body.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        extract(&DEF, "a.zip", &ar, &out).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("tool.exe")).unwrap(), "T");
        assert_eq!(std::fs::read_to_string(out.join("probe.exe")).unwrap(), "P");
        assert!(out.join("LICENSE.txt").exists());
        assert!(!out.join("other.exe").exists());
    }

    #[test]
    fn tgz_and_7z() {
        let d = dir("tgz");
        let src = d.join("src");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(src.join("bin/tool.exe"), "T").unwrap();
        let ar = d.join("a.tgz");
        {
            let gz = flate2::write::GzEncoder::new(std::fs::File::create(&ar).unwrap(), flate2::Compression::fast());
            let mut t = tar::Builder::new(gz);
            t.append_dir_all("x", &src).unwrap();
            t.into_inner().unwrap().finish().unwrap();
        }
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        extract(&DEF, "a.tgz", &ar, &out).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("tool.exe")).unwrap(), "T");

        let sz = d.join("a.7z");
        sevenz_rust2::compress_to_path(&src, &sz).unwrap();
        let out2 = d.join("out2");
        std::fs::create_dir_all(&out2).unwrap();
        extract(&DEF, "a.7z", &sz, &out2).unwrap();
        assert_eq!(std::fs::read_to_string(out2.join("tool.exe")).unwrap(), "T");
        // 원하는 파일이 하나도 없으면 실패
        assert!(extract(&EngineDef { members: &["nothing"], ..DEF }, "a.7z", &sz, &out2).is_err());
    }
}
