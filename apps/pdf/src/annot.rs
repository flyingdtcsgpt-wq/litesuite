//! PDF 주석: 형광펜·밑줄·취소선, 펜, 사각형, 원, 화살표, 글자, 서명(이미지).
//!
//! 좌표는 모두 원본 페이지의 사용자 공간(pt, 왼쪽 아래가 원점, 페이지 회전 전)으로 들고 있다.
//! 그래서 페이지 순서를 바꾸거나 돌려도 주석이 제자리에 붙어 있다.
//! 저장할 때는 표준 PDF 주석(외관 스트림 /AP 포함)으로 쓰거나, 페이지 내용에 굳혀(평탄화) 넣는다.
//! 글자는 글꼴을 넣지 않고 글꼴 윤곽선을 그대로 그린다(한글도 어느 뷰어에서나 같게 보임).

use anyhow::Result;
use image::RgbaImage;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use std::fmt::Write as _;
use std::sync::Arc;

pub type P = [f32; 2];
pub type Rgb = [u8; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Highlight,
    Underline,
    StrikeOut,
}

#[derive(Clone)]
pub enum Annot {
    /// 글자 줄마다 사각형([x0, y0, x1, y1])
    Mark { kind: Mark, quads: Vec<[f32; 4]>, color: Rgb },
    Ink { strokes: Vec<Vec<P>>, color: Rgb, width: f32 },
    Rect { a: P, b: P, color: Rgb, width: f32 },
    Ellipse { a: P, b: P, color: Rgb, width: f32 },
    Arrow { a: P, b: P, color: Rgb, width: f32 },
    /// `at`은 화면에서 본 글자 상자의 왼쪽 위
    Text { at: P, text: String, color: Rgb, size: f32 },
    /// 서명·도장 이미지. `at`은 화면에서 본 왼쪽 위, w·h는 화면 방향 크기(pt)
    Image { at: P, w: f32, h: f32, img: Arc<RgbaImage> },
}

/// 페이지 모양: 보이는 상자(CropBox)와 화면에 보일 때의 전체 회전(시계 방향).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageGeom {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub rot: i64,
}

impl PageGeom {
    pub fn w(&self) -> f32 {
        (self.x1 - self.x0).max(1.0)
    }
    pub fn h(&self) -> f32 {
        (self.y1 - self.y0).max(1.0)
    }
    /// 화면에서 본 크기(pt)
    pub fn display_size(&self) -> (f32, f32) {
        if self.rot.rem_euclid(180) == 90 { (self.h(), self.w()) } else { (self.w(), self.h()) }
    }
    /// 화면 비율 좌표(0..1, 아래로 증가) → 사용자 공간
    pub fn to_user(self, u: f32, v: f32) -> P {
        let (s, t) = match self.rot.rem_euclid(360) {
            90 => (v, 1.0 - u),
            180 => (1.0 - u, 1.0 - v),
            270 => (1.0 - v, u),
            _ => (u, v),
        };
        [self.x0 + s * self.w(), self.y1 - t * self.h()]
    }
    /// 사용자 공간 → 화면 비율 좌표
    pub fn to_display(self, p: P) -> (f32, f32) {
        let s = (p[0] - self.x0) / self.w();
        let t = (self.y1 - p[1]) / self.h();
        match self.rot.rem_euclid(360) {
            90 => (1.0 - t, s),
            180 => (1.0 - s, 1.0 - t),
            270 => (t, 1.0 - s),
            _ => (s, t),
        }
    }
    /// 화면의 오른쪽·아래쪽이 사용자 공간에서 가리키는 단위 벡터
    pub fn right(&self) -> P {
        match self.rot.rem_euclid(360) {
            90 => [0.0, 1.0],
            180 => [-1.0, 0.0],
            270 => [0.0, -1.0],
            _ => [1.0, 0.0],
        }
    }
    pub fn down(&self) -> P {
        match self.rot.rem_euclid(360) {
            90 => [1.0, 0.0],
            180 => [0.0, 1.0],
            270 => [-1.0, 0.0],
            _ => [0.0, -1.0],
        }
    }
    /// 화면 방향으로 놓인 상자(왼쪽 위 `at`, 너비 w, 높이 h)의 네 꼭짓점
    pub fn display_box(&self, at: P, w: f32, h: f32) -> [P; 4] {
        let (r, d) = (self.right(), self.down());
        let p = |x: f32, y: f32| [at[0] + r[0] * x + d[0] * y, at[1] + r[1] * x + d[1] * y];
        [p(0.0, 0.0), p(w, 0.0), p(0.0, h), p(w, h)]
    }
}

