//! LiteSuite 한글 뷰어: HWP(5.x)·HWPX 보기, 텍스트 복사, PDF·PNG·TXT 내보내기.
//! 편집은 하지 않는다(설계 컷라인).
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-hwp --help`로 같은 글이 나온다).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod export;
mod fonts;
mod gui;
mod hwp5;
mod hwpx;
mod layout;
mod model;
mod pdfout;

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};
use suite_core::handoff::LaunchArgs;

/// 읽고 쪽 배치까지 마친 문서
pub struct Loaded {
    pub path: PathBuf,
    pub doc: model::Document,
    pub layout: layout::Layout,
    pub text: String,
}

pub fn open(path: &Path) -> Result<model::Document> {
    let mut head = [0u8; 4];
    {
        use std::io::Read;
        let mut f = std::fs::File::open(path)?;
        let _ = f.read(&mut head)?;
    }
    if head.starts_with(b"PK") {
        hwpx::read(path)
    } else {
        hwp5::read(path)
    }
}

pub fn load(path: &Path) -> Result<Loaded> {
    let doc = open(path)?;
    let Some(fonts) = fonts::get() else { bail!("문서를 그릴 한글 글꼴(맑은 고딕 등)을 찾지 못했습니다") };
    let layout = layout::layout(&doc, fonts);
    let text = doc.plain_text();
    Ok(Loaded { path: path.to_path_buf(), doc, layout, text })
}

fn cli(args: &[String]) -> Option<Result<()>> {
    let mode = args.first()?.as_str();
    if mode == "--dump-records" {
        return Some(hwp5::dump(Path::new(args.get(1)?)));
    }
    if !matches!(mode, "--to-pdf" | "--to-txt" | "--to-png") {
        return None;
    }
    Some((|| {
        let (Some(out), Some(input)) = (args.get(1), args.get(2)) else { bail!("사용법: lite-hwp {mode} <출력> <문서>") };
        let l = load(Path::new(input))?;
        for w in &l.doc.warnings {
            eprintln!("참고: {w}");
        }
        match mode {
            "--to-pdf" => export::save_pdf(&l, Path::new(out))?,
            "--to-txt" if out == "-" => print!("{}", l.text),
            "--to-txt" => export::save_txt(&l.text, Path::new(out))?,
            _ => {
                let dpi = args.get(3).and_then(|d| d.parse().ok()).unwrap_or(150);
                std::fs::create_dir_all(out)?;
                for p in export::save_pngs(&l, Path::new(out), dpi)? {
                    println!("{}", p.display());
                }
            }
        }
        Ok(())
    })())
}

const USAGE: &str = "\
lite-hwp — LiteSuite 한글 뷰어(HWP 5.x·HWPX 보기. 편집은 없다)

  lite-hwp [문서.hwp|문서.hwpx]            보기 창

창 없이(명령줄):
  lite-hwp --to-pdf 결과.pdf 문서.hwp      PDF로(쓰인 글자의 글꼴을 내장)
  lite-hwp --to-txt 결과.txt 문서.hwpx     글자만( - 를 주면 화면에 출력)
  lite-hwp --to-png 폴더 문서.hwp [dpi]    쪽마다 PNG로(PDFium 엔진 필요, 기본 150)
";

fn main() {
    suite_core::help_if_asked("lite-hwp", USAGE);
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().is_some_and(|a| a.starts_with("--to-") || a == "--dump-records") {
        suite_core::attach_console();
    }
    if let Some(r) = cli(&raw) {
        if let Err(e) = r {
            eprintln!("오류: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    let args = LaunchArgs::from_env();
    let file = args.files().into_iter().next();
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 한글 뷰어",
        suite_ui::native_options("litesuite-hwp", [1100.0, 820.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(gui::App::new(&cc.egui_ctx, file)))
        }),
    );
}
