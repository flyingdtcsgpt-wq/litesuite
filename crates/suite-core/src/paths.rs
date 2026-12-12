//! 데이터 폴더 규약.
//!
//! ```text
//! <root>/
//!   config/      동기화 O  모듈별 설정(JSON), modules.json(설치 목록)
//!   presets/     동기화 O  모듈별 프리셋
//!   workspace/   동기화 O  메모·워크스페이스 문서(.md/.json) — 위치 변경 가능
//!   local/       동기화 X  기기 전용 설정(sync.json), 동기화 상태, 잠금
//!   engines/     동기화 X  공용 엔진(pdfium, ffmpeg)
//!   modules/     동기화 X  허브가 설치한 모듈 실행 파일
//!   collect/     동기화 X  탐색기 다중 선택 모으기용 임시 목록
//!   trash/       동기화 X  동기화로 지워진 파일의 보관함
//!   basket.json  동기화 X  공용 작업 바구니
//! ```
//!
//! 루트 결정 순서: 환경변수 `LITESUITE_HOME` → 실행 파일 옆 `portable.flag`가 있으면
//! 실행 폴더의 `data/` → OS 기본 데이터 폴더(`%APPDATA%\LiteSuite`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct SuitePaths {
    /// 데이터 루트.
    pub root: PathBuf,
    /// 현재 실행 파일이 있는 폴더(번들 모듈 탐색에 사용).
    pub exe_dir: PathBuf,
    /// 포터블 모드 여부.
    pub portable: bool,
}

static PATHS: OnceLock<SuitePaths> = OnceLock::new();

impl SuitePaths {
    /// 프로세스 전역 경로(처음 호출 시 결정).
    pub fn get() -> &'static SuitePaths {
        PATHS.get_or_init(Self::detect)
    }

    fn detect() -> SuitePaths {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        if let Some(home) = std::env::var_os("LITESUITE_HOME") {
            return SuitePaths { root: PathBuf::from(home), exe_dir, portable: false };
        }
        if exe_dir.join("portable.flag").exists() {
            return SuitePaths { root: exe_dir.join("data"), exe_dir, portable: true };
        }
        let base = dirs::data_dir().unwrap_or_else(|| exe_dir.clone());
        SuitePaths { root: base.join("LiteSuite"), exe_dir, portable: false }
    }

    fn dir(&self, name: &str) -> PathBuf {
        let p = self.root.join(name);
        let _ = std::fs::create_dir_all(&p);
        p
    }

    pub fn config_dir(&self) -> PathBuf { self.dir("config") }
    pub fn presets_dir(&self) -> PathBuf { self.dir("presets") }
    pub fn local_dir(&self) -> PathBuf { self.dir("local") }
    pub fn engines_dir(&self) -> PathBuf { self.dir("engines") }
    pub fn modules_dir(&self) -> PathBuf { self.dir("modules") }
    pub fn collect_dir(&self) -> PathBuf { self.dir("collect") }
    pub fn trash_dir(&self) -> PathBuf { self.dir("trash") }
    pub fn basket_file(&self) -> PathBuf { self.root.join("basket.json") }

    /// 워크스페이스 폴더. `local/workspace.json`의 `path`로 바꿀 수 있다
    /// (예: 문서 폴더). 기본값은 `<root>/workspace`.
    pub fn workspace_dir(&self) -> PathBuf {
        #[derive(serde::Deserialize)]
        struct W { path: PathBuf }
        let custom = std::fs::read(self.root.join("local").join("workspace.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<W>(&b).ok())
            .map(|w| w.path);
        let p = custom.unwrap_or_else(|| self.root.join("workspace"));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    pub fn set_workspace_dir(&self, path: &Path) -> anyhow::Result<()> {
        crate::fsutil::write_json(
            &self.local_dir().join("workspace.json"),
            &serde_json::json!({ "path": path }),
        )
    }
}

/// 이 기기의 이름(동기화 충돌 사본·잠금 표기용).
pub fn device_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return v.trim().to_string();
            }
        }
    }
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "this-pc".into())
}
