//! 큰 이미지를 여러 텍스처로 나눠 올리기. 여러 모니터를 합친 화면이나 긴 스크롤 캡처는
//! 그래픽 카드의 텍스처 최대 크기(보통 8192)를 넘을 수 있다.

use egui::{pos2, Color32, Painter, Rect, TextureHandle, TextureOptions};
use image::RgbaImage;
use suite_ui::egui;

const TILE: u32 = 4096;

pub struct Tiles {
    pub size: [u32; 2],
    tiles: Vec<(TextureHandle, [u32; 4])>,
}

impl Tiles {
    pub fn new(ctx: &egui::Context, name: &str, img: &RgbaImage, nearest: bool) -> Tiles {
        let (w, h) = img.dimensions();
        // 편집 화면: 줄여 볼 때는 부드럽게, 100% 이상에서는 화소를 있는 그대로(번지지 않게) 보여 준다
        let opts = if nearest { TextureOptions::NEAREST } else { TextureOptions { magnification: egui::TextureFilter::Nearest, ..TextureOptions::LINEAR } };
        let mut tiles = vec![];
        let mut y = 0;
        while y < h {
            let th = TILE.min(h - y);
            let mut x = 0;
            while x < w {
                let tw = TILE.min(w - x);
                let sub = image::imageops::crop_imm(img, x, y, tw, th).to_image();
                let ci = egui::ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], sub.as_raw());
                tiles.push((ctx.load_texture(format!("{name}-{x}-{y}"), ci, opts), [x, y, tw, th]));
                x += tw;
            }
            y += th;
        }
        Tiles { size: [w, h], tiles }
    }

    /// 이미지의 `src`(화소 사각형: x, y, w, h) 부분을 화면 `dest`에 그린다
    pub fn paint_region(&self, painter: &Painter, src: [f32; 4], dest: Rect) {
        let [sx, sy, sw, sh] = src;
        if sw <= 0.0 || sh <= 0.0 {
            return;
        }
        let (kx, ky) = (dest.width() / sw, dest.height() / sh);
        for (tex, [tx, ty, tw, th]) in &self.tiles {
            let (tx, ty, tw, th) = (*tx as f32, *ty as f32, *tw as f32, *th as f32);
            let x0 = sx.max(tx);
            let y0 = sy.max(ty);
            let x1 = (sx + sw).min(tx + tw);
            let y1 = (sy + sh).min(ty + th);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let uv = Rect::from_min_max(pos2((x0 - tx) / tw, (y0 - ty) / th), pos2((x1 - tx) / tw, (y1 - ty) / th));
            let r = Rect::from_min_max(pos2(dest.min.x + (x0 - sx) * kx, dest.min.y + (y0 - sy) * ky), pos2(dest.min.x + (x1 - sx) * kx, dest.min.y + (y1 - sy) * ky));
            painter.image(tex.id(), r, uv, Color32::WHITE);
        }
    }

    /// 전체를 `dest`에
    pub fn paint(&self, painter: &Painter, dest: Rect) {
        self.paint_region(painter, [0.0, 0.0, self.size[0] as f32, self.size[1] as f32], dest);
    }
}
