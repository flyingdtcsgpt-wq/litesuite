//! LiteSuite 미디어 플레이어. 재생은 libmpv 공용 엔진이 하고, 화면·조작은 egui.
//! 영상·음악 재생, 재생 목록, 자막(불러오기·싱크), 구간 반복(A-B), 배속, 장면 저장, 이어 보기.
//!
//! lite-player [파일...]
//! lite-player --collect gui 파일       탐색기 다중 선택 모으기(한 창의 재생 목록으로)

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod gui;
mod mpv;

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
    let mut opts = suite_ui::native_options("litesuite-player", [1100.0, 700.0]);
    // 영상 텍스처를 직접 그리므로 glow(OpenGL) 렌더러가 필요
    opts.renderer = eframe::Renderer::Glow;
    let _ = suite_ui::eframe::run_native(
        "LiteSuite 플레이어",
        opts,
        Box::new(move |cc| {
            suite_ui::init(&cc.egui_ctx);
            Ok(Box::new(gui::App::new(cc, files)))
        }),
    );
}
