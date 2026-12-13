//! 시스템 한글 글꼴 찾기. 화면(egui)·캡처 주석·PDF 글자 주석이 같은 글꼴을 쓴다.

use std::sync::OnceLock;

/// (경로, ttc 안 번호)
const REGULAR: &[(&str, u32)] = &[
    (r"C:\Windows\Fonts\malgun.ttf", 0),
    (r"C:\Windows\Fonts\gulim.ttc", 0),
    ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
    ("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", 0),
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 1),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 1),
    ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
];

const BOLD: &[(&str, u32)] = &[
    (r"C:\Windows\Fonts\malgunbd.ttf", 0),
    ("/usr/share/fonts/truetype/nanum/NanumGothicBold.ttf", 0),
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 1),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc", 1),
];

/// 글꼴 파일 내용(프로세스가 끝날 때까지 유지)과 ttc 안 번호.
#[derive(Clone, Copy)]
pub struct SystemFont {
    pub data: &'static [u8],
    pub index: u32,
}

fn load(list: &[&[(&str, u32)]]) -> Option<SystemFont> {
    for (path, index) in list.iter().flat_map(|l| l.iter()) {
        if let Ok(bytes) = std::fs::read(path) {
            // TrueType/OpenType/TTC 머리글만 간단히 확인
            if bytes.len() > 12 && matches!(&bytes[..4], [0, 1, 0, 0] | b"OTTO" | b"ttcf" | b"true") {
                return Some(SystemFont { data: Box::leak(bytes.into_boxed_slice()), index: *index });
            }
        }
    }
    None
}

/// 보통 굵기 한글 글꼴(없으면 라틴 글꼴이라도).
pub fn regular() -> Option<SystemFont> {
    static F: OnceLock<Option<SystemFont>> = OnceLock::new();
    *F.get_or_init(|| load(&[REGULAR]))
}

/// 굵은 한글 글꼴(없으면 보통 굵기).
pub fn bold() -> Option<SystemFont> {
    static F: OnceLock<Option<SystemFont>> = OnceLock::new();
    *F.get_or_init(|| load(&[BOLD, REGULAR]))
}
