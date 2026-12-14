//! LiteSuite 공용 코어.
//!
//! 모든 모듈(허브·압축·뷰어·변환·PDF·메모)이 공유하는 규약을 한 곳에 둔다.
//! GUI 의존성이 없으므로 CLI 전용 경로에서도 가볍게 링크된다.
//!
//! - [`paths`]   : 데이터 루트, 동기화 대상(config/presets/workspace)과 기기 전용(local) 폴더 구분
//! - [`catalog`] : 14개 모듈 정의(단계·확장자·동기화 정책)
//! - [`registry`]: 설치된 모듈 목록과 실행 파일 위치 찾기
//! - [`basket`]  : 공용 작업 바구니(JSON) — 모듈 간 파일 전달
//! - [`handoff`] : 모듈 실행 규약(CLI 인자) + 탐색기 다중 선택 모으기
//! - [`settings`]: 모듈별 설정·프리셋 저장
//! - [`sync`]    : 폴더 기반 3-way 비동기 동기화 엔진
//! - [`engines`] : 공용 엔진(PDFium, FFmpeg) 위치 관리
//! - [`fonts`]   : 시스템 한글 글꼴(메모리 매핑)
//! - [`sys`]     : 코어 수·남은 메모리
//! - [`wav`]     : 녹음 파일(WAV) 읽고 쓰기, 표본율 바꾸기
//! - [`ai`]      : AI 정리(선택) 설정과 받아쓴 글 다듬기. 통신은 허브가 맡는다

pub mod ai;
pub mod basket;
pub mod catalog;
pub mod engines;
pub mod fonts;
pub mod fsutil;
pub mod handoff;
pub mod paths;
pub mod registry;
pub mod schedule;
pub mod settings;
pub mod sync;
pub mod sys;
pub mod textdoc;
pub mod wav;

pub use paths::SuitePaths;

/// 스위트 전체 버전(모든 모듈이 같은 버전으로 배포된다).
pub const SUITE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 첫 인자가 `--help`(`-h`, `/?`)이면 사용법을, `--version`(`-V`)이면 버전을 내고 끝낸다.
/// 각 모듈의 `main` 맨 앞에서 부른다. 사용법 글은 그 모듈의 `USAGE` 상수 하나로 관리한다.
pub fn help_if_asked(name: &str, usage: &str) {
    let Some(first) = std::env::args_os().nth(1) else { return };
    let text = match first.to_str() {
        Some("--help" | "-h" | "/?") => usage.trim_end().to_string(),
        Some("--version" | "-V") => format!("{name} {SUITE_VERSION}"),
        _ => return,
    };
    attach_console();
    println!("{text}");
    std::process::exit(0);
}

/// GUI 서브시스템으로 빌드된 exe를 콘솔에서 CLI로 쓸 때 부모 콘솔에 출력을 붙인다.
pub fn attach_console() {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
}
