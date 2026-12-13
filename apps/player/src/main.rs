//! LiteSuite 미디어 플레이어. 재생은 libmpv 공용 엔진이 하고, 화면·조작은 egui.
//! 영상·음악 재생, 재생 목록, 자막(불러오기·싱크), 구간 반복(A-B), 배속, 장면 저장, 이어 보기.
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-player --help`로 같은 글이 나온다).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod gui;
mod mpv;

use std::path::PathBuf;
use suite_core::handoff::{self, LaunchArgs};

const USAGE: &str = "\
lite-player — LiteSuite 미디어 플레이어(libmpv 공용 엔진을 쓴다)

  lite-player [영상·음악·자막 파일...]      여러 개면 재생 목록으로, 자막 파일은 영상에 붙인다

  Space 재생/멈춤 · ←/→ 5초 · Shift+←/→ 1분 · ↑/↓ 소리 · M 음소거 · F/Enter 전체 화면
  , / .  한 장면씩 · [ / ]  배속(Backspace 원래대로) · L 구간 반복(A-B) · S 장면 저장
  Z / X  자막 싱크 · PgUp/PgDn 이전/다음 파일 · P 재생 목록 · Ctrl+O 열기

문제가 있을 때(환경 변수):
  LITESUITE_MPV_LOG=1                     엔진 기록을 터미널에 낸다
  LITESUITE_MPV_OPTS=\"hwdec=no,scale=bilinear\"   엔진 설정을 직접 넣는다

탐색기 우클릭 메뉴용:
  lite-player --collect gui 파일
";

fn main() {
    suite_core::help_if_asked("lite-player", USAGE);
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
    let mut opts = suite_ui::native_options_basic("litesuite-player", [1100.0, 700.0]);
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
