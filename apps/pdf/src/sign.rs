//! 서명: 그린 서명·불러온 이미지를 투명 PNG로 `local/pdf/signatures/`에 모아 두고 다시 쓴다.
//! 서명은 이 컴퓨터에만 둔다(동기화하지 않음).

use anyhow::{Context, Result};
use image::{DynamicImage, RgbaImage};
use std::path::{Path, PathBuf};
use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub fn dir() -> PathBuf {
    suite_core::paths::SuitePaths::get().local_dir().join("pdf").join("signatures")
}

/// 저장된 서명(최근 것 먼저)
pub fn list() -> Vec<PathBuf> {
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| suite_core::fsutil::ext_lower(p) == "png")
        .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
        .collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.0));
    v.into_iter().map(|(_, p)| p).collect()
}

pub fn save_new(img: &RgbaImage) -> Result<PathBuf> {
    let d = dir();
    std::fs::create_dir_all(&d)?;
    let path = suite_core::fsutil::unique_path(&d.join(format!("서명 {}.png", chrono::Local::now().format("%Y-%m-%d %H%M%S"))));
    img.save(&path).with_context(|| format!("{} 저장 실패", path.display()))?;
    Ok(path)
}

pub fn load(path: &Path) -> Result<RgbaImage> {
    Ok(image::open(path).with_context(|| format!("{} 열기 실패", path.display()))?.to_rgba8())
}

/// 투명하지 않은 부분만 남기고 둘레를 자른다(여백 `margin`px).
fn crop_to_ink(img: &RgbaImage, margin: u32) -> Option<RgbaImage> {
    let (w, h) = img.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        if p.0[3] > 8 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x0 > x1 {
        return None;
    }
    let (x0, y0) = (x0.saturating_sub(margin), y0.saturating_sub(margin));
    let (x1, y1) = ((x1 + margin).min(w - 1), (y1 + margin).min(h - 1));
    Some(image::imageops::crop_imm(img, x0, y0, x1 - x0 + 1, y1 - y0 + 1).to_image())
}

/// 서명 패드의 획(패드 좌표, pt)을 `scale`배 해상도의 투명 이미지로
pub fn rasterize(strokes: &[Vec<[f32; 2]>], color: [u8; 3], width: f32, scale: f32) -> Option<RgbaImage> {
    let pts = strokes.iter().flatten();
    let (mut mx, mut my) = (0.0f32, 0.0f32);
    for p in pts {
        mx = mx.max(p[0]);
        my = my.max(p[1]);
    }
    let (w, h) = (((mx + width * 2.0) * scale).ceil() as u32 + 2, ((my + width * 2.0) * scale).ceil() as u32 + 2);
    let mut pm = Pixmap::new(w.max(1), h.max(1))?;
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], 255);
    paint.anti_alias = true;
    let stroke = Stroke { width: width * scale, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
    for s in strokes {
        let Some(first) = s.first() else { continue };
        let mut pb = PathBuilder::new();
        pb.move_to(first[0] * scale, first[1] * scale);
        if s.len() == 1 {
            pb.line_to(first[0] * scale + 0.1, first[1] * scale);
        }
        // 점 사이를 중점 2차 곡선으로 이어 매끄럽게
        for win in s.windows(2).skip(1) {
            let (a, b) = (win[0], win[1]);
            pb.quad_to(a[0] * scale, a[1] * scale, (a[0] + b[0]) / 2.0 * scale, (a[1] + b[1]) / 2.0 * scale);
        }
        if let Some(last) = s.last().filter(|_| s.len() > 1) {
            pb.line_to(last[0] * scale, last[1] * scale);
        }
        if let Some(path) = pb.finish() {
            pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
    // 미리 곱한 알파 → 보통 RGBA
    let mut img = RgbaImage::new(pm.width(), pm.height());
    for (dst, src) in img.pixels_mut().zip(pm.pixels()) {
        let c = src.demultiply();
        dst.0 = [c.red(), c.green(), c.blue(), c.alpha()];
    }
    crop_to_ink(&img, (width * scale) as u32 + 2)
}

/// 종이에 쓴 서명 사진·스캔: 흰 바탕을 투명하게 하고 잉크만 남긴다.
/// 이미 투명 배경이 있는 PNG는 그대로 쓴다.
pub fn from_image(img: DynamicImage) -> Option<RgbaImage> {
    let mut rgba = img.to_rgba8();
    let has_alpha = rgba.pixels().any(|p| p.0[3] < 250);
    if !has_alpha {
        // 가장 밝은 쪽을 종이로 본다(그늘진 사진도 되게 상위 5% 밝기 기준)
        let mut lum: Vec<u8> = rgba.pixels().map(|p| luma(p.0)).collect();
        lum.sort_unstable();
        let paper = lum[lum.len() * 95 / 100].max(120) as f32;
        for p in rgba.pixels_mut() {
            let l = luma(p.0) as f32;
            let ink = ((paper - l) / (paper * 0.55)).clamp(0.0, 1.0);
            // 옅은 얼룩은 버리고 잉크는 진하게
            let a = if ink < 0.12 { 0.0 } else { (ink * 1.4).min(1.0) };
            p.0[3] = (a * 255.0) as u8;
        }
    }
    crop_to_ink(&rgba, 4)
}

fn luma(c: [u8; 4]) -> u8 {
    ((c[0] as u32 * 299 + c[1] as u32 * 587 + c[2] as u32 * 114) / 1000) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterize_crops_to_strokes() {
        let s = vec![vec![[50.0, 50.0], [80.0, 70.0], [120.0, 40.0]], vec![[60.0, 90.0]]];
        let img = rasterize(&s, [0, 0, 0], 3.0, 3.0).unwrap();
        // 원래 너비 70pt × 3배 + 여백 정도
        assert!(img.width() > 200 && img.width() < 260, "{}", img.width());
        assert!(img.pixels().any(|p| p.0[3] == 255));
        assert!(img.pixels().any(|p| p.0[3] == 0));
        assert!(rasterize(&[], [0, 0, 0], 3.0, 3.0).is_none());
    }

    #[test]
    fn photo_background_becomes_transparent() {
        let mut img = RgbaImage::from_pixel(100, 50, image::Rgba([238, 236, 230, 255]));
        for x in 20..80 {
            img.put_pixel(x, 25, image::Rgba([30, 30, 60, 255]));
        }
        let out = from_image(DynamicImage::ImageRgba8(img)).unwrap();
        assert!(out.height() < 20 && out.width() >= 60, "{:?}", out.dimensions());
        assert!(out.pixels().any(|p| p.0[3] > 240));
        assert_eq!(out.get_pixel(0, 0).0[3], 0);
    }
}