fn bounds_of(points: impl IntoIterator<Item = P>) -> [f32; 4] {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for p in points {
        b[0] = b[0].min(p[0]);
        b[1] = b[1].min(p[1]);
        b[2] = b[2].max(p[0]);
        b[3] = b[3].max(p[1]);
    }
    if b[0] > b[2] { [0.0; 4] } else { b }
}

fn grow(b: [f32; 4], m: f32) -> [f32; 4] {
    [b[0] - m, b[1] - m, b[2] + m, b[3] + m]
}

pub fn arrow_head(a: P, b: P, width: f32) -> [P; 3] {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx.hypot(dy).max(0.01);
    let (ux, uy) = (dx / len, dy / len);
    let l = (width * 4.0).max(9.0).min(len * 0.6).max(4.0);
    let half = l * 0.45;
    let base = [b[0] - ux * l, b[1] - uy * l];
    [b, [base[0] - uy * half, base[1] + ux * half], [base[0] + uy * half, base[1] - ux * half]]
}

impl Annot {
    /// 사용자 공간 경계 상자 [x0, y0, x1, y1] (선 굵기 포함)
    pub fn bounds(&self, g: &PageGeom) -> [f32; 4] {
        match self {
            Annot::Mark { quads, .. } => bounds_of(quads.iter().flat_map(|q| [[q[0], q[1]], [q[2], q[3]]])),
            Annot::Ink { strokes, width, .. } => grow(bounds_of(strokes.iter().flatten().copied()), width / 2.0 + 1.0),
            Annot::Rect { a, b, width, .. } | Annot::Ellipse { a, b, width, .. } => grow(bounds_of([*a, *b]), width / 2.0 + 1.0),
            Annot::Arrow { a, b, width, .. } => {
                let h = arrow_head(*a, *b, *width);
                grow(bounds_of([*a, *b, h[1], h[2]]), width / 2.0 + 1.0)
            }
            Annot::Text { at, text, size, .. } => {
                let (w, h) = text_size(text, *size);
                bounds_of(g.display_box(*at, w, h))
            }
            Annot::Image { at, w, h, .. } => bounds_of(g.display_box(*at, *w, *h)),
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        let mv = |p: &mut P| {
            p[0] += dx;
            p[1] += dy;
        };
        match self {
            Annot::Mark { quads, .. } => quads.iter_mut().for_each(|q| {
                q[0] += dx;
                q[2] += dx;
                q[1] += dy;
                q[3] += dy;
            }),
            Annot::Ink { strokes, .. } => strokes.iter_mut().flatten().for_each(mv),
            Annot::Rect { a, b, .. } | Annot::Ellipse { a, b, .. } | Annot::Arrow { a, b, .. } => {
                mv(a);
                mv(b);
            }
            Annot::Text { at, .. } | Annot::Image { at, .. } => mv(at),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Annot::Mark { kind: Mark::Highlight, .. } => "형광펜",
            Annot::Mark { kind: Mark::Underline, .. } => "밑줄",
            Annot::Mark { kind: Mark::StrikeOut, .. } => "취소선",
            Annot::Ink { .. } => "펜",
            Annot::Rect { .. } => "사각형",
            Annot::Ellipse { .. } => "원",
            Annot::Arrow { .. } => "화살표",
            Annot::Text { .. } => "글자",
            Annot::Image { .. } => "서명",
        }
    }
}

// ───────────────────── 글자 선택(형광펜) ─────────────────────

/// 페이지의 글자 하나: 글자와 상자(사용자 공간)
#[derive(Debug, Clone, Copy)]
pub struct CharBox {
    pub ch: char,
    pub b: [f32; 4],
}

fn dist_to_box(p: P, b: &[f32; 4]) -> f32 {
    let dx = (b[0] - p[0]).max(0.0).max(p[0] - b[2]);
    let dy = (b[1] - p[1]).max(0.0).max(p[1] - b[3]);
    dx.hypot(dy)
}

/// 점에서 가장 가까운 글자(거리 `max` 안)
pub fn char_near(chars: &[CharBox], p: P, max: f32) -> Option<usize> {
    chars
        .iter()
        .enumerate()
        .filter(|(_, c)| c.b[2] > c.b[0] && c.b[3] > c.b[1])
        .map(|(i, c)| (i, dist_to_box(p, &c.b)))
        .filter(|(_, d)| *d <= max)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// 두 글자 사이(포함)를 줄마다 묶은 사각형
pub fn line_rects(chars: &[CharBox], i0: usize, i1: usize) -> Vec<[f32; 4]> {
    let (lo, hi) = (i0.min(i1), i0.max(i1).min(chars.len().saturating_sub(1)));
    let mut out: Vec<[f32; 4]> = vec![];
    for c in chars.iter().take(hi + 1).skip(lo) {
        let b = c.b;
        if b[2] <= b[0] || b[3] <= b[1] || c.ch.is_whitespace() && b[2] - b[0] < 0.01 {
            continue;
        }
        if let Some(last) = out.last_mut() {
            let overlap = last[3].min(b[3]) - last[1].max(b[1]);
            let min_h = (last[3] - last[1]).min(b[3] - b[1]);
            // 같은 줄: 세로로 절반 이상 겹치고 너무 뒤로 가지 않음
            if overlap > min_h * 0.5 && b[0] > last[0] - min_h {
                *last = [last[0].min(b[0]), last[1].min(b[1]), last[2].max(b[2]), last[3].max(b[3])];
                continue;
            }
        }
        out.push(b);
    }
    out
}

// ───────────────────── 글자 윤곽선 ─────────────────────

struct FontFace {
    face: ttf_parser::Face<'static>,
    k1: f32,
}

fn face() -> Option<&'static FontFace> {
    static F: std::sync::OnceLock<Option<FontFace>> = std::sync::OnceLock::new();
    F.get_or_init(|| {
        let f = suite_core::fonts::regular()?;
        let face = ttf_parser::Face::parse(f.data, f.index).ok()?;
        let k1 = 1.0 / face.units_per_em() as f32;
        Some(FontFace { face, k1 })
    })
    .as_ref()
}

/// 글자 한 줄의 높이(pt)
pub fn line_height(size: f32) -> f32 {
    match face() {
        Some(f) => (f.face.ascender() as f32 - f.face.descender() as f32 + f.face.line_gap() as f32) * f.k1 * size,
        None => size * 1.25,
    }
}

fn advance(f: &FontFace, c: char) -> f32 {
    f.face.glyph_index(c).and_then(|g| f.face.glyph_hor_advance(g)).unwrap_or(f.face.units_per_em() / 2) as f32 * f.k1
}

/// 화면 방향 글자 상자 크기(pt)
pub fn text_size(text: &str, size: f32) -> (f32, f32) {
    let lines: Vec<&str> = text.split('\n').collect();
    let w = match face() {
        Some(f) => lines.iter().map(|l| l.chars().map(|c| advance(f, c)).sum::<f32>()).fold(0.0, f32::max) * size,
        None => lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f32 * size * 0.6,
    };
    (w.max(size * 0.3), line_height(size) * lines.len() as f32)
}

/// 윤곽선을 PDF 경로 명령으로. 글꼴 좌표 (gx, gy) → 사용자 공간은 `map`이 정한다.
struct PathOut<'a> {
    out: &'a mut String,
    map: &'a dyn Fn(f32, f32) -> P,
    cur: P,
}

