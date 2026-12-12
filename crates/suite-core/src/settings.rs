//! 모듈별 설정(`config/<id>.json`)과 프리셋(`presets/<id>/<이름>.json`). 둘 다 동기화 대상.

use crate::{fsutil, SuitePaths};
use anyhow::Result;
use serde::{de::DeserializeOwned, Serialize};
use std::path::PathBuf;

pub fn load<T: DeserializeOwned + Default>(module_id: &str) -> T {
    fsutil::read_json_or_default(&SuitePaths::get().config_dir().join(format!("{module_id}.json")))
}

pub fn save<T: Serialize>(module_id: &str, value: &T) -> Result<()> {
    fsutil::write_json(&SuitePaths::get().config_dir().join(format!("{module_id}.json")), value)
}

fn preset_dir(module_id: &str) -> PathBuf {
    let d = SuitePaths::get().presets_dir().join(module_id);
    let _ = std::fs::create_dir_all(&d);
    d
}

/// 파일 이름으로 쓸 수 없는 문자를 바꾼다.
pub fn sanitize_name(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| if r#"\/:*?"<>|"#.contains(c) || c.is_control() { '_' } else { c })
        .collect();
    if s.is_empty() { "이름없음".into() } else { s }
}

pub fn list_presets(module_id: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(preset_dir(module_id))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let p = e.path();
                    (fsutil::ext_lower(&p) == "json")
                        .then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
                        .flatten()
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| fsutil::natural_cmp(a, b));
    v
}

pub fn load_preset<T: DeserializeOwned>(module_id: &str, name: &str) -> Result<T> {
    fsutil::read_json(&preset_dir(module_id).join(format!("{}.json", sanitize_name(name))))
}

pub fn save_preset<T: Serialize>(module_id: &str, name: &str, value: &T) -> Result<()> {
    fsutil::write_json(&preset_dir(module_id).join(format!("{}.json", sanitize_name(name))), value)
}

pub fn delete_preset(module_id: &str, name: &str) -> Result<()> {
    std::fs::remove_file(preset_dir(module_id).join(format!("{}.json", sanitize_name(name))))?;
    Ok(())
}
