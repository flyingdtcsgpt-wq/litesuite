//! LiteSuite 파일 검색 — 이름으로 바로 찾기.
//!
//! 드라이브의 모든 파일·폴더 이름을 메모리 색인에 올려 두고, 글자를 칠 때마다 전체를 다시 훑는다
//! (100만 개에 몇 밀리초). 색인은 디스크에 내려 두었다가 다음 실행 때 바로 읽고, 뒤에서 새로 만든다.
//! 상주 프로세스가 없으므로 창을 닫으면 아무것도 남지 않는다.
//! 휴지통에 있는 것도 지우기 전 이름·경로로 찾고, 원래 자리로 되살릴 수 있다.
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-find --help`로 같은 글이 나온다).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(all(test, feature = "bench"))]
mod bench;
mod fold;
mod gui;
mod index;
mod query;
mod scan;
mod search;
mod store;
mod trash;
mod work;

use anyhow::{bail, Context, Result};
use index::{flag, Index};
use search::{Opts, Scope, Sort, SortKey};
use std::path::PathBuf;
use std::time::Instant;
use suite_core::fsutil::human_size;

const USAGE: &str = "\
lite-find — LiteSuite 파일 검색

  lite-find [검색어]                    창 열기
  lite-find 폴더                        그 폴더 안에서 찾기

창 없이(명령줄):
  lite-find search 검색어 [--limit 100] [--sort name|path|size|date|deleted] [--desc]
                   [--path] [--case] [--files|--folders|--trash] [--no-trash]
                   [--refresh] [--root 폴더]...
                                        찾은 것의 경로를 한 줄에 하나씩 낸다
                                        --refresh: 색인을 새로 만든 뒤 찾는다
                                        --root: 보관된 색인 대신 이 폴더만 훑어 찾는다
  lite-find index [--root 폴더]...       색인을 새로 만든다(--root가 없으면 설정한 곳 전부)

검색어:
  보고서 2024       두 낱말이 모두 든 이름       \"최종 보고서\"   빈칸까지 그대로
  hwp|pdf          둘 중 하나                   !임시           들어 있지 않은 것
  *.hwp  a?.txt    * 아무 글자들, ? 한 글자(이름 전체가 맞아야 한다)
  문서\\  사진\\여름   경로에서 찾기(끝이 \\ 이면 그 폴더 안의 것 전부)
  ㅎㄱ              초성
  ext:jpg;png  size:>10mb  size:1mb..2mb  date:today  date:2024-05  date:>2024
  file:  folder:  trash:  path:글  name:글  case:Abc
";

fn summary(ix: &Index) -> String {
    let m = &ix.meta;
    format!("파일 {}개, 폴더 {}개, 휴지통 {}개 · 메모리 {} · {:.1}초", m.files, m.dirs, m.trashed, human_size(ix.memory()), m.took_ms as f64 / 1000.0)
}

fn cli(cmd: &str, rest: Vec<String>) -> Result<()> {
    let mut settings = store::Settings::load();
    let mut opts = Opts { scope: Scope::All, ..settings.opts };
    opts.kind = search::Kind::Any;
    opts.case = false;
    opts.path = false;
    let mut sort = Sort::default();
    let mut limit = 100usize;
    let mut refresh = false;
    let mut roots: Vec<PathBuf> = vec![];
    let mut words: Vec<String> = vec![];
    let mut it = rest.into_iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} 다음에 값이 필요합니다"));
        match a.as_str() {
            "--limit" => limit = val("--limit")?.parse().context("--limit")?,
            "--sort" => {
                sort.key = match val("--sort")?.as_str() {
                    "name" => SortKey::Name,
                    "path" => SortKey::Path,
                    "size" => SortKey::Size,
                    "date" => SortKey::Modified,
                    "deleted" => SortKey::Deleted,
                    other => bail!("모르는 정렬: {other}"),
                }
            }
            "--desc" => sort.desc = true,
            "--path" => opts.path = true,
            "--case" => opts.case = true,
            "--files" => opts.scope = Scope::Files,
            "--folders" => opts.scope = Scope::Dirs,
            "--trash" => opts.scope = Scope::Trash,
            "--no-trash" => opts.with_trash = false,
            "--refresh" => refresh = true,
            "--root" => roots.push(PathBuf::from(val("--root")?)),
            s if s.starts_with("--") => bail!("모르는 옵션: {s}"),
            _ => words.push(a),
        }
    }
    let progress = scan::Progress::default();
    let ix = if !roots.is_empty() {
        settings.roots = roots;
        let ix = scan::build(&settings.scan_opts(), &progress)?;
        if cmd == "index" {
            ix.save(&store::cache_path())?;
        }
        ix
    } else if cmd == "index" || refresh {
        store::rebuild(&settings.scan_opts(), &progress)?
    } else {
        match store::load_cache() {
            Some(ix) => ix,
            None => store::rebuild(&settings.scan_opts(), &progress)?,
        }
    };
    if cmd == "index" {
        println!("{}", summary(&ix));
        if ix.meta.denied > 0 {
            println!("권한이 없어 읽지 못한 폴더 {}개", ix.meta.denied);
        }
        return Ok(());
    }
    let t = Instant::now();
    let (mut found, warnings) = search::run(&ix, &words.join(" "), &opts);
    search::sort(&ix, &mut found.ids, sort);
    let took = t.elapsed();
    for w in warnings {
        eprintln!("{w}");
    }
    for &i in found.ids.iter().take(limit) {
        let mark = if ix.flags(i) & flag::TRASH != 0 { "[휴지통] " } else { "" };
        println!("{mark}{}", ix.path(i).display());
    }
    eprintln!("{}개(파일 {}, 폴더 {}, {}) · {:.1}ms · 색인 {}개", found.ids.len(), found.files, found.dirs, human_size(found.bytes), took.as_secs_f64() * 1000.0, ix.len());
    Ok(())
}

/// 인자가 폴더이면 그 폴더(절대 경로).
/// 전체 경로이거나 `.`으로 시작할 때만 폴더로 본다: 검색어 한 낱말이 우연히 지금 폴더 안의 폴더 이름과 같을 수 있다.
fn as_folder(arg: &std::ffi::OsStr) -> Option<PathBuf> {
    let mut path = PathBuf::from(arg);
    // 탐색기가 드라이브를 "C:\"로 넘기면 끝의 \" 가 따옴표 한 글자로 읽혀 `C:"`가 된다
    if cfg!(windows) {
        if let Some(drive) = arg.to_str().and_then(|s| s.strip_suffix('"')) {
            path = PathBuf::from(format!("{drive}\\"));
        }
    }
    let explicit = path.is_absolute() || matches!(path.components().next(), Some(std::path::Component::CurDir | std::path::Component::ParentDir));
    (explicit && path.is_dir()).then(|| std::fs::canonicalize(&path).ok().map(suite_core::basket::strip_verbatim)).flatten()
}

fn main() {
    suite_core::help_if_asked("lite-find", USAGE);
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = raw.first().filter(|c| matches!(c.as_str(), "search" | "index")).cloned() {
        suite_core::attach_console();
        if let Err(e) = cli(&cmd, raw[1..].to_vec()) {
            eprintln!("오류: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    // 폴더 하나를 받으면 그 안에서 찾고, 그 밖의 글은 검색어로 넣는다
    let args = suite_core::handoff::LaunchArgs::from_env();
    let (mut query, mut folder) = (String::new(), None);
    match args.positional.as_slice() {
        [one] if as_folder(one).is_some() => folder = as_folder(one),
        words => query = words.iter().map(|w| w.to_string_lossy()).collect::<Vec<_>>().join(" "),
    }
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 파일 검색",
        suite_ui::native_options("litesuite-find", [1100.0, 760.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(gui::App::new(&cc.egui_ctx, query, folder)))
        }),
    );
}
