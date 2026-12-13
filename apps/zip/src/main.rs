#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-zip — LiteSuite 압축 도구.
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-zip --help`로 같은 글이 나온다).

mod gui;

use archive::{CompressOptions, Kind, Progress};
use suite_archive as archive;
use std::ffi::OsString;
use std::path::PathBuf;
use suite_core::handoff::{self, LaunchArgs};

const USAGE: &str = "\
lite-zip — LiteSuite 압축 도구

  lite-zip                          빈 창(끌어다 놓기)
  lite-zip 묶음.zip                  압축 파일 열기(목록·미리보기·검사·골라 풀기)
  lite-zip 파일·폴더...               압축 창

창 없이(명령줄):
  lite-zip a 결과.7z 파일·폴더... [-p 암호] [-l 0-9]    압축 (-o 결과.7z 로 적어도 된다)
  lite-zip x 묶음.zip [-o 폴더] [-p 암호]              풀기 (-o 없으면 묶음 이름의 폴더)
  lite-zip l 묶음.rar [-p 암호]                       목록
  lite-zip t 묶음.7z [-p 암호]                        검사(끝까지 풀어 보며 깨진 곳 찾기)

  만들기: .zip .7z .tar .tar.gz(.tgz) — 형식은 결과 파일 확장자로 정한다
  풀기:   위 형식 + .rar .tar.bz2(.tbz2) .tar.xz(.txz) .tar.zst(.tzst) 와 한 파일짜리 .gz .bz2 .xz .zst
  -l 0-9  압축 세기(기본 6). 7z는 9로 갈수록 느리고 메모리를 더 쓴다
  -p      암호(ZIP·7Z는 AES-256). 7Z는 파일 이름까지 숨긴다

  압축할 때 읽을 수 없는 파일(다른 프로그램이 잠근 파일, 끊어진 바로 가기 등)은 건너뛰고
  끝에 목록을 보여 준다. 이때 종료 코드는 2다(정상 0, 실패 1).

탐색기 우클릭 메뉴용:
  lite-zip --collect compress|extract-here|extract-auto 파일
";

fn main() {
    suite_core::help_if_asked("lite-zip", USAGE);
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
        Some("x" | "extract" | "a" | "compress" | "l" | "list" | "t" | "test") => {
            suite_core::attach_console();
            match cli(sub.as_deref().unwrap(), &rest) {
                Ok(true) => {}
                // 끝까지 했지만 일부 파일을 담지 못했다(스크립트가 알아챌 수 있게 다른 코드로 끝낸다)
                Ok(false) => std::process::exit(2),
                Err(e) => {
                    eprintln!("오류: {e:#}");
                    std::process::exit(1);
                }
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

/// 명령 하나를 실행한다. `Ok(false)`는 "끝냈지만 건너뛴 파일이 있다"는 뜻이다.
fn cli(sub: &str, args: &[OsString]) -> anyhow::Result<bool> {
    let o = parse_cli(args);
    let p = Progress::new();
    let mut complete = true;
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
            // 결과 파일은 -o 로 주거나(나머지는 모두 대상), 첫 번째 인자로 준다
            let (out, sources) = match &o.out {
                Some(out) => (out.clone(), o.rest.clone()),
                None => {
                    let (out, sources) = o.rest.split_first().ok_or_else(|| anyhow::anyhow!("결과 파일과 압축할 대상을 지정하세요"))?;
                    (out.clone(), sources.to_vec())
                }
            };
            if sources.is_empty() {
                anyhow::bail!("압축할 파일을 지정하세요");
            }
            if let Some(missing) = sources.iter().find(|s| !s.exists()) {
                anyhow::bail!("없는 파일입니다: {}", missing.display());
            }
            let kind = archive::detect_for_output(&out).unwrap_or(Kind::Zip);
            let st = archive::compress(&sources, &out, &CompressOptions { kind, level: o.level, password: o.password }, &p)?;
            println!("{} ({}, 파일 {}개)", out.display(), suite_core::fsutil::human_size(st.size), st.files);
            if !st.skipped.is_empty() {
                complete = false;
                eprintln!("담지 못한 항목 {}개:", st.skipped.len());
                for s in &st.skipped {
                    eprintln!("  {} — {}", s.name, s.reason);
                }
            }
        }
        "t" | "test" => {
            let path = o.rest.first().ok_or_else(|| anyhow::anyhow!("압축 파일을 지정하세요"))?;
            let (files, bytes) = archive::test(path, o.password.as_deref(), &p)?;
            println!("이상 없음: 파일 {files}개, {}", suite_core::fsutil::human_size(bytes));
        }
        _ => unreachable!(),
    }
    Ok(complete)
}
