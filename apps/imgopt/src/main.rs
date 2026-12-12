#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-imgopt — LiteSuite 이미지 변환·최적화.
//!
//! ```text
//! lite-imgopt [파일·폴더...] [--basket]          미니 드롭 창
//! lite-imgopt run 파일... [--preset 이름] [-f webp|jpg|png|keep] [-q 82] [--max 1920x1080]
//!             [--percent 50] [--out 폴더] [--suffix _opt] [--overwrite]   CLI 일괄 처리
//! ```

mod engine;
mod gui;

use engine::{OutFormat, OutputMode, ResizeMode};
use rayon::prelude::*;
use std::path::PathBuf;
use suite_core::{fsutil::human_size, handoff::{self, LaunchArgs}, settings};

fn main() {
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
    let results: Vec<_> = files.par_iter().map(|f| (f, engine::process(f, &o))).collect();
    let (mut before, mut after) = (0, 0);
    for (f, r) in results {
        match r {
            Ok(r) => {
                before += r.before;
                after += r.after;
                println!("{} → {} ({} → {})", f.display(), r.dst.display(), human_size(r.before), human_size(r.after));
            }
            Err(e) => eprintln!("{}: {e:#}", f.display()),
        }
    }
    println!("합계 {} → {}", human_size(before), human_size(after));
    Ok(())
}
