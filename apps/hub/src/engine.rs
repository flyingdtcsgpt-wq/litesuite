//! 공용 엔진 내려받기·설치(PDFium). 운영체제 인증서 저장소와 시스템 프록시를 따른다.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use suite_core::engines::{self, EngineDef};

#[derive(Default)]
pub struct DlProgress {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

pub fn find(id: &str) -> Option<EngineDef> {
    engines::ENGINES.iter().copied().find(|e| e.id == id)
}

pub fn install(id: &str, progress: Arc<DlProgress>) -> Result<std::path::PathBuf> {
    let def = find(id).with_context(|| format!("알 수 없는 엔진: {id}"))?;
    let url = def.download.with_context(|| format!("{}은(는) 자동 설치를 지원하지 않습니다. 실행 파일을 {}에 넣으세요.", def.name, def.install_dir().display()))?;

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_global(Some(std::time::Duration::from_secs(300)))
        .build()
        .into();
    let mut resp = agent.get(url).call().with_context(|| format!("내려받기 실패: {url}"))?;
    if let Some(len) = resp.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok()) {
        progress.total.store(len, Ordering::Relaxed);
    }
    let mut body = Vec::new();
    let mut reader = resp.body_mut().with_config().limit(200 * 1024 * 1024).reader();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
        progress.done.fetch_add(n as u64, Ordering::Relaxed);
    }

    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&body[..]));
    let dir = def.install_dir();
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(def.file);
    let mut found = false;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_string_lossy().replace('\\', "/");
        let path = path.trim_start_matches("./");
        if path == def.archive_member {
            let tmp = suite_core::fsutil::tmp_sibling(&target);
            entry.unpack(&tmp)?;
            suite_core::fsutil::replace_file(&tmp, &target).context("엔진을 쓰는 앱(PDF 뷰어)을 닫고 다시 시도하세요")?;
            found = true;
        } else if path == "LICENSE" {
            // 배포 라이선스를 엔진 옆에 함께 보관
            entry.unpack(dir.join("LICENSE.txt"))?;
        }
    }
    if !found {
        bail!("내려받은 파일에서 {}을(를) 찾지 못했습니다", def.archive_member);
    }
    Ok(target)
}

pub fn remove(id: &str) -> Result<()> {
    let def = find(id).context("알 수 없는 엔진")?;
    let dir = def.install_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).context("엔진을 쓰는 앱을 닫고 다시 시도하세요")?;
    }
    Ok(())
}
