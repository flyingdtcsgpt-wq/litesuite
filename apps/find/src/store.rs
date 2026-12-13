//! 설정과 색인 보관 파일.

use crate::index::Index;
use crate::scan::{Progress, ScanOpts};
use crate::search::{Opts, Sort};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use suite_core::SuitePaths;

pub const ID: &str = "find";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 찾을 곳. 비어 있으면 알아서(Windows: 고정 드라이브 전부).
    /// 경로는 이 PC에서만 뜻이 있으므로 동기화되는 설정 파일에는 넣지 않는다([`Places`]).
    #[serde(skip)]
    pub roots: Vec<PathBuf>,
    /// 색인에서 뺄 폴더(이것도 이 PC에만 둔다)
    #[serde(skip)]
    pub excludes: Vec<PathBuf>,
    /// 휴지통도 색인에 넣기
    pub trash: bool,
    pub opts: Opts,
    pub sort: Sort,
    /// 창을 열 때, 색인이 이보다 오래됐으면 새로 만든다(분)
    pub refresh_minutes: u32,
    /// 열 너비: 이름, 크기, 날짜(위치는 남는 자리)
    pub widths: [f32; 3],
}

impl Default for Settings {
    fn default() -> Self {
        Settings { roots: vec![], excludes: vec![], trash: true, opts: Opts::default(), sort: Sort::default(), refresh_minutes: 1, widths: [360.0, 90.0, 140.0] }
    }
}

/// 이 PC에서만 뜻이 있는 설정. `config/`(동기화됨)가 아니라 `local/find/places.json`에 둔다.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Places {
    roots: Vec<PathBuf>,
    excludes: Vec<PathBuf>,
}

fn places_path() -> PathBuf {
    SuitePaths::get().local_dir().join(ID).join("places.json")
}

impl Settings {
    pub fn load() -> Settings {
        let mut s: Settings = suite_core::settings::load(ID);
        let places: Places = suite_core::fsutil::read_json_or_default(&places_path());
        s.roots = places.roots;
        s.excludes = places.excludes;
        s
    }

    pub fn save(&self) {
        let _ = suite_core::settings::save(ID, self);
        let _ = suite_core::fsutil::write_json(&places_path(), &Places { roots: self.roots.clone(), excludes: self.excludes.clone() });
    }

    pub fn scan_opts(&self) -> ScanOpts {
        ScanOpts { roots: self.roots.clone(), excludes: self.excludes.clone(), trash: self.trash, bins: None, threads: 0, gentle: false }
    }
}

/// 색인을 내려 두는 곳(이 PC 전용, 동기화하지 않는다).
pub fn cache_path() -> PathBuf {
    SuitePaths::get().local_dir().join(ID).join("index.bin")
}

/// 지난번에 내려 둔 색인. 없거나, 깨졌거나, 다른 PC의 것이면 None.
pub fn load_cache() -> Option<Index> {
    let ix = Index::load(&cache_path()).ok()?;
    (ix.meta.device == suite_core::paths::device_name()).then_some(ix)
}

/// 색인을 새로 만들어 내려 둔다.
pub fn rebuild(opts: &ScanOpts, progress: &Progress) -> Result<Index> {
    let ix = crate::scan::build(opts, progress)?;
    // 저장이 안 돼도(디스크가 찼거나 읽기 전용) 이번 실행에서는 쓸 수 있다
    let _ = ix.save(&cache_path());
    Ok(ix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_stay_out_of_the_synced_settings() {
        let s = Settings { roots: vec![PathBuf::from("/data")], excludes: vec![PathBuf::from("/data/tmp")], refresh_minutes: 10, ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("roots") && !json.contains("excludes") && !json.contains("/data"), "{json}");
        // 다른 PC에서 온 설정 파일에 경로가 들어 있어도 읽지 않는다
        let back: Settings = serde_json::from_str(r#"{"roots":["/old"],"excludes":["/old/x"],"refresh_minutes":10}"#).unwrap();
        assert!(back.roots.is_empty() && back.excludes.is_empty());
        assert_eq!(back.refresh_minutes, 10);
        // 이 PC의 경로는 따로 적는다
        let places = serde_json::to_string(&Places { roots: s.roots.clone(), excludes: s.excludes.clone() }).unwrap();
        let places: Places = serde_json::from_str(&places).unwrap();
        assert_eq!((places.roots, places.excludes), (s.roots, s.excludes));
    }
}
