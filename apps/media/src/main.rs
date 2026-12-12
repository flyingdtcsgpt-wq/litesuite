//! LiteSuite 미디어 변환·빠른 컷편집. FFmpeg 공용 엔진을 불러 쓴다.
//! 범위(설계 컷라인): 변환, 무손실 자르기·이어붙이기, 음량 평준화, 잡음 제거, 오디오 추출. 타임라인 편집은 하지 않는다.
//!
//! lite-media [파일...]                 창 열기
//! lite-media --collect gui 파일        탐색기 다중 선택 모으기

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ff;
mod gui;

use std::path::PathBuf;
use suite_core::handoff::{self, LaunchArgs};

fn main() {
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
