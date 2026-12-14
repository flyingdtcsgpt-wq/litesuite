//! LiteSuite 노트 편집기 공통 부품.
//!
//! 메모장(`lite-memo`)과 붙임쪽지(`lite-sticky`)가 같이 쓴다. 메모는 언제나 보통 마크다운 텍스트 파일이고,
//! 그림·녹음은 메모 옆 `첨부/` 폴더에 파일로 둔 뒤 메모에는 링크 한 줄만 적는다.
//!
//! - [`scan`]: 글에서 그림·녹음 줄, 체크 상자, 제목, 시각 표시를 찾는다
//! - [`calc`]: `1200*3 =` 같은 줄의 계산
//! - [`attach`]: 첨부 파일 이름 짓기·저장·출처 적기
//! - [`grab`]: 끌어 놓았거나 붙여 넣은 것에서 그림과 출처 가려내기
//! - [`images`]: 메모 속 그림을 뒤에서 풀어 텍스처로 들고 있는 곳
//! - [`editor`]: 글 사이에 그림과 재생 막대가 보이는 편집기
//! - [`sketch`]: 손으로 그리는 스케치 판
//! - [`wav`]: 녹음 파일(WAV) 읽고 쓰기, 표본율 바꾸기(`suite_core::wav`를 그대로 내보낸다)
//! - [`audio`]: 마이크 녹음과 재생(`audio` 기능을 켰을 때)

pub mod attach;
#[cfg(feature = "audio")]
pub mod audio;
pub mod calc;
pub mod editor;
pub mod grab;
pub mod images;
pub mod scan;
pub mod sketch;
pub use suite_core::wav;
