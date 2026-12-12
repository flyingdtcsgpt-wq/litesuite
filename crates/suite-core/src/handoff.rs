//! 모듈 실행 규약.
//!
//! 모든 모듈은 다음 인자를 같은 의미로 받는다.
//!
//! | 인자 | 의미 |
//! |---|---|
//! | `파일...` | 처리/열기 대상 파일 |
//! | `--basket` | 공용 작업 바구니의 파일을 대상에 추가 |
//! | `--from <id>` | 어느 모듈이 보냈는지(화면에 출처 표시용) |
//! | `--collect <동작> <파일>` | 탐색기 다중 선택 모으기(아래 [`collect`]) |
//!
//! 그 외 하위 명령(`compress`, `merge` …)은 모듈마다 정의한다.

use crate::{basket::Basket, registry, SuitePaths};
use anyhow::{anyhow, Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Default, Clone)]
pub struct LaunchArgs {
    /// 하위 명령이 아닌 나머지 인자(파일 경로 등).
    pub positional: Vec<OsString>,
    pub from: Option<String>,
    pub use_basket: bool,
    /// `--collect <verb>` 로 받은 동작.
    pub collect_verb: Option<String>,
}

impl LaunchArgs {
    /// 공용 플래그만 뽑아내고 나머지는 positional 로 남긴다.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> LaunchArgs {
        let mut out = LaunchArgs::default();
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            match a.to_str() {
                Some("--basket") => out.use_basket = true,
                Some("--from") => out.from = it.next().map(|s| s.to_string_lossy().into_owned()),
                Some("--collect") => out.collect_verb = it.next().map(|s| s.to_string_lossy().into_owned()),
                _ => out.positional.push(a),
            }
        }
        out
    }

    pub fn from_env() -> LaunchArgs {
        LaunchArgs::parse(std::env::args_os().skip(1))
    }

    /// positional 중 실제 존재하는 경로 + (요청 시) 바구니 파일.
    pub fn files(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> =
            self.positional.iter().map(PathBuf::from).filter(|p| p.exists()).collect();
        if self.use_basket {
            for p in Basket::load().paths() {
                if p.exists() && !v.contains(&p) {
                    v.push(p);
                }
            }
        }
        v
    }
}

/// 다른 모듈을 독립 프로세스로 실행(부모와 분리, 기다리지 않음).
pub fn launch(module_id: &str, args: &[OsString]) -> Result<()> {
    let exe = registry::find_exe(module_id)
        .ok_or_else(|| anyhow!("'{module_id}' 모듈이 설치되어 있지 않습니다. 허브에서 설치하세요."))?;
    spawn_detached(&exe, args)
}

/// 파일을 다른 모듈로 보낸다: `<module> --from <self> 파일...`
pub fn send_files(module_id: &str, from: &str, files: &[PathBuf]) -> Result<()> {
    let mut args: Vec<OsString> = vec!["--from".into(), from.into()];
    args.extend(files.iter().map(|p| p.as_os_str().to_os_string()));
    launch(module_id, &args)
}

/// 하위 명령을 붙여 보낸다: `<module> <sub> --from <self> 파일...`
pub fn send_files_with(module_id: &str, sub: &str, from: &str, files: &[PathBuf]) -> Result<()> {
    let mut args: Vec<OsString> = vec![sub.into(), "--from".into(), from.into()];
    args.extend(files.iter().map(|p| p.as_os_str().to_os_string()));
    launch(module_id, &args)
}

pub fn spawn_detached(exe: &Path, args: &[OsString]) -> Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().with_context(|| format!("실행 실패: {}", exe.display()))?;
    Ok(())
}

/// 앱 종료 직후 동기화를 별도 단명 프로세스로 넘긴다(앱은 즉시 닫힘).
/// `lite-hub sync --scope <scope> --quiet`
pub fn spawn_background_sync(scope: &str) -> Result<()> {
    if !crate::sync::SyncSettings::load().is_configured() {
        return Ok(());
    }
    launch("hub", &["sync".into(), "--scope".into(), scope.into(), "--quiet".into()])
}