impl PathOut<'_> {
    fn pt(&mut self, x: f32, y: f32) -> P {
        (self.map)(x, y)
    }
}

impl ttf_parser::OutlineBuilder for PathOut<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        let _ = write!(self.out, "{:.2} {:.2} m ", p[0], p[1]);
        self.cur = [x, y];
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        let _ = write!(self.out, "{:.2} {:.2} l ", p[0], p[1]);
        self.cur = [x, y];
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        // 2차 곡선 → 3차 곡선
        let c1 = [self.cur[0] + (x1 - self.cur[0]) * 2.0 / 3.0, self.cur[1] + (y1 - self.cur[1]) * 2.0 / 3.0];
        let c2 = [x + (x1 - x) * 2.0 / 3.0, y + (y1 - y) * 2.0 / 3.0];
        self.curve_to(c1[0], c1[1], c2[0], c2[1], x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (a, b, c) = (self.pt(x1, y1), self.pt(x2, y2), self.pt(x, y));
        let _ = write!(self.out, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c ", a[0], a[1], b[0], b[1], c[0], c[1]);
        self.cur = [x, y];
    }
    fn close(&mut self) {
        self.out.push_str("h\n");
    }
}

/// 글자를 채운 경로로 그리는 명령
fn text_ops(g: &PageGeom, at: P, text: &str, size: f32) -> String {
    let Some(f) = face() else { return String::new() };
    let (r, d) = (g.right(), g.down());
    let k = f.k1 * size;
    let asc = f.face.ascender() as f32 * k;
    let lh = line_height(size);
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        let base = asc + lh * i as f32;
        let mut pen = 0.0;
        for c in line.chars() {
            if let Some(gid) = f.face.glyph_index(c) {
                let pen0 = pen;
                let map = move |gx: f32, gy: f32| {
                    let x = pen0 + gx * k;
                    let y = base - gy * k;
                    [at[0] + r[0] * x + d[0] * y, at[1] + r[1] * x + d[1] * y]
                };
                let mut po = PathOut { out: &mut out, map: &map, cur: [0.0, 0.0] };
                f.face.outline_glyph(gid, &mut po);
            }
            pen += advance(f, c) * size;
        }
    }
    if !out.is_empty() {
        out.push_str("f\n");
    }
    out
}

