//! LiteSuite 미디어 변환·빠른 컷편집. FFmpeg 공용 엔진을 불러 쓴다.
//! 범위(설계 컷라인): 변환, 무손실 자르기·이어붙이기, 음량 평준화, 잡음 제거, 오디오 추출. 타임라인 편집은 하지 않는다.
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-media --help`로 같은 글이 나온다).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ff;
mod gui;

use std::path::PathBuf;
use suite_core::handoff::{self, LaunchArgs};

const USAGE: &str = "\
lite-media — LiteSuite 미디어 변환·빠른 자르기(FFmpeg 공용 엔진을 쓴다)

  lite-media [영상·소리 파일...]          창 열기
      변환(MP4·WebM·GIF·MP3·M4A·Opus·FLAC·WAV), 무손실 자르기·이어붙이기,
      음량 평준화, 잡음 제거, 소리만 뽑기

탐색기 우클릭 메뉴용:
  lite-media --collect gui 파일
";

fn main() {
    suite_core::help_if_asked("lite-media", USAGE);
    let args = LaunchArgs::from_env();
    let files = if let Some(verb) = args.collect_verb.clone() {
        let Some(first) = args.positional.first() else { return };
        match handoff::collect(&verb, &PathBuf::from(first)) {
            Ok(Some(files)) => files,
            _ => return,
        }
    } else {
        args.files()
    };
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 미디어 변환",
        suite_ui::native_options("litesuite-media", [1080.0, 720.0]),
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(gui::App::new(&cc.egui_ctx, files)))
        }),
    );
}