/// 탐색기 다중 선택 모으기.
///
/// 탐색기는 정적 우클릭 메뉴에서 선택한 파일마다 프로세스를 하나씩 띄운다.
/// 각 프로세스는 `collect/<verb>.lst`에 자기 경로를 덧붙이고, 처음 잠금을 잡은
/// "대표" 프로세스만 목록이 잠잠해질 때까지(350ms) 기다렸다가 전체를 받아 처리한다.
///
/// 반환: 대표이면 `Some(모든 경로)`, 나머지는 `None`(즉시 종료하면 됨).
pub fn collect(verb: &str, path: &Path) -> Result<Option<Vec<PathBuf>>> {
    let dir = SuitePaths::get().collect_dir();
    let safe: String = verb.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    let list = dir.join(format!("{safe}.lst"));
    let leader = dir.join(format!("{safe}.leader"));

    append_line(&list, path)?;

    let is_leader = |l: &Path| {
        std::fs::OpenOptions::new().write(true).create_new(true).open(l).is_ok()
    };
    let mut leading = is_leader(&leader);
    if !leading {
        // 대표가 비정상 종료했으면(10초 경과) 대신 맡는다.
        let stale = std::fs::metadata(&leader)
            .and_then(|m| m.modified())
            .map(|t| SystemTime::now().duration_since(t).unwrap_or_default() > Duration::from_secs(10))
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(&leader);
            leading = is_leader(&leader);
        }
    }
    if !leading {
        return Ok(None);
    }

    // 목록 크기가 350ms 동안 변하지 않을 때까지 대기(최대 5초).
    let start = Instant::now();
    let mut last_len = u64::MAX;
    let mut stable_since = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let len = std::fs::metadata(&list).map(|m| m.len()).unwrap_or(0);
        if len != last_len {
            last_len = len;
            stable_since = Instant::now();
        } else if stable_since.elapsed() >= Duration::from_millis(350) {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    let taken = dir.join(format!("{safe}.{}.taken", std::process::id()));
    std::fs::rename(&list, &taken).context("모은 목록 이동 실패")?;
    let _ = std::fs::remove_file(&leader);
    let text = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);

    let mut out: Vec<PathBuf> = vec![];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let p = PathBuf::from(line);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(Some(out))
}

fn append_line(list: &Path, path: &Path) -> Result<()> {
    use std::io::Write;
    let abs = std::fs::canonicalize(path).map(crate::basket::strip_verbatim).unwrap_or_else(|_| path.to_path_buf());
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(list)?;
    // 한 번의 write 호출로 줄 전체를 쓴다(append 모드에서 줄 단위로 섞이지 않음).
    f.write_all(format!("{}\n", abs.display()).as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_flags() {
        let a = LaunchArgs::parse(
            ["merge", "--from", "view", "a.pdf", "--basket"].iter().map(OsString::from),
        );
        assert_eq!(a.from.as_deref(), Some("view"));
        assert!(a.use_basket);
        assert_eq!(a.positional, vec![OsString::from("merge"), OsString::from("a.pdf")]);
    }
}

#[cfg(test)]
mod collect_tests {
    use super::*;

    /// 탐색기가 파일마다 프로세스를 띄우는 상황을 스레드로 흉내: 대표 하나만 전체 목록을 받는다.
    #[test]
    fn collect_gathers_all_into_one_leader() {
        let home = std::env::temp_dir().join(format!("litesuite-collect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::env::set_var("LITESUITE_HOME", &home);
        let files: Vec<PathBuf> = (0..6).map(|i| home.join(format!("f{i}.txt"))).collect();
        std::fs::create_dir_all(&home).unwrap();
        for f in &files {
            std::fs::write(f, "x").unwrap();
        }
        let handles: Vec<_> = files
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, f)| {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(i as u64 * 30));
                    collect("compress", &f).unwrap()
                })
            })
            .collect();
        let results: Vec<Option<Vec<PathBuf>>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let leaders: Vec<&Vec<PathBuf>> = results.iter().flatten().collect();
        assert_eq!(leaders.len(), 1, "대표는 하나");
        assert_eq!(leaders[0].len(), 6, "{:?}", leaders[0]);
        let _ = std::fs::remove_dir_all(&home);
    }
}
