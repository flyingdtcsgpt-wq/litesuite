//! 주석을 이미지에 그려 넣기(tiny-skia). 편집 화면에 보이는 그림과 저장되는 그림이 같도록
//! 확정된 모양은 모두 이 코드로 그린 결과를 화면에 띄운다.

use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub type Pos = [f32; 2];
pub type Rgba = [u8; 4];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Shape {
    Pen { pts: Vec<Pos>, color: Rgba, width: f32 },
    Marker { pts: Vec<Pos>, color: Rgba, width: f32 },
    Rect { a: Pos, b: Pos, color: Rgba, width: f32 },
    Ellipse { a: Pos, b: Pos, color: Rgba, width: f32 },
    Arrow { a: Pos, b: Pos, color: Rgba, width: f32 },
    Text { pos: Pos, text: String, color: Rgba, size: f32 },
    Number { pos: Pos, n: u32, color: Rgba, size: f32 },
    Mosaic { a: Pos, b: Pos, block: u32 },
}

pub fn norm(a: Pos, b: Pos) -> (f32, f32, f32, f32) {
    (a[0].min(b[0]), a[1].min(b[1]), (a[0] - b[0]).abs(), (a[1] - b[1]).abs())
}

/// 화살촉 세 점(끝, 왼쪽, 오른쪽)
pub fn arrow_head(a: Pos, b: Pos, width: f32) -> [Pos; 3] {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = (dx * dx + dy * dy).sqrt().max(1e-3);
    let (ux, uy) = (dx / len, dy / len);
    let head = (width * 4.0).max(12.0).min(len * 0.6);
    let half = head * 0.55;
    let base = [b[0] - ux * head, b[1] - uy * head];
    [b, [base[0] - uy * half, base[1] + ux * half], [base[0] + uy * half, base[1] - ux * half]]
}

pub fn number_radius(size: f32) -> f32 {
    size * 0.7
}

// ───────── 글꼴 ─────────

pub struct Font {
    data: &'static [u8],
    index: u32,
}

/// 시스템 한글 글꼴(없으면 None → 글자는 그리지 않음)
pub fn font() -> Option<&'static Font> {
    static F: OnceLock<Option<Font>> = OnceLock::new();
    F.get_or_init(|| {
        let candidates: &[(&str, u32)] = &[
            (r"C:\Windows\Fonts\malgunbd.ttf", 0),
            (r"C:\Windows\Fonts\malgun.ttf", 0),
            (r"C:\Windows\Fonts\gulim.ttc", 0),
            ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
            ("/usr/share/fonts/truetype/nanum/NanumGothicBold.ttf", 0),
            ("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", 0),
            ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 1),
            ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 1),
            ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
            ("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf", 0),
        ];
        for (p, i) in candidates {
            if let Ok(bytes) = std::fs::read(p) {
                let data: &'static [u8] = Box::leak(bytes.into_boxed_slice());
                if ttf_parser::Face::parse(data, *i).is_ok() {
                    return Some(Font { data, index: *i });
                }
            }
        }
        None
    })
    .as_ref()
}

struct Outline<'a> {
    pb: &'a mut PathBuilder,
    scale: f32,
    x: f32,
    y: f32,
}

impl ttf_parser::OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(self.x + x * self.scale, self.y - y * self.scale);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(self.x + x * self.scale, self.y - y * self.scale);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.pb.quad_to(self.x + x1 * self.scale, self.y - y1 * self.scale, self.x + x * self.scale, self.y - y * self.scale);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.pb.cubic_to(
            self.x + x1 * self.scale,
            self.y - y1 * self.scale,
            self.x + x2 * self.scale,
            self.y - y2 * self.scale,
            self.x + x * self.scale,
            self.y - y * self.scale,
        );
    }
    fn close(&mut self) {
        self.pb.close();
    }
}

/// 여러 줄 글자의 크기(너비, 높이)
pub fn measure(text: &str, size: f32) -> (f32, f32) {
    let Some(f) = font() else { return (0.0, 0.0) };
    let Ok(face) = ttf_parser::Face::parse(f.data, f.index) else { return (0.0, 0.0) };
    let scale = size / face.units_per_em() as f32;
    let w = text
        .lines()
        .map(|l| l.chars().map(|c| face.glyph_index(c).and_then(|g| face.glyph_hor_advance(g)).unwrap_or(0) as f32 * scale).sum::<f32>())
        .fold(0.0, f32::max);
    let lines = text.lines().count().max(1);
    (w, lines as f32 * size * 1.25)
}

/// `pos`는 첫 줄 글자 상자의 왼쪽 위
fn text_path(text: &str, pos: Pos, size: f32) -> Option<tiny_skia::Path> {
    let f = font()?;
    let face = ttf_parser::Face::parse(f.data, f.index).ok()?;
    let scale = size / face.units_per_em() as f32;
    let ascent = face.ascender() as f32 * scale;
    let mut pb = PathBuilder::new();
    for (li, line) in text.lines().enumerate() {
        let mut x = pos[0];
        let y = pos[1] + li as f32 * size * 1.25 + ascent;
        for c in line.chars() {
            if let Some(g) = face.glyph_index(c) {
                face.outline_glyph(g, &mut Outline { pb: &mut pb, scale, x, y });
                x += face.glyph_hor_advance(g).unwrap_or(0) as f32 * scale;
            }
        }
    }
    pb.finish()
}

