//! LiteSuite 중복 파일·일괄 정리기.
//! 내용이 같은 파일 찾기(크기→앞부분→전체 해시), 비슷한 이미지 찾기(차이 해시), 일괄 이름 바꾸기(미리보기·되돌리기).
//! 지울 때는 OS 휴지통으로 보낸다(바로 지우지 않음).
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-dedup --help`로 같은 글이 나온다).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod gui;
mod rename;
mod scan;
mod similar;

use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use suite_core::fsutil::human_size;
use suite_core::handoff::{self, LaunchArgs};

#[cfg(test)]
pub fn test_home() {
    // 테스트들이 같은 데이터 폴더를 쓰도록(SuitePaths는 처음 한 번만 정해진다)
    std::env::set_var("LITESUITE_HOME", std::env::temp_dir().join(format!("lite-dedup-home-{}", std::process::id())));
}

/// "10k", "5MB", "1.5g" → 바이트
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    let s = s.trim_end_matches('b').trim_end_matches('i');
    let (num, mul) = match s.chars().last()? {
        'k' => (&s[..s.len() - 1], 1u64 << 10),
        'm' => (&s[..s.len() - 1], 1 << 20),
        'g' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    let v: f64 = num.trim().parse().ok()?;
    (v >= 0.0).then_some((v * mul as f64) as u64)
}

fn cli(cmd: &str, rest: Vec<String>) -> Result<()> {
    let mut paths: Vec<PathBuf> = vec![];
    let mut opts = scan::ScanOpts::default();
    let mut threshold = 10u32;
    let mut rules = rename::Rules::default();
    let mut dry = false;
    let mut it = rest.into_iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} 다음에 값이 필요합니다"));
        match a.as_str() {
            "--min" => opts.min_size = parse_size(&val("--min")?).context("--min 크기를 읽을 수 없습니다")?,
            "--ext" => opts.exts = val("--ext")?.split(',').map(|e| e.trim().trim_start_matches('.').to_lowercase()).filter(|e| !e.is_empty()).collect(),
            "--hidden" => opts.include_hidden = true,
            "--threshold" => threshold = val("--threshold")?.parse().context("--threshold")?,
            "--template" => rules.template = val("--template")?,
            "--find" => rules.find = val("--find")?,
            "--replace" => rules.replace = val("--replace")?,
            "--regex" => rules.regex = true,
            "-i" => rules.ignore_case = true,
            "--start" => rules.start = val("--start")?.parse().context("--start")?,
            "--step" => rules.step = val("--step")?.parse().context("--step")?,
            "--pad" => rules.pad = val("--pad")?.parse().context("--pad")?,
            "--dry-run" => dry = true,
            s if s.starts_with("--") => bail!("모르는 옵션: {s}"),
            _ => paths.push(PathBuf::from(a)),
        }
    }
    let p = scan::Progress::default();
    match cmd {
        "dups" => {
            if paths.is_empty() {
                bail!("찾을 폴더를 주세요");
            }
            let files = scan::list_files(&paths, &opts, None, &p);
            let n = files.len();
            let groups = scan::find_duplicates(files, &p)?;
            for g in &groups {
                println!("== {} × {}개 (낭비 {})", human_size(g.size), g.files.len(), human_size(g.wasted()));
                for f in &g.files {
                    println!("  {}", f.path.display());
                }
            }
            let wasted: u64 = groups.iter().map(|g| g.wasted()).sum();
            println!("파일 {n}개 검사, 중복 묶음 {}개, 정리하면 {} 확보", groups.len(), human_size(wasted));
        }
        "similar" => {
            if paths.is_empty() {
                bail!("찾을 폴더를 주세요");
            }
            let files = scan::list_files(&paths, &opts, Some(suite_core::catalog::IMAGE_EXTS), &p);
            let (imgs, failed) = similar::hash_images(files, &p);
            let n = imgs.len();
            let groups = similar::group(imgs, threshold);
            for g in &groups {
                println!("== {}개", g.len());
                for i in g {
                    println!("  {}×{} {:>9}  {}", i.width, i.height, human_size(i.file.size), i.file.path.display());
                }
            }
            println!("이미지 {n}개 검사(읽지 못함 {failed}), 비슷한 묶음 {}개", groups.len());
        }
        "rename" => {
            if paths.is_empty() {
                bail!("바꿀 파일을 주세요");
            }
            let metas: Vec<rename::Meta> = paths.iter().map(|p| rename::Meta::read(p)).collect();
            let plan = rename::plan(&metas, &rules)?;
            for p in &plan {
                let from = p.from.file_name().unwrap_or_default().to_string_lossy();
                let to = p.to.file_name().unwrap_or_default().to_string_lossy();
                match &p.problem {
                    Some(e) => println!("✗ {from} → {to}  ({e})"),
                    None if p.changed() => println!("  {from} → {to}"),
                    None => println!("  {from} (그대로)"),
                }
            }
            if dry {
                println!("미리보기만 했습니다(--dry-run)");
            } else {
                println!("{}개 바꿈", rename::apply(&plan)?);
            }
        }
        "undo" => println!("{}개 되돌림", rename::undo_last()?),
        _ => unreachable!(),
    }
    Ok(())
}

const USAGE: &str = "\
lite-dedup — LiteSuite 중복 파일·이름 정리

  lite-dedup [폴더·파일...]                 창 열기(중복 찾기)

창 없이(명령줄):
  lite-dedup dups 폴더... [--min 10k] [--ext jpg,png] [--hidden]
                                          내용이 같은 파일 묶음을 보여 준다(지우지는 않는다)
  lite-dedup similar 폴더... [--threshold 10]
                                          비슷한 그림 묶음(숫자가 작을수록 엄격)
  lite-dedup rename --template \"여행_{n:3}_{taken:%Y%m%d}\" [--find A --replace B] [--regex] [-i]
                    [--start 1] [--dry-run] 파일...
                                          일괄 이름 바꾸기(--dry-run: 바꾸지 않고 결과만 보기)
  lite-dedup undo                         마지막 이름 바꾸기 되돌리기

탐색기 우클릭 메뉴용:
  lite-dedup --collect dups|rename 경로
";

fn main() {
    suite_core::help_if_asked("lite-dedup", USAGE);
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = raw.first().filter(|c| matches!(c.as_str(), "dups" | "similar" | "rename" | "undo")).cloned() {
        suite_core::attach_console();
        if let Err(e) = cli(&cmd, raw[1..].to_vec()) {
            eprintln!("오류: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    let args = LaunchArgs::from_env();
    let (files, tab) = if let Some(verb) = args.collect_verb.clone() {
        let Some(first) = args.positional.first() else { return };
        match handoff::collect(&verb, &PathBuf::from(first)) {
            Ok(Some(files)) => (files, if verb == "rename" { gui::Tab::Rename } else { gui::Tab::Dups }),
            _ => return,
        }
    } else {
        (args.files(), gui::Tab::Dups)
    };
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 중복·이름 정리",
        suite_ui::native_options("litesuite-dedup", [1100.0, 760.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(gui::App::new(&cc.egui_ctx, files, tab)))
        }),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        assert_eq!(super::parse_size("10k"), Some(10240));
        assert_eq!(super::parse_size("1.5MB"), Some(1572864));
        assert_eq!(super::parse_size("7"), Some(7));
        assert_eq!(super::parse_size("x"), None);
    }
}