// ───────────────────── 외관 스트림 ─────────────────────

fn rgb(c: Rgb) -> String {
    format!("{:.3} {:.3} {:.3}", c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0)
}

fn color_array(c: Rgb) -> Object {
    Object::Array(c.iter().map(|&v| Object::Real(v as f64 / 255.0)).collect())
}

fn nums(v: &[f32]) -> Object {
    Object::Array(v.iter().map(|&x| Object::Real(x as f64)).collect())
}

fn text_string(s: &str) -> Object {
    if s.is_ascii() {
        Object::String(s.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut b = vec![0xFE, 0xFF];
        for u in s.encode_utf16() {
            b.extend_from_slice(&u.to_be_bytes());
        }
        Object::String(b, StringFormat::Hexadecimal)
    }
}

fn ellipse_ops(b: [f32; 4]) -> String {
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let (rx, ry) = ((b[2] - b[0]) / 2.0, (b[3] - b[1]) / 2.0);
    let k = 0.552_284_8;
    let (ox, oy) = (rx * k, ry * k);
    format!(
        "{:.2} {:.2} m {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c h S\n",
        cx + rx, cy,
        cx + rx, cy + oy, cx + ox, cy + ry, cx, cy + ry,
        cx - ox, cy + ry, cx - rx, cy + oy, cx - rx, cy,
        cx - rx, cy - oy, cx - ox, cy - ry, cx, cy - ry,
        cx + ox, cy - ry, cx + rx, cy - oy, cx + rx, cy
    )
}

/// 이미지 XObject(알파는 SMask). 큰 이미지는 줄인다.
fn image_xobject(doc: &mut Document, img: &RgbaImage) -> Result<ObjectId> {
    let small;
    let img = if img.width() > 1600 {
        let h = (img.height() as f32 * 1600.0 / img.width() as f32).round().max(1.0) as u32;
        small = image::imageops::resize(img, 1600, h, image::imageops::FilterType::Triangle);
        &small
    } else {
        img
    };
    let (w, h) = img.dimensions();
    let alpha: Vec<u8> = img.pixels().map(|p| p.0[3]).collect();
    let rgb: Vec<u8> = img.pixels().flat_map(|p| [p.0[0], p.0[1], p.0[2]]).collect();
    let mut dict = dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
        "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
    };
    if alpha.iter().any(|&a| a != 255) {
        let mut sm = Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8 },
            alpha,
        );
        sm.compress()?;
        dict.set("SMask", doc.add_object(sm));
    }
    let mut s = Stream::new(dict, rgb);
    s.compress()?;
    Ok(doc.add_object(s))
}

