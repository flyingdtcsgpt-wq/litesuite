//! 손으로 그리는 스케치 판.
//!
//! 그린 선은 점 목록으로 들고 있다가(되돌리기가 쉽다), 메모에 넣을 때 흰 종이 위에 그려 PNG로 만든다.
//! 그린 곳만 잘라서, 화면에서 그리던 크기 그대로 저장한다(작은 낙서가 큰 흰 그림이 되지 않는다).

use suite_ui::egui::{self, Color32, Pos2, Rect};

/// 종이 크기(화소).
pub const PAPER: [u32; 2] = [1400, 1000];
const PAPER_COLOR: Color32 = Color32::WHITE;

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// 종이 좌표(화소)
    pub points: Vec<Pos2>,
    pub color: Color32,
    pub width: f32,
}

pub struct Sketch {
    lines: Vec<Line>,
    undone: Vec<Line>,
    drawing: bool,
    pub color: Color32,
    pub width: f32,
    pub eraser: bool,
    /// 그리던 화면에서 종이 1화소가 차지한 화면 화소 수. 메모에 넣을 그림을 이 배율로 그려 낸다
    scale: f32,
}

impl Default for Sketch {
    fn default() -> Self {
        Sketch { lines: vec![], undone: vec![], drawing: false, color: Color32::from_rgb(30, 30, 30), width: 4.0, eraser: false, scale: 0.5 }
    }
}

const COLORS: [(Color32, &str); 6] = [
    (Color32::from_rgb(30, 30, 30), "검정"),
    (Color32::from_rgb(214, 48, 49), "빨강"),
    (Color32::from_rgb(9, 132, 227), "파랑"),
    (Color32::from_rgb(0, 148, 50), "초록"),
    (Color32::from_rgb(243, 156, 18), "주황"),
    (Color32::from_rgb(255, 234, 100), "형광"),
];

impl Sketch {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(l) = self.lines.pop() {
            self.undone.push(l);
        }
    }

    pub fn redo(&mut self) {
        if let Some(l) = self.undone.pop() {
            self.lines.push(l);
        }
    }

    /// 도구 줄과 종이를 그린다.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            for (color, name) in COLORS {
                let selected = !self.eraser && self.color == color;
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
                ui.painter().circle_filled(rect.center(), 8.0, color);
                // 어두운 바탕에서 검정이 묻히지 않게 가는 테를 두른다
                ui.painter().circle_stroke(rect.center(), 8.0, egui::Stroke::new(1.0, ui.visuals().weak_text_color()));
                if selected {
                    ui.painter().circle_stroke(rect.center(), 10.5, egui::Stroke::new(2.0, ui.visuals().strong_text_color()));
                }
                if resp.on_hover_text(name).clicked() {
                    self.color = color;
                    self.eraser = false;
                }
            }
            ui.separator();
            for (w, name) in [(2.0, "가늘게"), (4.0, "보통"), (9.0, "굵게"), (20.0, "아주 굵게")] {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 22.0), egui::Sense::click());
                let color = if self.width == w { ui.visuals().strong_text_color() } else { ui.visuals().weak_text_color() };
                ui.painter().line_segment([rect.left_center() + egui::vec2(3.0, 0.0), rect.right_center() - egui::vec2(3.0, 0.0)], egui::Stroke::new((w * 0.5_f32).clamp(1.5, 8.0), color));
                if resp.on_hover_text(name).clicked() {
                    self.width = w;
                }
            }
            ui.separator();
            ui.toggle_value(&mut self.eraser, "지우개");
            if ui.add_enabled(!self.lines.is_empty(), egui::Button::new("↶")).on_hover_text("되돌리기 (Ctrl+Z)").clicked() {
                self.undo();
            }
            if ui.add_enabled(!self.undone.is_empty(), egui::Button::new("↷")).on_hover_text("다시 하기 (Ctrl+Y)").clicked() {
                self.redo();
            }
            if ui.add_enabled(!self.lines.is_empty(), egui::Button::new("모두 지우기")).clicked() {
                self.undone.extend(self.lines.drain(..).rev());
            }
        });
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z)) {
            self.undo();
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Y)) {
            self.redo();
        }

        // 종이: 남은 자리에 비율을 지켜 맞춘다
        let avail = ui.available_size();
        let scale = (avail.x / PAPER[0] as f32).min(avail.y / PAPER[1] as f32).max(0.05);
        let size = egui::vec2(PAPER[0] as f32, PAPER[1] as f32) * scale;
        self.scale = scale * ui.ctx().pixels_per_point();
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::drag());
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 4.0, PAPER_COLOR);
        let to_paper = |p: Pos2| ((p - rect.min) / scale).to_pos2();
        let to_screen = |p: Pos2| rect.min + p.to_vec2() * scale;

        if resp.drag_started() {
            if let Some(p) = resp.interact_pointer_pos() {
                let (color, width) = if self.eraser { (PAPER_COLOR, self.width * 4.0) } else { (self.color, self.width) };
                self.lines.push(Line { points: vec![to_paper(p)], color, width });
                self.undone.clear();
                self.drawing = true;
            }
        }
        if self.drawing {
            // 빠르게 그어도 꺾이지 않게, 이번 프레임에 들어온 움직임을 모두 잇는다
            let moves: Vec<Pos2> = ui.input(|i| i.events.iter().filter_map(|e| if let egui::Event::PointerMoved(p) = e { Some(*p) } else { None }).collect());
            if let Some(line) = self.lines.last_mut() {
                for p in moves {
                    let p = to_paper(p);
                    if line.points.last().is_none_or(|q| q.distance(p) > 0.7) {
                        line.points.push(p);
                    }
                }
            }
            if !resp.dragged() {
                self.drawing = false;
            }
        }
        for line in &self.lines {
            let stroke = egui::Stroke::new((line.width * scale).max(1.0), line.color);
            match line.points.as_slice() {
                [only] => {
                    painter.circle_filled(to_screen(*only), stroke.width / 2.0, line.color);
                }
                points => {
                    painter.add(egui::Shape::line(points.iter().map(|p| to_screen(*p)).collect(), stroke));
                }
            }
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        painter.rect_stroke(rect, 4.0, egui::Stroke::new(1.0, ui.visuals().weak_text_color()), egui::StrokeKind::Inside);
    }

    /// 그린 것을 흰 종이 위에 그려 낸다: (너비, 높이, RGBA). 그린 곳 둘레만 잘라, 화면에서 보던 크기로 만든다.
    pub fn render(&self) -> (u32, u32, Vec<u8>) {
        render(&self.lines, self.scale.clamp(0.3, 2.0))
    }
}

