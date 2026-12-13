//! 확장자 연결·탐색기 우클릭 메뉴(현재 사용자 HKCU, 관리자 권한 불필요).
//!
//! Windows 10 이후로 "기본 앱"은 프로그램이 직접 바꿀 수 없다(사용자 선택 보호).
//! 그래서 `연결 프로그램` 목록에 등록(OpenWithProgids)까지만 하고, 기본 앱 지정은
//! Windows 설정 화면을 열어 사용자가 고르게 한다.

use crate::packages::HubSettings;
use anyhow::Result;
use std::path::PathBuf;
use suite_core::{catalog, registry};

/// HKCU\Software\Classes 아래에 쓸 키 하나.
#[derive(Debug, Clone)]
pub struct RegKey {
    pub path: String,
    /// (값 이름(None=기본값), 문자열 값)
    pub values: Vec<(Option<String>, String)>,
}

pub struct Plan {
    pub keys: Vec<RegKey>,
    /// 제거 시 통째로 지울 키
    pub owned_roots: Vec<String>,
    /// 제거 시 지울 값(OpenWithProgids의 항목)
    pub owned_values: Vec<(String, String)>,
    pub missing: Vec<String>,
}

fn quote(p: &std::path::Path) -> String {
    format!("\"{}\"", p.display())
}

/// 선택된 연결로 레지스트리 계획을 만든다.
pub fn plan(settings: &HubSettings) -> Plan {
    let mut p = Plan { keys: vec![], owned_roots: vec![], owned_values: vec![], missing: vec![] };
    for m in catalog::MODULES.iter().filter(|m| m.implemented) {
        let exe: Option<PathBuf> = registry::find_exe(m.id);
        let wants_open = settings.assoc_open.iter().any(|i| i == m.id) && !m.open_exts.is_empty();
        let verbs: Vec<_> = m.verbs.iter().filter(|v| settings.assoc_verbs.iter().any(|k| k == v.key)).collect();
        if !wants_open && verbs.is_empty() {
            continue;
        }
        let Some(exe) = exe else {
            p.missing.push(m.name.to_string());
            continue;
        };
        if wants_open {
            let progid = format!("LiteSuite.{}", m.id);
            p.keys.push(RegKey { path: progid.clone(), values: vec![(None, format!("LiteSuite {}", m.name))] });
            p.keys.push(RegKey { path: format!("{progid}\\DefaultIcon"), values: vec![(None, format!("{},0", quote(&exe)))] });
            p.keys.push(RegKey { path: format!("{progid}\\shell\\open\\command"), values: vec![(None, format!("{} \"%1\"", quote(&exe)))] });
            p.owned_roots.push(progid.clone());
            for ext in m.open_exts {
                let k = format!(".{ext}\\OpenWithProgids");
                p.keys.push(RegKey { path: k.clone(), values: vec![(Some(progid.clone()), String::new())] });
                p.owned_values.push((k, progid.clone()));
            }
        }
        for v in verbs {
            // (키, 고른 것이 들어가는 자리). 폴더 안 빈 곳에서는 %1이 아니라 %V가 그 폴더다.
            let mut targets: Vec<(String, &str)> = vec![];
            if v.exts.is_empty() {
                targets.push((format!("*\\shell\\{}", v.key), "%1"));
                targets.push((format!("Directory\\shell\\{}", v.key), "%1"));
            } else if v.exts == catalog::FOLDER_ONLY {
                targets.push((format!("Directory\\shell\\{}", v.key), "%1"));
                targets.push((format!("Directory\\Background\\shell\\{}", v.key), "%V"));
            } else {
                targets.extend(v.exts.iter().map(|e| (format!("SystemFileAssociations\\.{e}\\shell\\{}", v.key), "%1")));
            }
            for (t, what) in targets {
                p.keys.push(RegKey {
                    path: t.clone(),
                    values: vec![(Some("MUIVerb".into()), v.label.to_string()), (Some("Icon".into()), quote(&exe)), (Some("MultiSelectModel".into()), "Player".into())],
                });
                p.keys.push(RegKey { path: format!("{t}\\command"), values: vec![(None, format!("{} {} \"{what}\"", quote(&exe), v.args))] });
                p.owned_roots.push(t);
            }
        }
    }
    p
}