/// 주석 하나의 그리기 명령·자원·주석 사전 항목
struct Built {
    subtype: &'static str,
    rect: [f32; 4],
    ops: String,
    resources: Dictionary,
    extra: Dictionary,
}

fn build(doc: &mut Document, a: &Annot, g: &PageGeom) -> Result<Built> {
    let mut resources = Dictionary::new();
    let mut extra = Dictionary::new();
    let rect = a.bounds(g);
    let (subtype, ops) = match a {
        Annot::Mark { kind, quads, color } => {
            let mut ops = String::new();
            let mut qp = vec![];
            for q in quads {
                let (x0, y0, x1, y1) = (q[0], q[1], q[2], q[3]);
                qp.extend([x0, y1, x1, y1, x0, y0, x1, y0]);
                let h = y1 - y0;
                let _ = match kind {
                    Mark::Highlight => writeln!(ops, "{x0:.2} {y0:.2} {:.2} {h:.2} re f", x1 - x0),
                    Mark::Underline => writeln!(ops, "{x0:.2} {:.2} {:.2} {:.2} re f", y0 + h * 0.12, x1 - x0, (h * 0.07).max(0.6)),
                    Mark::StrikeOut => writeln!(ops, "{x0:.2} {:.2} {:.2} {:.2} re f", y0 + h * 0.42, x1 - x0, (h * 0.07).max(0.6)),
                };
            }
            extra.set("QuadPoints", nums(&qp));
            let prefix = if *kind == Mark::Highlight {
                resources.set("ExtGState", dictionary! { "GS0" => dictionary! { "Type" => "ExtGState", "BM" => "Multiply" } });
                "/GS0 gs "
            } else {
                ""
            };
            let sub = match kind {
                Mark::Highlight => "Highlight",
                Mark::Underline => "Underline",
                Mark::StrikeOut => "StrikeOut",
            };
            (sub, format!("{prefix}{} rg\n{ops}", rgb(*color)))
        }
        Annot::Ink { strokes, color, width } => {
            let mut ops = format!("{width:.2} w 1 J 1 j {} RG\n", rgb(*color));
            let mut list = vec![];
            for s in strokes {
                let Some(first) = s.first() else { continue };
                let _ = write!(ops, "{:.2} {:.2} m ", first[0], first[1]);
                if s.len() == 1 {
                    let _ = write!(ops, "{:.2} {:.2} l ", first[0] + 0.01, first[1]);
                }
                for p in &s[1..] {
                    let _ = write!(ops, "{:.2} {:.2} l ", p[0], p[1]);
                }
                ops.push_str("S\n");
                list.push(nums(&s.iter().flat_map(|p| [p[0], p[1]]).collect::<Vec<_>>()));
            }
            extra.set("InkList", Object::Array(list));
            extra.set("BS", dictionary! { "W" => *width });
            ("Ink", ops)
        }
        Annot::Rect { a, b, color, width } => {
            let r = bounds_of([*a, *b]);
            extra.set("BS", dictionary! { "W" => *width });
            ("Square", format!("{width:.2} w 0 j {} RG\n{:.2} {:.2} {:.2} {:.2} re S\n", rgb(*color), r[0], r[1], r[2] - r[0], r[3] - r[1]))
        }
        Annot::Ellipse { a, b, color, width } => {
            extra.set("BS", dictionary! { "W" => *width });
            ("Circle", format!("{width:.2} w {} RG\n{}", rgb(*color), ellipse_ops(bounds_of([*a, *b]))))
        }
        Annot::Arrow { a, b, color, width } => {
            let h = arrow_head(*a, *b, *width);
            let base = [(h[1][0] + h[2][0]) / 2.0, (h[1][1] + h[2][1]) / 2.0];
            extra.set("L", nums(&[a[0], a[1], b[0], b[1]]));
            extra.set("LE", vec![Object::Name(b"None".to_vec()), Object::Name(b"ClosedArrow".to_vec())]);
            extra.set("IC", color_array(*color));
            extra.set("BS", dictionary! { "W" => *width });
            let c = rgb(*color);
            (
                "Line",
                format!(
                    "{width:.2} w 1 J {c} RG {c} rg\n{:.2} {:.2} m {:.2} {:.2} l S\n{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l h f\n",
                    a[0], a[1], base[0], base[1], h[0][0], h[0][1], h[1][0], h[1][1], h[2][0], h[2][1]
                ),
            )
        }
        Annot::Text { at, text, color, size } => {
            extra.set("Contents", text_string(text));
            extra.set("DA", Object::string_literal(format!("/Helv {size:.1} Tf {} rg", rgb(*color))));
            extra.set("BS", dictionary! { "W" => 0 });
            ("FreeText", format!("{} rg\n{}", rgb(*color), text_ops(g, *at, text, *size)))
        }
        Annot::Image { at, w, h, img } => {
            let id = image_xobject(doc, img)?;
            resources.set("XObject", dictionary! { "Im0" => id });
            let (r, d) = (g.right(), g.down());
            // 이미지 단위 정사각형 (0,0)=왼쪽 아래 → 화면 왼쪽 아래 모서리
            let e = [at[0] + d[0] * h, at[1] + d[1] * h];
            (
                "Stamp",
                format!("q {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} cm /Im0 Do Q\n", r[0] * w, r[1] * w, -d[0] * h, -d[1] * h, e[0], e[1]),
            )
        }
    };
    Ok(Built { subtype, rect, ops, resources, extra })
}

