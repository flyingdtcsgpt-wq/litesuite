//! 모듈 패키지 설치·제거·업데이트.
//!
//! 패키지 원본은 "폴더"다(로컬·NAS·USB·공유 폴더). 그 안의 `index.json`:
//! ```json
//! { "suite_version": "0.1.0",
//!   "modules": [ { "id": "zip", "version": "0.1.0", "file": "lite-zip-0.1.0.zip", "sha256": "…" } ] }
//! ```
//! 각 zip에는 모듈 실행 파일이 들어 있고, `<root>/modules/<id>/`에 풀린다.
//! `sha256`이 있으면 설치 전에 확인한다(USB·NAS로 옮기다 깨진 파일을 실행 파일로 풀지 않도록).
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
    /// 패키지 zip의 SHA-256(16진수). 옛 index.json에는 없을 수 있다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// 패키지 파일이 index.json에 적힌 해시와 같은지 확인한다(해시가 없으면 통과).
pub fn verify_package(zip_path: &Path, entry: &IndexEntry) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let Some(want) = entry.sha256.as_deref().map(str::trim).filter(|h| !h.is_empty()) else { return Ok(()) };
    let mut f = std::fs::File::open(zip_path).with_context(|| format!("열기 실패: {}", zip_path.display()))?;
    let (mut hasher, mut buf) = (Sha256::new(), vec![0u8; 256 << 10]);
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !got.eq_ignore_ascii_case(want) {
        bail!("패키지 파일이 손상되었습니다(SHA-256 불일치): {}. 패키지 폴더를 다시 복사하세요.", entry.file);
    }
    Ok(())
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
    verify_package(&zip_path, entry)?;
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

/// 설치하다 중단됐거나 실행 중이라 못 지운 임시 폴더(`.<id>.staging`, `.<id>.old-<pid>`)를 치운다.
/// 허브를 열 때 한 번 부른다. 아직 쓰는 중이라 못 지우는 것은 다음 기회에 지운다.
pub fn cleanup_stale() -> usize {
    let Ok(rd) = std::fs::read_dir(SuitePaths::get().modules_dir()) else { return 0 };
    rd.filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with('.') && (name.ends_with(".staging") || name.contains(".old-"))
        })
        .filter(|e| std::fs::remove_dir_all(e.path()).is_ok())
        .count()
}

/// 원본에는 있는데 이 기기에 없는(패키지로도, 번들로도 없는) 모듈.
pub fn missing(source: &Path) -> Result<Vec<(String, String)>> {
    let index = read_index(source)?;
    let inst = Installed::load();
    Ok(index
        .modules
        .iter()
        .filter(|e| catalog::find(&e.id).is_some_and(|m| m.implemented))
        .filter(|e| !inst.modules.contains_key(&e.id) && suite_core::registry::find_exe(&e.id).is_none())
        .map(|e| (e.id.clone(), e.version.clone()))
        .collect())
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

/// 폴더 하나가 차지하는 크기와 파일 수(하위 폴더 포함). 없는 폴더는 0.
pub fn dir_usage(dir: &Path) -> (u64, u64) {
    let Ok(rd) = std::fs::read_dir(dir) else { return (0, 0) };
    let (mut bytes, mut files) = (0, 0);
    for e in rd.filter_map(|e| e.ok()) {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            let (b, f) = dir_usage(&e.path());
            bytes += b;
            files += f;
        } else if ft.is_file() {
            bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
            files += 1;
        }
    }
    (bytes, files)
}

/// 데이터 폴더에서 자리를 차지하는 것들: (이름, 설명, 폴더, 비워도 되는지).
pub fn storage_areas() -> Vec<(&'static str, &'static str, PathBuf, bool)> {
    let p = SuitePaths::get();
    vec![
        ("휴지통", "메모·워크스페이스에서 지운 것, 동기화가 덮어쓴 옛 사본", p.trash_dir(), true),
        ("공용 엔진", "PDFium·FFmpeg·libmpv", p.engines_dir(), false),
        ("모듈", "허브가 패키지로 설치한 모듈", p.modules_dir(), false),
        ("이 기기 전용 자료", "서명·캐시·파일 검색 색인·동기화 상태", p.local_dir(), false),
        ("워크스페이스", "문서·달력·마인드맵·가계부(동기화 대상)", p.workspace_dir(), false),
    ]
}

/// 폴더 안을 비운다(폴더 자체는 남김). 지운 바이트 수.
pub fn empty_dir(dir: &Path) -> Result<u64> {
    let before = dir_usage(dir).0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let path = e.path();
            let r = if e.file_type().map(|t| t.is_dir()).unwrap_or(false) { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            r.with_context(|| format!("지우지 못했습니다: {}", path.display()))?;
        }
    }
    Ok(before.saturating_sub(dir_usage(dir).0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_and_empty() {
        let d = std::env::temp_dir().join(format!("ls-hub-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("x.bin"), [0u8; 100]).unwrap();
        std::fs::write(d.join("a/b/y.bin"), [0u8; 50]).unwrap();
        assert_eq!(dir_usage(&d), (150, 2));
        assert_eq!(dir_usage(&d.join("없음")), (0, 0));
        assert_eq!(empty_dir(&d).unwrap(), 150);
        assert!(d.is_dir());
        assert_eq!(dir_usage(&d), (0, 0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn damaged_package_is_refused() {
        let d = std::env::temp_dir().join(format!("ls-hub-pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let zip = d.join("lite-zip-0.1.0.zip");
        std::fs::write(&zip, b"package bytes").unwrap();
        let wrong = "0".repeat(64);
        let real: String = {
            use sha2::{Digest, Sha256};
            Sha256::digest(b"package bytes").iter().map(|b| format!("{b:02x}")).collect()
        };
        let entry = |h: Option<&str>| IndexEntry { id: "zip".into(), version: "0.1.0".into(), file: "lite-zip-0.1.0.zip".into(), sha256: h.map(String::from) };
        assert!(verify_package(&zip, &entry(None)).is_ok(), "옛 index.json(해시 없음)은 그대로 설치된다");
        assert!(verify_package(&zip, &entry(Some(&real.to_uppercase()))).is_ok());
        assert!(verify_package(&zip, &entry(Some(&wrong))).is_err());
        // 한 바이트만 달라져도 거부
        std::fs::write(&zip, b"package bytez").unwrap();
        let err = verify_package(&zip, &entry(Some(&real))).unwrap_err();
        assert!(format!("{err:#}").contains("SHA-256"), "{err:#}");
        // 해시가 없는 옛 형식도 읽히고, 다시 쓸 때 빈 필드를 만들지 않는다
        let ix: Index = serde_json::from_str(r#"{"modules":[{"id":"zip","version":"0.1.0","file":"a.zip"}]}"#).unwrap();
        assert!(ix.modules[0].sha256.is_none() && !serde_json::to_string(&ix).unwrap().contains("sha256"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn versions() {
        assert!(version_newer("0.10.0", "0.9.9"));
        assert!(!version_newer("0.1.0", "0.1.0"));
        assert!(version_newer("1.0.0", "0.99"));
    }
}
