#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-imgopt — LiteSuite 이미지 변환·최적화.
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-imgopt --help`로 같은 글이 나온다).

mod engine;
mod gui;

use engine::{OutFormat, OutputMode, ResizeMode};
use std::path::PathBuf;
use std::sync::{atomic::AtomicBool, Mutex};
use suite_core::{fsutil::human_size, handoff::{self, LaunchArgs}, settings};

const USAGE: &str = "\
lite-imgopt — LiteSuite 이미지 변환·최적화

  lite-imgopt [파일·폴더...] [--basket]     작은 창(끌어다 놓고 [실행])

창 없이(명령줄):
  lite-imgopt run 파일·폴더... [옵션]

  --preset 이름         저장해 둔 프리셋에서 시작(아래 옵션이 그 위에 덮어쓴다)
  -f webp|jpg|png|keep  결과 형식(keep: 원래 형식 그대로)
  -q 1-100              품질(기본 82). PNG에는 쓰이지 않는다
  --max 1920x1080       이 크기 안에 들어오게 줄이기(키우지는 않는다)
  --percent 50          비율로 줄이기
  --no-resize           크기는 그대로
  --target-kb 200       파일 크기 목표(KB). 품질을 자동으로 찾는다(JPG·WebP)
  --png-colors          PNG를 256색으로 줄이기(손실, 크게 줄어든다)
  --lossless            WebP 무손실
  --out 폴더            결과 폴더(없으면 원본 옆)
  --suffix _opt         결과 이름 뒤에 붙일 글자
  --overwrite           원본을 덮어쓰기
";

fn main() {
    suite_core::help_if_asked("lite-imgopt", USAGE);
    let args = LaunchArgs::from_env();
    if let Some(verb) = args.collect_verb.clone() {
        let Some(first) = args.positional.first() else { return };
        if let Ok(Some(files)) = handoff::collect(&verb, &PathBuf::from(first)) {
            gui::run(files);
        }
        return;
    }
    if args.positional.first().and_then(|s| s.to_str()) == Some("run") {
        suite_core::attach_console();
        if let Err(e) = cli(&args.positional[1..]) {
            eprintln!("오류: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    gui::run(args.files());
}

fn cli(args: &[std::ffi::OsString]) -> anyhow::Result<()> {
    let mut o: engine::Options = settings::load("imgopt");
    let mut files = vec![];
    let mut it = args.iter().map(|a| a.to_string_lossy().into_owned());
    while let Some(a) = it.next() {
        match a.as_str() {
            "--preset" => o = settings::load_preset("imgopt", &it.next().unwrap_or_default())?,
            "-f" => {
                o.format = match it.next().as_deref() {
                    Some("webp") => OutFormat::Webp,
                    Some("jpg" | "jpeg") => OutFormat::Jpeg,
                    Some("png") => OutFormat::Png,
                    _ => OutFormat::Keep,
                }
            }
            "-q" => o.quality = it.next().and_then(|s| s.parse().ok()).unwrap_or(82),
            "--max" => {
                let v = it.next().unwrap_or_default();
                let (w, h) = v.split_once('x').unwrap_or((&v, &v));
                o.resize = ResizeMode::Fit;
                o.max_w = w.parse().unwrap_or(1920);
                o.max_h = h.parse().unwrap_or(o.max_w);
            }
            "--percent" => {
                o.resize = ResizeMode::Percent;
                o.percent = it.next().and_then(|s| s.parse().ok()).unwrap_or(50);
            }
            "--no-resize" => o.resize = ResizeMode::None,
            "--target-kb" => o.target_kb = it.next().and_then(|s| s.parse().ok()).unwrap_or(0),
            "--png-colors" => o.png_quantize = true,
            "--lossless" => o.webp_lossless = true,
            "--out" => {
                o.output = OutputMode::Folder;
                o.out_dir = it.next().map(PathBuf::from);
            }
            "--suffix" => {
                o.output = OutputMode::Suffix;
                o.suffix = it.next().unwrap_or_default();
            }
            "--overwrite" => o.output = OutputMode::Overwrite,
            _ => files.push(PathBuf::from(a)),
        }
    }
    engine::validate(&o)?;
    let files = engine::expand_inputs(&files);
    if files.is_empty() {
        anyhow::bail!("처리할 이미지가 없습니다");
    }
    let results = Mutex::new((0..files.len()).map(|_| None).collect::<Vec<_>>());
    engine::run_batch(&files, &o, &AtomicBool::new(false), |i, r| results.lock().unwrap()[i] = Some(r));
    let (mut before, mut after, mut failed) = (0, 0, 0);
    for (f, r) in files.iter().zip(results.into_inner().unwrap()) {
        match r {
            Some(Ok(r)) => {
                before += r.before;
                after += r.after;
                let note = r.note.map(|n| format!(" · {n}")).unwrap_or_default();
                println!("{} → {} ({} → {}){note}", f.display(), r.dst.display(), human_size(r.before), human_size(r.after));
            }
            Some(Err(e)) => {
                failed += 1;
                eprintln!("{}: {e:#}", f.display());
            }
            None => {}
        }
    }
    println!("합계 {} → {}", human_size(before), human_size(after));
    if failed > 0 {
        anyhow::bail!("{failed}개 파일을 처리하지 못했습니다");
    }
    Ok(())
}