fn pdf_date() -> String {
    chrono::Local::now().format("D:%Y%m%d%H%M%S").to_string()
}

/// 참조이면 따라가서 사전을 복사해 온다
fn resolve_dict(doc: &Document, o: Option<&Object>) -> Dictionary {
    match o {
        Some(Object::Dictionary(d)) => d.clone(),
        Some(Object::Reference(id)) => doc.get_dictionary(*id).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    }
}

/// 페이지 사전에 주석을 넣는다. `flatten`이면(또는 서명 이미지이면) 페이지 내용에 굳힌다.
pub fn apply(doc: &mut Document, page: &mut Dictionary, annots: &[Annot], g: &PageGeom, flatten: bool) -> Result<()> {
    if annots.is_empty() {
        return Ok(());
    }
    let mut annot_refs: Vec<Object> = match page.get(b"Annots") {
        Ok(Object::Array(a)) => a.clone(),
        Ok(Object::Reference(id)) => doc.get_object(*id).and_then(Object::as_array).cloned().unwrap_or_default(),
        _ => vec![],
    };
    let mut flat_ops = String::new();
    let mut flat_forms: Vec<(String, ObjectId)> = vec![];
    let date = pdf_date();
    for (i, a) in annots.iter().enumerate() {
        let b = build(doc, a, g)?;
        if b.ops.trim().is_empty() {
            continue;
        }
        let r = b.rect;
        let ap = Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => nums(&r), "Resources" => b.resources },
            b.ops.into_bytes(),
        );
        let ap_id = doc.add_object(ap);
        if flatten || matches!(a, Annot::Image { .. }) {
            let name = format!("LsAn{i}");
            let _ = writeln!(flat_ops, "q /{name} Do Q");
            flat_forms.push((name, ap_id));
            continue;
        }
        let mut d = dictionary! {
            "Type" => "Annot", "Subtype" => b.subtype, "Rect" => nums(&r), "F" => 4,
            "NM" => Object::string_literal(format!("litesuite-{}-{i}", std::process::id())),
            "M" => Object::string_literal(date.clone()),
            "AP" => dictionary! { "N" => ap_id },
        };
        if let Some(c) = match a {
            Annot::Mark { color, .. } | Annot::Ink { color, .. } | Annot::Rect { color, .. } | Annot::Ellipse { color, .. } | Annot::Arrow { color, .. } | Annot::Text { color, .. } => Some(*color),
            Annot::Image { .. } => None,
        } {
            d.set("C", color_array(c));
        }
        for (k, v) in b.extra {
            d.set(k, v);
        }
        annot_refs.push(Object::Reference(doc.add_object(d)));
    }
    if !annot_refs.is_empty() {
        page.set("Annots", Object::Array(annot_refs));
    }
    if !flat_forms.is_empty() {
        // 자원: 여러 페이지가 함께 쓰는 사전일 수 있으므로 복사해서 바꾼다
        let mut res = resolve_dict(doc, page.get(b"Resources").ok());
        let mut xo = resolve_dict(doc, res.get(b"XObject").ok());
        for (name, id) in &flat_forms {
            xo.set(name.as_bytes().to_vec(), *id);
        }
        res.set("XObject", xo);
        page.set("Resources", res);
        // 원래 내용을 q … Q로 감싸 그래픽 상태가 새지 않게 한 뒤 덧그린다
        let mut contents: Vec<Object> = match page.get(b"Contents") {
            Ok(Object::Array(a)) => a.clone(),
            Ok(o @ Object::Reference(_)) => vec![o.clone()],
            _ => vec![],
        };
        let pre = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
        let post = doc.add_object(Stream::new(dictionary! {}, format!("\nQ\n{flat_ops}").into_bytes()));
        contents.insert(0, Object::Reference(pre));
        contents.push(Object::Reference(post));
        page.set("Contents", Object::Array(contents));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_roundtrip_all_rotations() {
        for rot in [0, 90, 180, 270] {
            let g = PageGeom { x0: 10.0, y0: 20.0, x1: 610.0, y1: 820.0, rot };
            for (u, v) in [(0.1, 0.2), (0.9, 0.05), (0.5, 0.5)] {
                let p = g.to_user(u, v);
                let (u2, v2) = g.to_display(p);
                assert!((u - u2).abs() < 1e-5 && (v - v2).abs() < 1e-5, "rot {rot}");
            }
            // 화면 오른쪽으로 조금 가면 right 벡터 방향
            let a = g.to_user(0.5, 0.5);
            let b = g.to_user(0.6, 0.5);
            let r = g.right();
            assert!(((b[0] - a[0]) * r[0] + (b[1] - a[1]) * r[1]) > 0.0, "rot {rot}");
            let c = g.to_user(0.5, 0.6);
            let d = g.down();
            assert!(((c[0] - a[0]) * d[0] + (c[1] - a[1]) * d[1]) > 0.0, "rot {rot}");
        }
        // 회전 0: 화면 왼쪽 위 = (x0, y1)
        let g = PageGeom { x0: 0.0, y0: 0.0, x1: 100.0, y1: 200.0, rot: 0 };
        assert_eq!(g.to_user(0.0, 0.0), [0.0, 200.0]);
    }

    #[test]
    fn groups_chars_into_lines() {
        let mk = |ch, x: f32, y: f32| CharBox { ch, b: [x, y, x + 6.0, y + 10.0] };
        let chars = vec![mk('a', 10.0, 100.0), mk('b', 16.0, 100.0), mk(' ', 22.0, 100.0), mk('c', 28.0, 100.0), mk('d', 10.0, 85.0), mk('e', 16.0, 85.0)];
        let r = line_rects(&chars, 1, 4);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], [16.0, 100.0, 34.0, 110.0]);
        assert_eq!(r[1], [10.0, 85.0, 16.0, 95.0]);
        assert_eq!(char_near(&chars, [11.0, 101.0], 2.0), Some(0));
        assert_eq!(char_near(&chars, [200.0, 300.0], 5.0), None);
    }

    #[test]
    fn text_box_has_size() {
        let (w, h) = text_size("가나다\nabc", 20.0);
        assert!(w > 20.0 && h > 40.0, "{w} {h}");
    }
}