// ───────── 그리기 ─────────

fn paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], c[3]);
    p.anti_alias = true;
    p
}

fn stroke(width: f32, round: bool) -> Stroke {
    Stroke { width: width.max(0.5), line_cap: if round { LineCap::Round } else { LineCap::Butt }, line_join: if round { LineJoin::Round } else { LineJoin::Miter }, ..Default::default() }
}

fn polyline(pts: &[Pos]) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    let first = pts.first()?;
    pb.move_to(first[0], first[1]);
    if pts.len() == 1 {
        pb.line_to(first[0] + 0.01, first[1]);
    }
    for p in &pts[1..] {
        pb.line_to(p[0], p[1]);
    }
    pb.finish()
}

fn mosaic(pm: &mut Pixmap, a: Pos, b: Pos, block: u32) {
    let (x, y, w, h) = norm(a, b);
    let (pw, ph) = (pm.width() as i64, pm.height() as i64);
    let x0 = (x.floor() as i64).clamp(0, pw);
    let y0 = (y.floor() as i64).clamp(0, ph);
    let x1 = ((x + w).ceil() as i64).clamp(0, pw);
    let y1 = ((y + h).ceil() as i64).clamp(0, ph);
    let block = block.max(2) as i64;
    let data = pm.data_mut();
    let mut by = y0;
    while by < y1 {
        let ey = (by + block).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let ex = (bx + block).min(x1);
            let mut sum = [0u64; 4];
            for yy in by..ey {
                for xx in bx..ex {
                    let i = ((yy * pw + xx) * 4) as usize;
                    for k in 0..4 {
                        sum[k] += data[i + k] as u64;
                    }
                }
            }
            let n = ((ey - by) * (ex - bx)) as u64;
            let avg: Vec<u8> = sum.iter().map(|s| (s / n) as u8).collect();
            for yy in by..ey {
                for xx in bx..ex {
                    let i = ((yy * pw + xx) * 4) as usize;
                    data[i..i + 4].copy_from_slice(&avg);
                }
            }
            bx = ex;
        }
        by = ey;
    }
}

pub fn draw(pm: &mut Pixmap, s: &Shape) {
    let t = Transform::identity();
    match s {
        Shape::Pen { pts, color, width } => {
            if let Some(p) = polyline(pts) {
                pm.stroke_path(&p, &paint(*color), &stroke(*width, true), t, None);
            }
        }
        Shape::Marker { pts, color, width } => {
            if let Some(p) = polyline(pts) {
                let mut pt = paint(*color);
                pt.blend_mode = tiny_skia::BlendMode::Multiply;
                pm.stroke_path(&p, &pt, &Stroke { width: width.max(1.0), line_cap: LineCap::Square, line_join: LineJoin::Round, ..Default::default() }, t, None);
            }
        }
        Shape::Rect { a, b, color, width } => {
            let (x, y, w, h) = norm(*a, *b);
            if let Some(r) = tiny_skia::Rect::from_xywh(x, y, w.max(1.0), h.max(1.0)) {
                pm.stroke_path(&PathBuilder::from_rect(r), &paint(*color), &stroke(*width, false), t, None);
            }
        }
        Shape::Ellipse { a, b, color, width } => {
            let (x, y, w, h) = norm(*a, *b);
            if let Some(p) = tiny_skia::Rect::from_xywh(x, y, w.max(1.0), h.max(1.0)).and_then(PathBuilder::from_oval) {
                pm.stroke_path(&p, &paint(*color), &stroke(*width, true), t, None);
            }
        }
        Shape::Arrow { a, b, color, width } => {
            let head = arrow_head(*a, *b, *width);
            // 선은 화살촉 밑동까지만(끝이 뭉툭해지지 않게)
            let base = [(head[1][0] + head[2][0]) / 2.0, (head[1][1] + head[2][1]) / 2.0];
            if let Some(p) = polyline(&[*a, base]) {
                pm.stroke_path(&p, &paint(*color), &stroke(*width, true), t, None);
            }
            let mut pb = PathBuilder::new();
            pb.move_to(head[0][0], head[0][1]);
            pb.line_to(head[1][0], head[1][1]);
            pb.line_to(head[2][0], head[2][1]);
            pb.close();
            if let Some(p) = pb.finish() {
                pm.fill_path(&p, &paint(*color), FillRule::Winding, t, None);
            }
        }
        Shape::Text { pos, text, color, size } => {
            if let Some(p) = text_path(text, *pos, *size) {
                // 어느 배경에서도 읽히도록 얇은 테두리
                let outline = if (color[0] as u32 + color[1] as u32 + color[2] as u32) > 380 { [0, 0, 0, 200] } else { [255, 255, 255, 200] };
                pm.stroke_path(&p, &paint(outline), &stroke((size / 10.0).max(1.5), true), t, None);
                pm.fill_path(&p, &paint(*color), FillRule::Winding, t, None);
            }
        }
        Shape::Number { pos, n, color, size } => {
            let r = number_radius(*size);
            if let Some(c) = PathBuilder::from_circle(pos[0], pos[1], r) {
                pm.fill_path(&c, &paint(*color), FillRule::Winding, t, None);
                pm.stroke_path(&c, &paint([255, 255, 255, 255]), &stroke((r / 8.0).max(1.5), true), t, None);
            }
            let label = n.to_string();
            let ts = *size * if label.len() > 1 { 0.75 } else { 0.9 };
            let (w, _) = measure(&label, ts);
            if let Some(p) = text_path(&label, [pos[0] - w / 2.0, pos[1] - ts * 0.62], ts) {
                let light = (color[0] as u32 * 299 + color[1] as u32 * 587 + color[2] as u32 * 114) / 1000 > 170;
                pm.fill_path(&p, &paint(if light { [0, 0, 0, 255] } else { [255, 255, 255, 255] }), FillRule::Winding, t, None);
            }
        }
        Shape::Mosaic { a, b, block } => mosaic(pm, *a, *b, *block),
    }
}

