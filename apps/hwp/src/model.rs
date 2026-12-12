//! HWP·HWPX 공통 문서 모델(보기·텍스트·PDF 내보내기에 필요한 만큼만).
//! 길이 단위는 모두 pt(1/72인치). HWPUNIT(1/7200인치) → pt 는 ÷100.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSetup {
    pub width: f32,
    pub height: f32,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Default for PageSetup {
    fn default() -> Self {
        // A4, 한글 기본 여백(왼오 30mm, 위 20mm, 아래 15mm + 머리말·꼬리말 15mm)
        PageSetup { width: 595.3, height: 841.9, left: 85.0, right: 85.0, top: 99.2, bottom: 85.0 }
    }
}

impl PageSetup {
    pub fn content_width(&self) -> f32 {
        (self.width - self.left - self.right).max(72.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Align {
    #[default]
    Justify,
    Left,
    Right,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineSpacing {
    /// 글자 크기의 백분율(한글 기본 160%)
    Percent(f32),
    /// 고정 줄 높이(pt)
    Fixed(f32),
    /// 글자 크기 + 여백(pt)
    Extra(f32),
}

impl Default for LineSpacing {
    fn default() -> Self {
        LineSpacing::Percent(160.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CharStyle {
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: [u8; 3],
    pub superscript: bool,
    pub subscript: bool,
}

impl Default for CharStyle {
    fn default() -> Self {
        CharStyle { size: 10.0, bold: false, italic: false, underline: false, strike: false, color: [0, 0, 0], superscript: false, subscript: false }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    pub style: CharStyle,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Para {
    pub runs: Vec<Run>,
    pub align: Align,
    /// 첫 줄 들여쓰기(음수면 내어쓰기)
    pub indent: f32,
    pub left: f32,
    pub right: f32,
    pub space_before: f32,
    pub space_after: f32,
    pub line_spacing: LineSpacing,
    /// 한글 줄 나눔 기준: true=글자, false=어절
    pub break_by_char: bool,
}

impl Para {
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
    pub fn is_empty(&self) -> bool {
        self.runs.iter().all(|r| r.text.is_empty())
    }
    /// 빈 문단의 높이 계산용 글자 크기
    pub fn base_size(&self) -> f32 {
        self.runs.iter().map(|r| r.style.size).fold(0.0, f32::max).max(if self.runs.is_empty() { 10.0 } else { 0.0 })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    /// 지정된 너비·높이(pt, 0이면 미지정)
    pub width: f32,
    pub height: f32,
    pub blocks: Vec<Block>,
    pub fill: Option<[u8; 3]>,
    /// 왼·오른·위·아래 테두리
    pub borders: [Option<Stroke>; 4],
    /// 안쪽 여백 왼·오른·위·아래(pt)
    pub padding: [f32; 4],
    /// 세로 정렬 0 위, 1 가운데, 2 아래
    pub valign: u8,
}

pub const DEFAULT_CELL_PADDING: [f32; 4] = [5.1, 5.1, 1.41, 1.41];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    pub width: f32,
    pub color: [u8; 3],
}

/// 한글 선 굵기 번호(0..15) → mm
pub const LINE_WIDTH_MM: [f32; 16] = [0.1, 0.12, 0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.6, 0.7, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0];

pub fn mm_to_pt(mm: f32) -> f32 {
    mm * 72.0 / 25.4
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BorderFill {
    pub fill: Option<[u8; 3]>,
    pub borders: [Option<Stroke>; 4],
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Table {
    pub rows: usize,
    pub cols: usize,
    pub cells: Vec<Cell>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageBlock {
    /// Document::images 위치
    pub index: usize,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Para(Para),
    Table(Table),
    Image(ImageBlock),
    /// 강제 쪽 나눔
    PageBreak,
}

#[derive(Debug, Clone)]
pub struct ImageData {
    pub bytes: Vec<u8>,
    /// 소문자 확장자(jpg, png, bmp, gif, wmf …)
    pub ext: String,
}

#[derive(Debug, Clone, Default)]
pub struct Document {
    pub page: PageSetup,
    pub blocks: Vec<Block>,
    /// 각주·미주(본문 뒤에 모아 보여 줌)
    pub notes: Vec<Vec<Block>>,
    pub images: Vec<ImageData>,
    /// 읽으면서 건너뛴 것들(사용자 안내용)
    pub warnings: Vec<String>,
    pub kind: &'static str,
}

impl Document {
    /// 복사·텍스트 저장용 평문. 표는 칸을 탭, 행을 줄로 나눈다.
    pub fn plain_text(&self) -> String {
        let mut s = String::new();
        blocks_text(&self.blocks, &mut s);
        if !self.notes.is_empty() {
            s.push_str("\n──── 주석 ────\n");
            for (i, n) in self.notes.iter().enumerate() {
                s.push_str(&format!("[{}] ", i + 1));
                blocks_text(n, &mut s);
            }
        }
        s
    }
}

fn blocks_text(blocks: &[Block], s: &mut String) {
    for b in blocks {
        match b {
            Block::Para(p) => {
                s.push_str(&p.text());
                s.push('\n');
            }
            Block::Table(t) => {
                for r in 0..t.rows {
                    let mut cells: Vec<&Cell> = t.cells.iter().filter(|c| c.row == r).collect();
                    cells.sort_by_key(|c| c.col);
                    let row: Vec<String> = cells
                        .iter()
                        .map(|c| {
                            let mut t = String::new();
                            blocks_text(&c.blocks, &mut t);
                            t.trim_end().replace('\n', " ")
                        })
                        .collect();
                    s.push_str(&row.join("\t"));
                    s.push('\n');
                }
                s.push('\n');
            }
            Block::Image(_) => s.push_str("[그림]\n"),
            Block::PageBreak => {}
        }
    }
}

