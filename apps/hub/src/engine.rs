//! 공용 엔진 내려받기·설치(PDFium, FFmpeg, libmpv). 운영체제 인증서 저장소와 시스템 프록시를 따른다.
//! 받은 파일은 엔진 폴더의 임시 파일에 흘려 쓰고(메모리에 다 올리지 않음), tgz/zip/7z에서 필요한 파일만 꺼낸다.

use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use suite_core::engines::{self, EngineDef, Source};

/// 받을 수 있는 최대 크기(FFmpeg 전체 빌드가 200MB 남짓)
const MAX_BYTES: u64 = 600 * 1024 * 1024;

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
        .timeout_global(Some(std::time::Duration::from_secs(1800)))
        .build()
        .into()
}

/// GitHub 최신 릴리스에서 조건에 맞는 첨부 파일 주소
fn github_latest(agent: &ureq::Agent, repo: &str, prefix: &str, suffix: &str) -> Result<(String, String)> {
    let api = format!("https://api.github.com/repos/{repo}/releases/latest");
    let text = agent
        .get(&api)
        .header("User-Agent", "LiteSuite")
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("릴리스 정보를 받지 못했습니다: {api}"))?
        .body_mut()
        .read_to_string()?;
    let body: serde_json::Value = serde_json::from_str(&text)?;
    let assets = body["assets"].as_array().context("릴리스에 첨부 파일이 없습니다")?;
    for a in assets {
        let name = a["name"].as_str().unwrap_or_default();
        if name.starts_with(prefix) && name.ends_with(suffix) {
            if let Some(url) = a["browser_download_url"].as_str() {
                return Ok((url.to_string(), name.to_string()));
            }
        }
    }
    bail!("{repo} 최신 릴리스에서 {prefix}…{suffix} 파일을 찾지 못했습니다")
}

pub fn install(id: &str, progress: Arc<DlProgress>) -> Result<PathBuf> {
    let def = find(id).with_context(|| format!("알 수 없는 엔진: {id}"))?;
    let agent = agent();
    let (url, name) = match def.source {
        Source::Manual => bail!("{}은(는) 자동 설치를 지원하지 않습니다. {} (엔진 폴더: {})", def.name, def.credit, def.install_dir().display()),
        Source::Url(u) => (u.to_string(), u.rsplit('/').next().unwrap_or(u).to_string()),
        Source::GithubLatest { repo, prefix, suffix } => github_latest(&agent, repo, prefix, suffix)?,
    };

    let dir = def.install_dir();
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(".download.tmp");
    let result = (|| {
        download(&agent, &url, &tmp, &progress)?;
        extract(&def, &name, &tmp, &dir)
    })();
    let _ = std::fs::remove_file(&tmp);
    result?;
    def.locate().with_context(|| format!("설치 후에도 {}을(를) 찾지 못했습니다", def.file))
}

fn download(agent: &ureq::Agent, url: &str, out: &Path, progress: &DlProgress) -> Result<()> {
    let mut resp = agent.get(url).header("User-Agent", "LiteSuite").call().with_context(|| format!("내려받기 실패: {url}"))?;
    if let Some(len) = resp.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok()) {
        progress.total.store(len, Ordering::Relaxed);
    }
    let mut reader = resp.body_mut().with_config().limit(MAX_BYTES).reader();
    let mut file = std::io::BufWriter::new(std::fs::File::create(out)?);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        progress.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    file.flush()?;
    Ok(())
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
