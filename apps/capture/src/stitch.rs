//! 스크롤 캡처 이어붙이기. 같은 영역을 스크롤하며 찍은 장면들에서
//! 얼마나 밀렸는지(겹친 줄)를 줄 단위 해시로 찾아 새로 나온 줄만 아래에 붙인다.
//! 위·아래에 고정된 부분(머리글·바닥글)은 한 번만 넣고, 오른쪽 끝 스크롤 막대는 비교에서 뺀다.

use image::RgbaImage;
use std::hash::{Hash, Hasher};

/// 오른쪽 끝에서 비교하지 않을 폭(스크롤 막대)
const IGNORE_RIGHT: u32 = 24;
/// 이만큼 이상 줄이 맞아야 같은 장면이 밀린 것으로 본다
const MIN_MATCH: f32 = 0.97;

fn row_hashes(img: &RgbaImage) -> Vec<u64> {
    let w = img.width();
    let use_w = if w > IGNORE_RIGHT * 4 { w - IGNORE_RIGHT } else { w };
    let stride = (w * 4) as usize;
    img.as_raw()
        .chunks_exact(stride)
        .map(|row| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            row[..(use_w * 4) as usize].hash(&mut h);
            h.finish()
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// 새 줄 수
    Added(u32),
    /// 화면이 그대로(끝까지 내려옴)
    NoChange,
    /// 이전 장면과 이어지는 곳을 못 찾음
    Lost,
}

pub struct Stitcher {
    /// 지금까지 이어붙인 줄(바닥글 빼고)
    rows: Vec<u8>,
    width: u32,
    last: RgbaImage,
    last_hashes: Vec<u64>,
    /// 처음 밀림을 찾을 때 정해지는 바닥글 줄 수
    footer: Option<u32>,
    pub frames: usize,
}

impl Stitcher {
    pub fn new(first: RgbaImage) -> Stitcher {
        let last_hashes = row_hashes(&first);
        Stitcher { rows: first.as_raw().clone(), width: first.width(), last: first, last_hashes, footer: None, frames: 1 }
    }

    pub fn height(&self) -> u32 {
        (self.rows.len() / (self.width as usize * 4)) as u32
    }

    pub fn push(&mut self, frame: RgbaImage) -> Step {
        if frame.dimensions() != self.last.dimensions() {
            return Step::Lost;
        }
        let hn = row_hashes(&frame);
        let hp = &self.last_hashes;
        let h = hn.len();
        if hn == *hp {
            return Step::NoChange;
        }
        let cap = h / 3;
        let top = hp.iter().zip(&hn).take_while(|(a, b)| a == b).count().min(cap);
        let bottom = hp.iter().rev().zip(hn.iter().rev()).take_while(|(a, b)| a == b).count().min(cap);
        let (b0, b1) = (top, h - bottom);
        let band = b1 - b0;
        let min_overlap = (band / 8).max(8);
        let mut best: Option<(f32, usize)> = None;
        for s in 1..band.saturating_sub(min_overlap) {
            let n = band - s;
            let same = (0..n).filter(|&i| hn[b0 + i] == hp[b0 + s + i]).count();
            let score = same as f32 / n as f32;
            if best.is_none_or(|(bs, _)| score > bs + 1e-6) {
                best = Some((score, s));
            }
        }
        let Some((score, s)) = best else { return Step::Lost };
        if score < MIN_MATCH {
            return Step::Lost;
        }
        let stride = self.width as usize * 4;
        // 처음 밀림에서 바닥글을 정하고, 이어붙인 결과에서 바닥글을 뗀다
        let footer = *self.footer.get_or_insert_with(|| {
            self.rows.truncate(self.rows.len() - bottom * stride);
            bottom as u32
        }) as usize;
        let end = h - footer;
        let start = end.saturating_sub(s);
        self.rows.extend_from_slice(&frame.as_raw()[start * stride..end * stride]);
        self.last = frame;
        self.last_hashes = hn;
        self.frames += 1;
        Step::Added((end - start) as u32)
    }

    /// 이어붙인 결과 + 마지막 장면의 바닥글
    pub fn finish(self) -> RgbaImage {
        let stride = self.width as usize * 4;
        let mut rows = self.rows;
        let footer = self.footer.unwrap_or(0) as usize;
        let h = self.last.height() as usize;
        rows.extend_from_slice(&self.last.as_raw()[(h - footer) * stride..]);
        let height = (rows.len() / stride) as u32;
        RgbaImage::from_raw(self.width, height, rows).expect("크기 계산")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// 긴 문서(줄마다 다른 무늬)
    fn page(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            let v = (y.wrapping_mul(2654435761) >> 7) as u8;
            if (x / 7 + y / 11) % 5 == 0 {
                Rgba([v, v / 2, 255 - v, 255])
            } else {
                Rgba([250, 250, 250, 255])
            }
        })
    }

    /// 머리글·바닥글이 고정된 창으로 `off`만큼 내려 본 장면(스크롤 막대 위치도 바뀜)
    fn view(doc: &RgbaImage, off: u32, vh: u32, header: u32, footer: u32) -> RgbaImage {
        let w = doc.width();
        let body = vh - header - footer;
        RgbaImage::from_fn(w, vh, |x, y| {
            if x >= w - 12 {
                let thumb = off * vh / doc.height();
                return if y >= thumb && y < thumb + 30 { Rgba([90, 90, 90, 255]) } else { Rgba([220, 220, 220, 255]) };
            }
            if y < header {
                Rgba([30, 60, 200, 255])
            } else if y >= header + body {
                Rgba([20, 20, 20, 255])
            } else {
                *doc.get_pixel(x, off + y - header)
            }
        })
    }

    #[test]
    fn stitches_with_sticky_parts() {
        let (w, vh, header, footer) = (300, 400, 40, 25);
        let doc = page(w, 1500);
        let body = vh - header - footer;
        let max_off = doc.height() - body;
        let mut offs: Vec<u32> = (0..).map(|i| i * 113).take_while(|o| *o < max_off).collect();
        offs.push(max_off);
        let mut st = Stitcher::new(view(&doc, 0, vh, header, footer));
        for &o in &offs[1..] {
            assert!(matches!(st.push(view(&doc, o, vh, header, footer)), Step::Added(_)), "off {o}");
        }
        assert_eq!(st.push(view(&doc, max_off, vh, header, footer)), Step::NoChange);
        let out = st.finish();
        assert_eq!(out.height(), header + doc.height() + footer);
        for y in [0, header - 1, header, header + 700, header + doc.height() - 1, out.height() - 1] {
            for x in [0, 150, w - 30] {
                let expect = if y < header {
                    Rgba([30, 60, 200, 255])
                } else if y >= header + doc.height() {
                    Rgba([20, 20, 20, 255])
                } else {
                    *doc.get_pixel(x, y - header)
                };
                assert_eq!(*out.get_pixel(x, y), expect, "({x},{y})");
            }
        }
    }

    #[test]
    fn detects_unrelated_frame() {
        let doc = page(200, 900);
        let other = RgbaImage::from_fn(200, 300, |x, y| Rgba([(x * 3) as u8, (y * 5) as u8, 7, 255]));
        let mut st = Stitcher::new(view(&doc, 0, 300, 0, 0));
        assert_eq!(st.push(other), Step::Lost);
    }
}
