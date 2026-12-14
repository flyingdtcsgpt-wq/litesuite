#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-hub — LiteSuite 얇은 허브. 상주하지 않고, 필요할 때 열어서 관리하고 닫는다.
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-hub --help`로 같은 글이 나온다).

mod ai;
mod assoc;
mod engine;
mod gui;
mod packages;

use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use suite_core::{basket::Basket, catalog, engines, registry, sync, SuitePaths};

const USAGE: &str = "\
lite-hub — LiteSuite 허브(상주하지 않는다. 필요할 때 열어 관리하고 닫는다)

  lite-hub                                   관리 창

창 없이(명령줄):
  lite-hub status                            설치·엔진·동기화 상태
  lite-hub sync [--scope settings|presets|workspace] [--quiet]
  lite-hub engine status
  lite-hub engine install|remove pdfium|ffmpeg|mpv      (--gui 를 붙이면 창으로)
  lite-hub module list
  lite-hub module install <id> [--from 폴더]   패키지 원본에서 설치(받은 파일의 SHA-256을 확인한다)
  lite-hub module uninstall <id>
  lite-hub module update [--from 폴더]         새 버전이 있는 모듈을 모두 올린다
  lite-hub assoc apply | remove | export 연결.reg
  lite-hub basket list | add 파일... | clear
  lite-hub ai organize <녹음> --out <결과.md> [--notes <메모>] [--label 이름]
                                             녹음을 받아쓰고 정리한다(메모장의 AI로 정리가 부른다)
";

fn main() {
    suite_core::help_if_asked("lite-hub", USAGE);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let _ = registry::register_bundled();
    if args.is_empty() {
        gui::run(gui::Tab::Modules);
        return;
    }
    // 엔진 설치를 창으로(PDF 뷰어의 "엔진 설치" 버튼에서 호출)
    if args.iter().any(|a| a == "--gui") && args.first().map(String::as_str) == Some("engine") {
        gui::run(gui::Tab::Engines);
        return;
    }
    let quiet = args.iter().any(|a| a == "--quiet");
    if !quiet {
        suite_core::attach_console();
    }
    if let Err(e) = cli(&args, quiet) {
        if !quiet {
            eprintln!("오류: {e:#}");
        }
        std::process::exit(1);
    }
}

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn cli(args: &[String], quiet: bool) -> Result<()> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["status", ..] => {
            let p = SuitePaths::get();
            println!("데이터 폴더: {}{}", p.root.display(), if p.portable { " (포터블)" } else { "" });
            let inst = registry::Installed::load();
            for m in catalog::MODULES {
                let state = match (inst.modules.get(m.id), m.implemented) {
                    (Some(i), _) => format!("설치됨 {} ({})", i.version, i.source),
                    (None, true) => "설치 가능".into(),
                    (None, false) => format!("{}차 예정", m.phase),
                };
                println!("  [{}] {:<22} {}", m.area.label(), m.name, state);
            }
            for e in engines::ENGINES {
                println!("엔진 {}: {}", e.name, e.locate().map(|p| p.display().to_string()).unwrap_or_else(|| "없음".into()));
            }
            let s = sync::SyncSettings::load();
            println!("동기화: {}", s.remote_root.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "설정 안 됨".into()));
        }
        ["sync", ..] => {
            let scope = opt(args, "--scope");
            let reports = sync::run(scope.as_deref())?;
            if !quiet {
                for r in reports {
                    println!("{r}");
                }
            }
        }
        ["engine", "status", ..] => {
            for e in engines::ENGINES {
                println!("{}: {}", e.name, e.locate().map(|p| p.display().to_string()).unwrap_or_else(|| "없음".into()));
            }
        }
        ["engine", "install", id, ..] => {
            let p = engine::install(id, Arc::default())?;
            println!("설치됨: {}", p.display());
        }
        ["engine", "remove", id, ..] => {
            engine::remove(id)?;
            println!("제거됨: {id}");
        }
        ["module", "list", ..] => {
            let inst = registry::Installed::load();
            for m in catalog::MODULES {
                let v = inst.modules.get(m.id).map(|i| i.version.as_str()).unwrap_or("-");
                println!("{:<10} {:<8} {}차 {}", m.id, v, m.phase, m.name);
            }
        }
        ["module", "install", id, ..] => {
            let src = source(args)?;
            println!("{id} {} 설치됨", packages::install(&src, id)?);
        }
        ["module", "uninstall", id, ..] => {
            packages::uninstall(id)?;
            println!("{id} 제거됨");
        }
        ["module", "update", ..] => {
            let src = source(args)?;
            let ups = packages::updates(&src)?;
            if ups.is_empty() {
                println!("모두 최신입니다");
            }
            for (id, from, to) in ups {
                packages::install(&src, &id)?;
                println!("{id}: {from} → {to}");
            }
        }
        ["ai", "organize", file, ..] => {
            let out = opt(args, "--out").context("결과를 쓸 파일(--out)을 적으세요")?;
            let notes = opt(args, "--notes").map(PathBuf::from);
            ai::organize(&PathBuf::from(file), &PathBuf::from(out), notes.as_deref(), opt(args, "--label").as_deref())?;
        }
        ["assoc", "apply", ..] => println!("{}", assoc::apply(&packages::HubSettings::load())?),
        ["assoc", "remove", ..] => {
            assoc::remove_all()?;
            println!("LiteSuite 연결을 모두 제거했습니다");
        }
        ["assoc", "export", file, ..] => {
            let plan = assoc::plan(&packages::HubSettings::load());
            assoc::write_reg_file(&plan, &PathBuf::from(file))?;
            println!("{} ({}개 키)", file, plan.keys.len());
        }
        ["basket", "list", ..] => {
            for i in Basket::load().items {
                println!("{}  ({} · {})", i.path.display(), i.source, i.added_at);
            }
        }
        ["basket", "add", files @ ..] => {
            let files: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
            println!("{}개 담음", Basket::add(&files, "hub")?);
        }
        ["basket", "clear", ..] => {
            Basket::clear()?;
            println!("바구니를 비웠습니다");
        }
        _ => bail!("알 수 없는 명령입니다. 'lite-hub status'를 참고하세요."),
    }
    Ok(())
}

fn source(args: &[String]) -> Result<PathBuf> {
    opt(args, "--from")
        .map(PathBuf::from)
        .or_else(|| packages::HubSettings::load().package_source)
        .context("패키지 폴더를 --from 으로 지정하거나 허브에서 설정하세요")
}
