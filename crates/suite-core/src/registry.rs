//! 설치된 모듈 목록(`config/modules.json`, 동기화 대상)과 실행 파일 찾기.
//!
//! 실행 파일 탐색 순서:
//! 1. `<root>/modules/<id>/<exe>` — 허브가 패키지로 설치한 모듈
//! 2. 현재 실행 파일과 같은 폴더 — 번들/포터블 배포, 개발 빌드(target/…)

use crate::{catalog, fsutil, SuitePaths};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Installed {
    /// 모듈 id → 설치 정보
    pub modules: BTreeMap<String, InstalledModule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledModule {
    pub version: String,
    pub installed_at: String,
    /// "package"(허브가 설치) | "bundled"(실행 폴더에 함께 배포)
    pub source: String,
}

impl Installed {
    fn file() -> PathBuf {
        SuitePaths::get().config_dir().join("modules.json")
    }
    pub fn load() -> Installed {
        fsutil::read_json_or_default(&Self::file())
    }
    pub fn save(&self) -> anyhow::Result<()> {
        fsutil::write_json(&Self::file(), self)
    }
    pub fn mark(&mut self, id: &str, version: &str, source: &str) {
        self.modules.insert(
            id.to_string(),
            InstalledModule {
                version: version.to_string(),
                installed_at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
                source: source.to_string(),
            },
        );
    }
}

/// 모듈 실행 파일의 실제 위치.
pub fn find_exe(id: &str) -> Option<PathBuf> {
    let def = catalog::find(id)?;
    let paths = SuitePaths::get();
    let file = def.exe_file();
    [paths.modules_dir().join(id).join(&file), paths.exe_dir.join(&file)]
        .into_iter()
        .find(|p| p.is_file())
}

/// 실행 폴더에 함께 배포된 모듈을 설치 목록에 등록(허브 첫 실행 시).
pub fn register_bundled() -> anyhow::Result<Vec<&'static str>> {
    let mut inst = Installed::load();
    let mut added = vec![];
    for m in catalog::MODULES.iter().filter(|m| m.implemented) {
        let bundled = SuitePaths::get().exe_dir.join(m.exe_file());
        if bundled.is_file() && !inst.modules.contains_key(m.id) {
            inst.mark(m.id, crate::SUITE_VERSION, "bundled");
            added.push(m.id);
        }
    }
    if !added.is_empty() {
        inst.save()?;
    }
    Ok(added)
}