/// 선들이 차지하는 네모(종이 안쪽으로 자른 것).
fn bounds(lines: &[Line]) -> Option<Rect> {
    let mut rect = Rect::NOTHING;
    // 지우개 선(종이 색)은 그린 것으로 치지 않는다
    for line in lines.iter().filter(|l| l.color != PAPER_COLOR) {
        for p in &line.points {
            rect = rect.union(Rect::from_center_size(*p, egui::Vec2::splat(line.width)));
        }
    }
    let paper = Rect::from_min_size(Pos2::ZERO, egui::vec2(PAPER[0] as f32, PAPER[1] as f32));
    (rect.is_positive()).then(|| rect.expand(24.0).intersect(paper))
}

/// `scale`: 종이 1화소를 그림 몇 화소로 그릴지.
fn render(lines: &[Line], scale: f32) -> (u32, u32, Vec<u8>) {
    let area = bounds(lines).unwrap_or(Rect::from_min_size(Pos2::ZERO, egui::vec2(64.0, 64.0)));
    let (x0, y0) = (area.min.x.floor(), area.min.y.floor());
    let w = (((area.max.x.ceil() - x0) * scale).ceil() as u32).max(16);
    let h = (((area.max.y.ceil() - y0) * scale).ceil() as u32).max(16);
    let mut out = [PAPER_COLOR.r(), PAPER_COLOR.g(), PAPER_COLOR.b(), 255].repeat((w * h) as usize);
    for line in lines {
        let color = [line.color.r(), line.color.g(), line.color.b()];
        let shifted: Vec<Pos2> = line.points.iter().map(|p| egui::pos2((p.x - x0) * scale, (p.y - y0) * scale)).collect();
        let segments: Vec<[Pos2; 2]> = match shifted.as_slice() {
            [only] => vec![[*only, *only]],
            points => points.windows(2).map(|s| [s[0], s[1]]).collect(),
        };
        for [a, b] in segments {
            draw_segment(&mut out, w, h, a, b, line.width * scale / 2.0, color);
        }
    }
    (w, h, out)
}

