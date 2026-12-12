//! 문서 그리기용 글꼴. 화면과 PDF가 같은 글꼴 파일·같은 글자 폭을 쓰도록 한 곳에서 불러온다.
//! 글꼴은 실행 파일에 넣지 않고 OS 글꼴(맑은 고딕 등)을 쓴다.

use std::sync::OnceLock;
use ttf_parser::{Face, GlyphId};

pub struct DocFont {
    pub data: &'static [u8],
    pub index: u32,
    pub face: Face<'static>,
    upem: f32,
    /// 글꼴 파일이 굵은 꼴이 아니라 보통 꼴을 두껍게 그려야 하는지
    pub synthetic_bold: bool,
    pub cff: bool,
    pub name: String,
}

impl DocFont {
    fn load(path: &str, index: u32, synthetic_bold: bool) -> Option<DocFont> {
        let bytes = std::fs::read(path).ok()?;
        let data: &'static [u8] = Box::leak(bytes.into_boxed_slice());
        Self::from_static(data, index, synthetic_bold)
    }

    fn from_static(data: &'static [u8], index: u32, synthetic_bold: bool) -> Option<DocFont> {
        let face = Face::parse(data, index).ok()?;
        let upem = face.units_per_em() as f32;
        let cff = face.tables().cff.is_some();
        let name = face
            .names()
            .into_iter()
            .filter(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME)
            .find_map(|n| n.to_string())
            .unwrap_or_else(|| "LiteSuiteDoc".into());
        Some(DocFont { data, index, face, upem, synthetic_bold, cff, name })
    }

    pub fn glyph(&self, c: char) -> Option<GlyphId> {
        self.face.glyph_index(c)
    }

    /// 글자 폭(em 비율)
    pub fn advance(&self, c: char) -> f32 {
        match self.glyph(c) {
            Some(g) => self.face.glyph_hor_advance(g).unwrap_or(0) as f32 / self.upem,
            None if c == ' ' || c == '\u{a0}' => 0.3,
            None if (c as u32) < 0x1100 => 0.55,
            None => 1.0,
        }
    }

    /// 글리프 폭(1000 단위, PDF /W 용)
    pub fn glyph_width_1000(&self, g: GlyphId) -> f32 {
        self.face.glyph_hor_advance(g).unwrap_or(0) as f32 * 1000.0 / self.upem
    }
}

pub struct Fonts {
    pub regular: DocFont,
    pub bold: DocFont,
}

impl Fonts {
    pub fn get(&self, bold: bool) -> &DocFont {
        if bold { &self.bold } else { &self.regular }
    }
}

/// (보통 꼴, 굵은 꼴, ttc 번호)
const CANDIDATES: &[(&str, &str, u32)] = &[
    (r"C:\Windows\Fonts\malgun.ttf", r"C:\Windows\Fonts\malgunbd.ttf", 0),
    (r"C:\Windows\Fonts\gulim.ttc", "", 0),
    ("/System/Library/Fonts/AppleSDGothicNeo.ttc", "", 0),
    ("/Library/Fonts/NanumGothic.ttf", "/Library/Fonts/NanumGothicBold.ttf", 0),
    ("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", "/usr/share/fonts/truetype/nanum/NanumGothicBold.ttf", 0),
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 1),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc", 1),
    ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", "", 0),
];

static FONTS: OnceLock<Option<Fonts>> = OnceLock::new();

/// 한글이 들어 있는 시스템 글꼴을 찾는다(처음 한 번만 읽음).
pub fn get() -> Option<&'static Fonts> {
    FONTS
        .get_or_init(|| {
            for (reg, bold, index) in CANDIDATES {
                let Some(regular) = DocFont::load(reg, *index, false) else { continue };
                if regular.glyph('한').is_none() {
                    continue;
                }
                let bold = (!bold.is_empty())
                    .then(|| DocFont::load(bold, *index, false))
                    .flatten()
                    .unwrap_or_else(|| DocFont::from_static(regular.data, regular.index, true).expect("이미 읽은 글꼴"));
                return Some(Fonts { regular, bold });
            }
            None
        })
        .as_ref()
}