#[cfg(test)]
mod pdf_tests {
    use super::*;
    use crate::ops;

    /// 글자가 있는 시험용 PDF(Helvetica, 3줄). `rotate`는 페이지 /Rotate.
    pub fn sample_pdf(rotate: i64) -> Document {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
        let content = "BT /F1 18 Tf 72 720 Td (The quick brown fox jumps) Tj 0 -30 Td (over the lazy dog 2026) Tj 0 -30 Td (Third line of text) Tj ET";
        let c = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => c, "Rotate" => rotate,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        });
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }));
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        doc
    }

    pub fn all_kinds(g: &PageGeom) -> Vec<Annot> {
        let sig = {
            let mut img = RgbaImage::from_pixel(200, 80, image::Rgba([0, 0, 0, 0]));
            for x in 10..190 {
                let y = (40.0 + 25.0 * ((x as f32) / 20.0).sin()) as u32;
                for dy in 0..4 {
                    img.put_pixel(x, y + dy, image::Rgba([20, 40, 160, 255]));
                }
            }
            Arc::new(img)
        };
        let _ = g;
        vec![
            Annot::Mark { kind: Mark::Highlight, quads: vec![[70.0, 714.0, 300.0, 738.0]], color: [255, 230, 0] },
            Annot::Mark { kind: Mark::Underline, quads: vec![[70.0, 684.0, 280.0, 708.0]], color: [220, 30, 30] },
            Annot::Mark { kind: Mark::StrikeOut, quads: vec![[70.0, 654.0, 230.0, 678.0]], color: [30, 30, 220] },
            Annot::Ink { strokes: vec![vec![[80.0, 500.0], [120.0, 540.0], [160.0, 500.0], [200.0, 540.0]]], color: [0, 150, 0], width: 3.0 },
            Annot::Rect { a: [300.0, 450.0], b: [450.0, 550.0], color: [220, 30, 30], width: 2.5 },
            Annot::Ellipse { a: [300.0, 300.0], b: [450.0, 400.0], color: [30, 30, 220], width: 2.5 },
            Annot::Arrow { a: [100.0, 300.0], b: [250.0, 400.0], color: [220, 30, 30], width: 3.0 },
            Annot::Text { at: [80.0, 250.0], text: "한글 메모 Hello\n둘째 줄".into(), color: [200, 0, 0], size: 20.0 },
            Annot::Image { at: [350.0, 200.0], w: 150.0, h: 60.0, img: sig },
        ]
    }

    #[test]
    fn writes_all_kinds_and_flattens() {
        let dir = std::env::var("LITEPDF_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join(format!("litepdf-annot-{}", std::process::id())));
        std::fs::create_dir_all(&dir).unwrap();
        for rot in [0, 90] {
            let src = sample_pdf(rot);
            let picks = ops::all_picks(0, 1);
            let g = ops::page_geom(&src, 1, 0).unwrap();
            assert_eq!(g.rot, rot);
            let mut map = std::collections::HashMap::new();
            map.insert(picks[0].uid, all_kinds(&g));
            for flatten in [false, true] {
                let mut out = ops::compose_annotated(&[&src], &picks, &map, flatten).unwrap();
                let path = dir.join(format!("annot_r{rot}_{}.pdf", if flatten { "flat" } else { "annots" }));
                ops::save(&mut out, &path).unwrap();
                let back = ops::load(&path, None).unwrap();
                let page = back.get_pages()[&1];
                let pd = back.get_dictionary(page).unwrap();
                let n = match pd.get(b"Annots") {
                    Ok(Object::Array(a)) => a.len(),
                    _ => 0,
                };
                // 서명은 늘 굳히므로 평탄화하지 않으면 8개, 평탄화하면 0개
                assert_eq!(n, if flatten { 0 } else { 8 }, "rot {rot} flatten {flatten}");
                let subtypes: Vec<String> = match pd.get(b"Annots") {
                    Ok(Object::Array(a)) => a
                        .iter()
                        .filter_map(|r| back.get_dictionary(r.as_reference().ok()?).ok()?.get(b"Subtype").ok()?.as_name().ok().map(|n| String::from_utf8_lossy(n).into_owned()))
                        .collect(),
                    _ => vec![],
                };
                if !flatten {
                    assert_eq!(subtypes, ["Highlight", "Underline", "StrikeOut", "Ink", "Square", "Circle", "Line", "FreeText"]);
                }
            }
        }
    }
}