/// 끝이 둥근 굵은 선분 하나를 가장자리를 부드럽게 해서 그린다.
fn draw_segment(out: &mut [u8], w: u32, h: u32, a: Pos2, b: Pos2, radius: f32, color: [u8; 3]) {
    let reach = radius + 1.0;
    let x_from = (a.x.min(b.x) - reach).floor().max(0.0) as u32;
    let x_to = ((a.x.max(b.x) + reach).ceil().max(0.0) as u32).min(w);
    let y_from = (a.y.min(b.y) - reach).floor().max(0.0) as u32;
    let y_to = ((a.y.max(b.y) + reach).ceil().max(0.0) as u32).min(h);
    let ab = b - a;
    let len2 = ab.length_sq();
    for y in y_from..y_to {
        for x in x_from..x_to {
            let p = egui::pos2(x as f32 + 0.5, y as f32 + 0.5);
            let t = if len2 > 0.0 { ((p - a).dot(ab) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let cover = (radius + 0.5 - p.distance(a + ab * t)).clamp(0.0, 1.0);
            if cover > 0.0 {
                let px = &mut out[((y * w + x) * 4) as usize..][..3];
                for (dst, src) in px.iter_mut().zip(color) {
                    *dst = (*dst as f32 + (src as f32 - *dst as f32) * cover).round() as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(points: &[(f32, f32)], color: Color32, width: f32) -> Line {
        Line { points: points.iter().map(|(x, y)| egui::pos2(*x, *y)).collect(), color, width }
    }

    #[test]
    fn strokes_are_drawn_on_white_paper_cropped_to_what_was_drawn() {
        let red = Color32::from_rgb(200, 0, 0);
        let lines = [line(&[(400.0, 300.3), (500.0, 300.3)], red, 10.0)];
        let (w, h, px) = render(&lines, 1.0);
        // 선(100×10) 둘레로 24화소씩 여백
        assert_eq!((w, h), (158, 59));
        let at = |x: u32, y: u32| -> [u8; 4] { px[((y * w + x) * 4) as usize..][..4].try_into().unwrap() };
        assert_eq!(at(79, 29), [200, 0, 0, 255], "선 한가운데");
        assert_eq!(at(79, 10), [255, 255, 255, 255], "선 밖은 흰 종이");
        assert_eq!(at(2, 2), [255, 255, 255, 255]);
        // 가장자리는 부드럽게(중간 값)
        let edge = at(79, 24);
        assert!(edge[1] > 0 && edge[1] < 255, "{edge:?}");
        // 끝은 둥글다: 선 끝에서 반지름 안쪽은 칠해져 있다
        assert_eq!(at(26, 29), [200, 0, 0, 255]);
    }

    #[test]
    fn the_eraser_paints_paper_and_dots_are_kept() {
        let black = Color32::from_rgb(0, 0, 0);
        let lines = [line(&[(100.0, 100.0), (300.0, 100.0)], black, 8.0), line(&[(200.0, 80.0), (200.0, 120.0)], PAPER_COLOR, 30.0), line(&[(350.0, 100.0)], black, 12.0)];
        let (w, _h, px) = render(&lines, 1.0);
        let origin = (100.0 - 28.0_f32, 100.0 - 30.0_f32);
        let at = |x: f32, y: f32| -> [u8; 4] { px[(((y - origin.1) as u32 * w + (x - origin.0) as u32) * 4) as usize..][..4].try_into().unwrap() };
        assert_eq!(at(150.0, 100.0), [0, 0, 0, 255]);
        assert_eq!(at(200.0, 100.0), [255, 255, 255, 255], "지우개가 지나간 자리");
        assert_eq!(at(350.0, 100.0), [0, 0, 0, 255], "점 하나도 그려진다");
        // 지우개 선만 있으면 그린 것이 없는 것으로 친다
        assert!(bounds(&[line(&[(10.0, 10.0), (20.0, 20.0)], PAPER_COLOR, 30.0)]).is_none());
        assert_eq!(render(&[], 1.0).0, 64);
    }

    #[test]
    fn the_picture_comes_out_at_the_size_it_was_drawn_on_screen() {
        let lines = [line(&[(400.0, 300.0), (600.0, 300.0)], Color32::BLACK, 10.0)];
        // 종이를 절반 크기로 보며 그렸으면 그림도 절반 크기다(선 굵기도 같이 준다)
        let (w, h, px) = render(&lines, 0.5);
        assert_eq!((w, h), (129, 29));
        let at = |x: u32, y: u32| -> [u8; 4] { px[((y * w + x) * 4) as usize..][..4].try_into().unwrap() };
        assert_eq!(at(64, 14), [0, 0, 0, 255]);
        assert_eq!(at(64, 9), [255, 255, 255, 255], "굵기 5화소 밖");
        // 화면 배율이 높으면(200%) 그만큼 촘촘하게 그려 낸다
        let s = Sketch { lines: lines.to_vec(), scale: 5.0, ..Default::default() };
        assert_eq!(s.render().0, 258 * 2, "배율은 2배까지만");
    }

    #[test]
    fn undo_and_redo() {
        let mut s = Sketch::default();
        s.lines.push(line(&[(1.0, 1.0)], Color32::BLACK, 2.0));
        s.lines.push(line(&[(2.0, 2.0)], Color32::BLACK, 2.0));
        s.undo();
        assert_eq!(s.lines.len(), 1);
        s.redo();
        assert_eq!(s.lines.len(), 2);
        s.undo();
        s.undo();
        assert!(s.is_empty());
        s.undo();
        s.redo();
        s.redo();
        assert_eq!(s.lines.iter().map(|l| l.points[0].x).collect::<Vec<_>>(), [1.0, 2.0]);
    }
}
