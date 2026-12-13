//! LiteSuite 화면 캡처.
//! 영역·창·전체 화면·스크롤 캡처, 표시(펜·형광펜·도형·화살표·글자·번호)·모자이크·자르기,
//! 클립보드 복사·저장, 화면 글자 읽기(OCR: Windows 내장 엔진, 다른 OS는 Tesseract).
//! 찍은 화면은 화소 그대로(무손실) 복사·저장한다([`save`]).
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-capture --help`로 같은 글이 나온다).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod grab;
mod gui;
mod ocr;
mod render;
mod save;
mod stitch;
mod tiles;

use anyhow::{bail, Context, Result};
use gui::Mode;
use std::path::PathBuf;
use std::time::Duration;
use suite_core::handoff::LaunchArgs;

fn cli(cmd: &str, rest: Vec<String>) -> Result<()> {
    let mut paths: Vec<PathBuf> = vec![];
    let mut delay = 0u64;
    let mut lang = String::new();
    let mut it = rest.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--delay" => delay = it.next().context("--delay 다음에 초가 필요합니다")?.parse().context("--delay")?,
            "--lang" => lang = it.next().context("--lang 다음에 언어 태그가 필요합니다")?,
            s if s.starts_with("--") => bail!("모르는 옵션: {s}"),
            _ => paths.push(PathBuf::from(a)),
        }
    }
    match cmd {
        "grab" => {
            let out = paths.first().context("저장할 파일 이름을 주세요")?;
            grab::prepare();
            std::thread::sleep(Duration::from_secs(delay));
            let shot = grab::grab_all()?;
            let lossless = save::write(&shot.image, out)?;
            let kind = if lossless { "무손실" } else { "JPG — 손실 압축" };
            println!("{} ({}×{}, 창 {}개, {kind})", out.display(), shot.image.width(), shot.image.height(), shot.windows.len());
        }
        "ocr" => {
            let p = paths.first().context("이미지 파일을 주세요")?;
            let img = image::open(p).with_context(|| format!("{} 열기 실패", p.display()))?.to_rgba8();
            println!("{}", ocr::recognize(&img, &lang)?);
        }
        "langs" => {
            let l = ocr::languages();
            if l.is_empty() {
                bail!("글자 인식 엔진을 찾지 못했습니다");
            }
            for l in l {
                println!("{}\t{}", l.tag, l.name);
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

const USAGE: &str = "\
lite-capture — LiteSuite 화면 캡처

  lite-capture                           처음 화면
  lite-capture --region|--window|--full|--scroll|--ocr [--delay 초]
                                         바로 찍기(바로 가기 키에 붙여 쓰기 좋다)
  lite-capture 그림파일                    그림을 열어 표시·모자이크 넣기

창 없이(명령줄):
  lite-capture grab 화면.png [--delay 초]   전체 화면을 파일로(.png .webp .bmp는 무손실, .jpg만 손실)
  lite-capture ocr 그림 [--lang ko]        그림의 글자를 읽어 출력
  lite-capture langs                      글자 인식 언어 목록
";

fn main() {
    suite_core::help_if_asked("lite-capture", USAGE);
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = raw.first().filter(|c| matches!(c.as_str(), "grab" | "ocr" | "langs")).cloned() {
        suite_core::attach_console();
        if let Err(e) = cli(&cmd, raw[1..].to_vec()) {
            eprintln!("오류: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    let mut mode = None;
    let mut delay = 0u64;
    let mut rest = vec![];
    let mut it = raw.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--region" => mode = Some(Mode::Region),
            "--window" => mode = Some(Mode::Window),
            "--full" => mode = Some(Mode::Full),
            "--scroll" => mode = Some(Mode::Scroll),
            "--ocr" => mode = Some(Mode::Ocr),
            "--delay" => delay = it.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            _ => rest.push(std::ffi::OsString::from(a)),
        }
    }
    grab::prepare();
    let args = LaunchArgs::parse(rest);
    let open = args.files().into_iter().next();
    // 바로 찍기는 창을 띄우기 전에 찍는다(내 창이 찍히지 않게)
    let shot = match mode {
        Some(_) if open.is_none() => {
            std::thread::sleep(Duration::from_secs(delay));
            match grab::grab_all() {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("화면을 찍지 못했습니다: {e:#}");
                    None
                }
            }
        }
        _ => None,
    };
    let mut opts = suite_ui::native_options("litesuite-capture", [560.0, 470.0]);
    if let (Some(m), Some(_)) = (mode, &shot) {
        if m != Mode::Full {
            opts.viewport = opts.viewport.with_decorations(false).with_always_on_top().with_fullscreen(true).with_position([0.0, 0.0]);
        }
    }
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 화면 캡처",
        opts,
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(gui::App::new(&cc.egui_ctx, gui::Launch { mode, shot, open })))
        }),
    );
}
