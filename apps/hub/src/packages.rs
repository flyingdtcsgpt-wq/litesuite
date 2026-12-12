//! 모듈 패키지 설치·제거·업데이트.
//!
//! 패키지 원본은 "폴더"다(로컬·NAS·USB·공유 폴더). 그 안의 `index.json`:
//! ```json
//! { "suite_version": "0.1.0",
//!   "modules": [ { "id": "zip", "version": "0.1.0", "file": "lite-zip-0.1.0.zip" } ] }
//! ```
//! 각 zip에는 모듈 실행 파일이 들어 있고, `<root>/modules/<id>/`에 풀린다.
//! `scripts/package.sh`가 이 폴더를 만든다.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use suite_core::{catalog, fsutil, registry::Installed, SuitePaths};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    #[serde(default)]
    pub suite_version: String,
    pub modules: Vec<IndexEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexEntry {
    pub id: String,
    pub version: String,
    pub file: String,
}

/// 허브 설정(동기화 대상): 패키지 원본 폴더 등.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HubSettings {
    pub package_source: Option<PathBuf>,
    /// 확장자 연결을 켠 모듈 id
    pub assoc_open: Vec<String>,
    /// 켠 우클릭 메뉴 키
    pub assoc_verbs: Vec<String>,
}

impl HubSettings {
    pub fn load() -> HubSettings {
        let mut s: HubSettings = suite_core::settings::load("hub");
        if s.package_source.is_none() {
            // 실행 폴더 옆 packages/ 가 있으면 기본값으로
            let p = SuitePaths::get().exe_dir.join("packages");
            if p.join("index.json").exists() {
                s.package_source = Some(p);
            }
        }
        s
    }
    pub fn save(&self) -> Result<()> {
        suite_core::settings::save("hub", self)
    }
}

pub fn read_index(source: &Path) -> Result<Index> {
    fsutil::read_json(&source.join("index.json")).context("패키지 목록(index.json)을 읽을 수 없습니다")
}

/// "0.10.2" > "0.9.9" 처럼 숫자 단위 비교.
pub fn version_newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| s.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    parse(a) > parse(b)
}

pub fn install(source: &Path, id: &str) -> Result<String> {
    let index = read_index(source)?;
    let entry = index.modules.iter().find(|m| m.id == id).with_context(|| format!("패키지에 '{id}' 모듈이 없습니다"))?;
    catalog::find(id).with_context(|| format!("알 수 없는 모듈: {id}"))?;
    let zip_path = source.join(&entry.file);
    let dest = SuitePaths::get().modules_dir().join(id);
    let staging = SuitePaths::get().modules_dir().join(format!(".{id}.staging"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;

    let mut zip = zip::ZipArchive::new(std::fs::File::open(&zip_path).with_context(|| format!("열기 실패: {}", zip_path.display()))?)?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        let Some(rel) = f.enclosed_name() else { continue };
        let out = staging.join(rel);
        if f.is_dir() {
            std::fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::io::copy(&mut f, &mut std::fs::File::create(&out)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = f.unix_mode() {
                let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode));
            }
        }
    }
    // 실행 중인 모듈이면 교체가 실패할 수 있으므로 옛 폴더를 옆으로 옮긴 뒤 바꾼다
    if dest.exists() {
        let old = SuitePaths::get().modules_dir().join(format!(".{id}.old-{}", std::process::id()));
        std::fs::rename(&dest, &old).context("모듈이 실행 중이면 닫고 다시 시도하세요")?;
        let _ = std::fs::remove_dir_all(&old);
    }
    std::fs::rename(&staging, &dest)?;

    let mut inst = Installed::load();
    inst.mark(id, &entry.version, "package");
    inst.save()?;
    Ok(entry.version.clone())
}

pub fn uninstall(id: &str) -> Result<()> {
    if id == "hub" {
        bail!("허브는 제거할 수 없습니다");
    }
    let dir = SuitePaths::get().modules_dir().join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).context("모듈이 실행 중이면 닫고 다시 시도하세요")?;
    } else if let Some(def) = catalog::find(id) {
        // 번들 배포: 허브 옆의 실행 파일 삭제
        let exe = SuitePaths::get().exe_dir.join(def.exe_file());
        if exe.exists() {
            std::fs::remove_file(&exe).context("모듈이 실행 중이면 닫고 다시 시도하세요")?;
        }
    }
    let mut inst = Installed::load();
    inst.modules.remove(id);
    inst.save()?;
    Ok(())
}

/// 설치된 모듈 중 원본에 새 버전이 있는 것.
pub fn updates(source: &Path) -> Result<Vec<(String, String, String)>> {
    let index = read_index(source)?;
    let inst = Installed::load();
    Ok(index
        .modules
        .iter()
        .filter_map(|e| {
            let cur = inst.modules.get(&e.id)?;
            version_newer(&e.version, &cur.version).then(|| (e.id.clone(), cur.version.clone(), e.version.clone()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions() {
        assert!(version_newer("0.10.0", "0.9.9"));
        assert!(!version_newer("0.1.0", "0.1.0"));
        assert!(version_newer("1.0.0", "0.99"));
    }
}
