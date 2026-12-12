#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-zip — LiteSuite 압축 도구.
//!
//! ```text
//! lite-zip                         빈 창(끌어다 놓기)
//! lite-zip 파일.zip                 압축 파일 열기(목록·미리보기)
//! lite-zip 파일들...                 압축 창
//! lite-zip x 파일.zip [-o 폴더] [-p 암호]       풀기(CLI)
//! lite-zip a 출력.zip 파일들... [-p 암호] [-l 0-9]   압축(CLI, 형식은 확장자로)
//! lite-zip l 파일.zip [-p 암호]                 목록(CLI)
//! lite-zip --collect compress|extract-here|extract-auto 파일   탐색기 우클릭 메뉴용
//! ```

mod archive;
mod gui;

use archive::{CompressOptions, Kind, Progress};
use std::ffi::OsString;
use std::path::PathBuf;
use suite_core::handoff::{self, LaunchArgs};

fn main() {
    let args = LaunchArgs::from_env();

    if let Some(verb) = args.collect_verb.clone() {
        let Some(first) = args.positional.first() else { return };
        match handoff::collect(&verb, &PathBuf::from(first)) {
            Ok(Some(files)) => gui::run(gui::Start::from_verb(&verb, files)),
            Ok(None) => {} // 대표 프로세스가 처리한다
            Err(e) => gui::run(gui::Start::Error(format!("{e:#}"))),
        }
        return;
    }

    let sub = args.positional.first().and_then(|s| s.to_str()).map(str::to_string);
    let rest: Vec<OsString> = args.positional.iter().skip(1).cloned().collect();
    match sub.as_deref() {
        Some("x" | "extract" | "a" | "compress" | "l" | "list") => {
            suite_core::attach_console();
            if let Err(e) = cli(sub.as_deref().unwrap(), &rest) {
                eprintln!("오류: {e:#}");
                std::process::exit(1);
            }
        }
        Some("compress-gui") => gui::run(gui::Start::Compress(LaunchArgs::parse(rest).files())),
        Some(v @ ("extract-here" | "extract-auto")) => {
            gui::run(gui::Start::from_verb(v, LaunchArgs::parse(rest).files()))
        }
        _ => {
            let files = args.files();
            let start = match files.as_slice() {
                [] => gui::Start::Home,
                [one] if archive::detect(one).is_some() => gui::Start::Open(one.clone()),
                _ => gui::Start::Compress(files),
            };
            gui::run(start)
        }
    }
}

/// 간단한 옵션 파서: -o, -p, -l 과 나머지 위치 인자.
struct CliOpts { out: Option<PathBuf>, password: Option<String>, level: u8, rest: Vec<PathBuf> }

fn parse_cli(args: &[OsString]) -> CliOpts {
    let mut o = CliOpts { out: None, password: None, level: 6, rest: vec![] };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("-o") => o.out = it.next().map(PathBuf::from),
            Some("-p") => o.password = it.next().map(|s| s.to_string_lossy().into_owned()),
            Some("-l") => o.level = it.next().and_then(|s| s.to_str()?.parse().ok()).unwrap_or(6),
            _ => o.rest.push(PathBuf::from(a)),
        }
    }
    o
}

fn cli(sub: &str, args: &[OsString]) -> anyhow::Result<()> {
    let o = parse_cli(args);
    let p = Progress::new();
    match sub {
        "l" | "list" => {
            let path = o.rest.first().ok_or_else(|| anyhow::anyhow!("압축 파일을 지정하세요"))?;
            for e in archive::list(path, o.password.as_deref())? {
                let flag = if e.encrypted { "*" } else { " " };
                let kind = if e.is_dir { "<DIR>".to_string() } else { suite_core::fsutil::human_size(e.size) };
                println!("{flag}{kind:>12}  {}", e.name);
            }
        }
        "x" | "extract" => {
            let path = o.rest.first().ok_or_else(|| anyhow::anyhow!("압축 파일을 지정하세요"))?;
            let dest = match o.out {
                Some(d) => d,
                None => archive::auto_dest(path, &archive::list(path, o.password.as_deref())?),
            };
            let st = archive::extract(path, &dest, o.password.as_deref(), &p)?;
            println!("{}개 파일, {} → {}", st.files, suite_core::fsutil::human_size(st.bytes), st.dest.display());
        }
        "a" | "compress" => {
            let (out, sources) = o.rest.split_first().ok_or_else(|| anyhow::anyhow!("출력 파일과 대상을 지정하세요"))?;
            if sources.is_empty() {
                anyhow::bail!("압축할 파일을 지정하세요");
            }
            let kind = archive::detect_for_output(out).unwrap_or(Kind::Zip);
            let size = archive::compress(sources, out, &CompressOptions { kind, level: o.level, password: o.password }, &p)?;
            println!("{} ({})", out.display(), suite_core::fsutil::human_size(size));
        }
        _ => unreachable!(),
    }
    Ok(())
}