/// 투명도가 있을 수 있는 이미지 ↔ tiny-skia(미리 곱한 알파)
fn to_pixmap(img: &RgbaImage) -> Pixmap {
    let mut data = img.as_raw().clone();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
    Pixmap::from_vec(data, tiny_skia::IntSize::from_wh(img.width(), img.height()).expect("크기")).expect("픽스맵")
}

fn from_pixmap(pm: Pixmap) -> RgbaImage {
    let (w, h) = (pm.width(), pm.height());
    let mut data = pm.take();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    RgbaImage::from_raw(w, h, data).expect("크기")
}

/// 바탕 이미지에 모양들을 차례로 그린 결과
pub fn bake(base: &RgbaImage, shapes: &[Shape]) -> RgbaImage {
    if shapes.is_empty() || base.width() == 0 || base.height() == 0 {
        return base.clone();
    }
    let mut pm = to_pixmap(base);
    for s in shapes {
        draw(&mut pm, s);
    }
    from_pixmap(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_change_pixels() {
        let base = RgbaImage::from_pixel(200, 120, image::Rgba([255, 255, 255, 255]));
        let red = [220, 30, 30, 255];
        let out = bake(&base, &[Shape::Rect { a: [10.0, 10.0], b: [60.0, 50.0], color: red, width: 4.0 }]);
        assert_eq!(out.get_pixel(10, 30).0, red);
        assert_eq!(out.get_pixel(35, 30).0, [255, 255, 255, 255]);
        let out = bake(&base, &[Shape::Arrow { a: [10.0, 100.0], b: [190.0, 100.0], color: red, width: 6.0 }]);
        assert_eq!(out.get_pixel(100, 100).0, red);
        assert_eq!(out.get_pixel(187, 100).0, red); // 화살촉
        let out = bake(&base, &[Shape::Marker { pts: vec![[0.0, 60.0], [200.0, 60.0]], color: [255, 230, 0, 255], width: 10.0 }]);
        assert_eq!(out.get_pixel(50, 60).0, [255, 230, 0, 255]); // 흰 바탕에 곱하기 = 형광색
        // 모자이크: 무늬가 평균색으로
        let stripes = RgbaImage::from_fn(40, 40, |x, _| if x % 2 == 0 { image::Rgba([0, 0, 0, 255]) } else { image::Rgba([200, 200, 200, 255]) });
        let out = bake(&stripes, &[Shape::Mosaic { a: [0.0, 0.0], b: [20.0, 20.0], block: 10 }]);
        assert_eq!(out.get_pixel(3, 3).0, [100, 100, 100, 255]);
        assert_eq!(out.get_pixel(30, 30).0, stripes.get_pixel(30, 30).0);
    }

    #[test]
    fn text_draws_when_font_present() {
        if font().is_none() {
            return;
        }
        let base = RgbaImage::from_pixel(200, 80, image::Rgba([255, 255, 255, 255]));
        let out = bake(&base, &[Shape::Text { pos: [5.0, 5.0], text: "한글 ABC".into(), color: [0, 0, 255, 255], size: 32.0 }]);
        let blue = out.pixels().filter(|p| p.0[2] > 200 && p.0[0] < 80).count();
        assert!(blue > 100, "{blue}");
        let (w, h) = measure("한글 ABC", 32.0);
        assert!(w > 80.0 && h >= 40.0);
        let out = bake(&base, &[Shape::Number { pos: [40.0, 40.0], n: 3, color: [220, 30, 30, 255], size: 30.0 }]);
        assert_eq!(out.get_pixel(40 - 17, 40).0, [220, 30, 30, 255]);
    }
}