/// .reg 파일 내용(검토·수동 적용용). UTF-16LE로 저장해야 regedit가 한글을 읽는다.
pub fn to_reg_text(plan: &Plan) -> String {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::from("Windows Registry Editor Version 5.00\r\n\r\n");
    for k in &plan.keys {
        out.push_str(&format!("[HKEY_CURRENT_USER\\Software\\Classes\\{}]\r\n", k.path));
        for (name, val) in &k.values {
            match name {
                None => out.push_str(&format!("@=\"{}\"\r\n", esc(val))),
                Some(n) => out.push_str(&format!("\"{}\"=\"{}\"\r\n", esc(n), esc(val))),
            }
        }
        out.push_str("\r\n");
    }
    out
}

pub fn write_reg_file(plan: &Plan, path: &std::path::Path) -> Result<()> {
    let text = to_reg_text(plan);
    let mut bytes = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

/// 레지스트리에 적용(Windows). 먼저 이전 LiteSuite 항목을 지운 뒤 새로 쓴다.
#[cfg(windows)]
pub fn apply(settings: &HubSettings) -> Result<String> {
    use winreg::enums::*;
    remove_all()?;
    let p = plan(settings);
    let classes = winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Software\\Classes", KEY_ALL_ACCESS)?;
    for k in &p.keys {
        let (key, _) = classes.create_subkey(&k.path)?;
        for (name, val) in &k.values {
            key.set_value(name.as_deref().unwrap_or(""), val)?;
        }
    }
    // 제거할 때 쓰도록 우리가 만든 항목을 기록
    let record = serde_json::json!({ "roots": p.owned_roots, "values": p.owned_values });
    suite_core::fsutil::write_json(&suite_core::SuitePaths::get().local_dir().join("assoc.json"), &record)?;
    notify_shell();
    let mut msg = format!("{}개 항목을 등록했습니다.", p.keys.len());
    if !p.missing.is_empty() {
        msg.push_str(&format!(" (설치 안 됨: {})", p.missing.join(", ")));
    }
    Ok(msg)
}

#[cfg(windows)]
pub fn remove_all() -> Result<()> {
    use winreg::enums::*;
    #[derive(serde::Deserialize, Default)]
    struct Rec { roots: Vec<String>, values: Vec<(String, String)> }
    let rec: Rec = suite_core::fsutil::read_json_or_default(&suite_core::SuitePaths::get().local_dir().join("assoc.json"));
    let classes = winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Software\\Classes", KEY_ALL_ACCESS)?;
    for r in &rec.roots {
        let _ = classes.delete_subkey_all(r);
    }
    for (k, v) in &rec.values {
        if let Ok(key) = classes.open_subkey_with_flags(k, KEY_ALL_ACCESS) {
            let _ = key.delete_value(v);
        }
    }
    let _ = std::fs::remove_file(suite_core::SuitePaths::get().local_dir().join("assoc.json"));
    notify_shell();
    Ok(())
}

#[cfg(windows)]
fn notify_shell() {
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
}

#[cfg(windows)]
pub fn open_default_apps_settings() {
    let _ = std::process::Command::new("cmd").args(["/C", "start", "ms-settings:defaultapps"]).spawn();
}

#[cfg(not(windows))]
pub fn apply(_settings: &HubSettings) -> Result<String> {
    anyhow::bail!("확장자 연결은 Windows에서만 적용됩니다. '.reg로 내보내기'로 내용을 확인할 수 있습니다.")
}

#[cfg(not(windows))]
pub fn remove_all() -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn open_default_apps_settings() {}
