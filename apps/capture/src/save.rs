//! 찍은 그림을 파일로 쓰기.
//!
//! 찍는 과정은 처음부터 끝까지 무손실이다: 화면 복사(화소 그대로) → 자르기(화소 복사) → 표시(그린 곳만 바뀜)
//! → 클립보드(원본 화소) → 저장. 그래서 바로 저장·자동 저장의 형식은 무손실 둘(PNG, WebP 무손실)뿐이고,
//! 손실 압축(JPG)은 "다른 이름으로 저장"에서 직접 고를 때만 쓴다.

use anyhow::{anyhow, Context, Result};
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::path::Path;
use suite_core::fsutil;

/// 바로 저장·자동 저장에 쓰는 형식. 둘 다 무손실이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    /// 어디서나 열린다.
    /// 예전 설정에 남아 있는 JPG(손실)는 PNG로 읽는다: 찍는 과정은 언제나 무손실이어야 한다.
    #[serde(alias = "Jpg")]
    Png,
    /// PNG보다 작다. 아주 오래된 프로그램은 못 연다.
    Webp,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Webp => "webp",
        }
    }
}

/// 확장자가 화소를 그대로 지키는 형식인가.
pub fn is_lossless_ext(ext: &str) -> bool {
    !matches!(ext, "jpg" | "jpeg")
}

fn is_opaque(img: &RgbaImage) -> bool {
    img.as_raw().chunks_exact(4).all(|p| p[3] == 255)
}

fn rgb_of(img: &RgbaImage) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(img.as_raw().len() / 4 * 3);
    for p in img.as_raw().chunks_exact(4) {
        rgb.extend_from_slice(&p[..3]);
    }
    rgb
}

/// PNG로(무손실). 화면을 찍은 그림은 투명한 곳이 없으므로 알파 채널을 빼고 쓴다(화소는 그대로, 파일만 작아진다).
///
/// 실제 화면 캡처로 잰 값(1280×860): 예전 방식(RGBA·빠른 압축) 44~897KB → 22~716KB, 14~160ms.
/// 압축 단계를 더 올려도 거의 줄지 않고(0~3%) 시간만 2~4배 든다.
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::{ExtendedColorType, ImageEncoder};
    let (w, h) = img.dimensions();
    let mut out = Vec::with_capacity(img.as_raw().len() / 8);
    let enc = PngEncoder::new_with_quality(&mut out, CompressionType::Default, FilterType::Adaptive);
    if is_opaque(img) {
        enc.write_image(&rgb_of(img), w, h, ExtendedColorType::Rgb8)?;
    } else {
        enc.write_image(img.as_raw(), w, h, ExtendedColorType::Rgba8)?;
    }
    Ok(out)
}

/// WebP가 담을 수 있는 한 변의 최대 화소 수.
pub const WEBP_MAX_SIDE: u32 = 16383;

/// WebP 무손실로.
///
/// 노력도는 libwebp 무손실 1단계(method 1, quality 20)다. 실제 화면 캡처로 잰 값(1280×860):
/// PNG의 36~87% 크기(대개 절반 안팎)에 20~150ms. 단계를 끝까지 올리면 2~25% 더 줄지만 2~3배 느리다.
pub fn encode_webp(img: &RgbaImage) -> Result<Vec<u8>> {
    let (w, h) = img.dimensions();
    if w > WEBP_MAX_SIDE || h > WEBP_MAX_SIDE {
        anyhow::bail!("WebP는 한 변이 {WEBP_MAX_SIDE}화소를 넘을 수 없습니다. PNG로 저장하세요");
    }
    let mut cfg = webp::WebPConfig::new().map_err(|_| anyhow!("WebP 설정을 만들 수 없습니다"))?;
    cfg.lossless = 1;
    cfg.method = 1;
    cfg.quality = 20.0;
    // 투명한 화소의 색도 그대로 둔다(완전히 같은 화소가 되돌아오게)
    cfg.exact = 1;
    let rgb;
    let enc = if is_opaque(img) {
        rgb = rgb_of(img);
        webp::Encoder::from_rgb(&rgb, w, h)
    } else {
        webp::Encoder::from_rgba(img.as_raw(), w, h)
    };
    let mem = enc.encode_advanced(&cfg).map_err(|e| anyhow!("WebP 인코딩 실패: {e:?}"))?;
    Ok(mem.to_vec())
}

/// 확장자에 맞는 형식으로 쓴다(모르는 확장자는 PNG). 화소를 그대로 지키는 형식이었으면 true.
pub fn write(img: &RgbaImage, path: &Path) -> Result<bool> {
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    let ext = fsutil::ext_lower(path);
    let bytes = match ext.as_str() {
        "jpg" | "jpeg" => {
            let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95).encode_image(&rgb)?;
            out
        }
        "webp" => encode_webp(img)?,
        "bmp" => {
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Bmp)?;
            out.into_inner()
        }
        _ => encode_png(img)?,
    };
    fsutil::atomic_write(path, &bytes).with_context(|| format!("{} 저장 실패", path.display()))?;
    Ok(is_lossless_ext(&ext))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grab::{IRect, Shot};
    use crate::render::{bake, Shape};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("capture-save-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 화면처럼 생긴 그림: 평평한 면, 가는 글자 같은 무늬, 사진 같은 잡음.
    fn screen(w: u32, h: u32, alpha: bool) -> RgbaImage {
        let mut s = 0x1234_5678_9ABC_DEF1u64;
        RgbaImage::from_fn(w, h, |x, y| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let n = (s >> 32) as u8;
            let a = if alpha { ((x * 7 + y * 3) % 256) as u8 } else { 255 };
            match (x * 4 / w, y * 2 / h) {
                (0, _) => image::Rgba([240, 240, 240, a]),
                (1, 0) => image::Rgba(if (x + y) % 3 == 0 { [20, 20, 20, a] } else { [255, 255, 255, a] }),
                (2, _) => image::Rgba([n, n.wrapping_mul(3), n.wrapping_add(x as u8), a]),
                _ => image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, a]),
            }
        })
    }

    #[test]
    fn lossless_formats_give_back_every_pixel() {
        let dir = tmp("exact");
        for alpha in [false, true] {
            let img = screen(321, 203, alpha);
            for ext in ["png", "webp", "bmp", "PNG", "이름없는확장자"] {
                let path = dir.join(format!("그림 {alpha}.{ext}"));
                assert!(write(&img, &path).unwrap(), "{ext}");
                let fmt = match ext {
                    "webp" => image::ImageFormat::WebP,
                    "bmp" => image::ImageFormat::Bmp,
                    _ => image::ImageFormat::Png,
                };
                let back = image::load(std::io::BufReader::new(std::fs::File::open(&path).unwrap()), fmt).unwrap().to_rgba8();
                assert!(back == img, "{ext}(투명 {alpha}): 화소가 달라졌다");
            }
            // JPG는 손실 형식이라고 알려 준다(그리고 실제로 화소가 달라진다)
            let path = dir.join("그림.jpg");
            assert!(!write(&img, &path).unwrap());
            assert!(image::open(&path).unwrap().to_rgba8() != img);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screenshots_are_stored_without_the_constant_alpha() {
        let png = encode_png(&screen(64, 64, false)).unwrap();
        let dec = image::codecs::png::PngDecoder::new(std::io::Cursor::new(&png)).unwrap();
        assert_eq!(image::ImageDecoder::color_type(&dec), image::ColorType::Rgb8);
        let png = encode_png(&screen(64, 64, true)).unwrap();
        let dec = image::codecs::png::PngDecoder::new(std::io::Cursor::new(&png)).unwrap();
        assert_eq!(image::ImageDecoder::color_type(&dec), image::ColorType::Rgba8);
    }

    /// 찍기 → 영역 자르기 → (표시 없이) 굽기 → 저장 → 다시 열기: 화면의 화소와 한 점도 다르지 않다.
    #[test]
    fn capture_pipeline_is_pixel_exact() {
        let dir = tmp("pipe");
        let shot = Shot { origin: (-100, 50), image: screen(400, 300, false), windows: vec![] };
        let cut = shot.crop(IRect::new(-40, 90, 250, 180)).unwrap();
        assert_eq!(cut.dimensions(), (250, 180));
        for (x, y) in [(0, 0), (249, 179), (17, 93)] {
            assert_eq!(cut.get_pixel(x, y), shot.image.get_pixel(x + 60, y + 40));
        }
        let baked = bake(&cut, &[]);
        for fmt in [Format::Png, Format::Webp] {
            let path = dir.join(format!("shot.{}", fmt.ext()));
            assert!(write(&baked, &path).unwrap());
            assert!(image::open(&path).unwrap().to_rgba8() == cut, "{fmt:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 표시를 넣어도 그린 자리 밖의 화소는 그대로다(반투명한 그림을 열어 편집할 때도).
    #[test]
    fn annotations_only_touch_what_they_cover() {
        for alpha in [false, true] {
            let base = screen(300, 200, alpha);
            let shapes = [
                Shape::Rect { a: [40.0, 40.0], b: [120.0, 100.0], color: [230, 40, 40, 255], width: 4.0 },
                Shape::Mosaic { a: [150.0, 20.0], b: [200.0, 60.0], block: 8 },
            ];
            let out = bake(&base, &shapes);
            let mut changed = 0;
            for (x, y, p) in out.enumerate_pixels() {
                let in_rect = (34..=126).contains(&x) && (34..=106).contains(&y);
                let in_mosaic = (150..200).contains(&x) && (20..60).contains(&y);
                if in_rect || in_mosaic {
                    changed += (p != base.get_pixel(x, y)) as u32;
                } else {
                    assert_eq!(p, base.get_pixel(x, y), "({x},{y}) 투명 {alpha}");
                }
            }
            assert!(changed > 500, "{changed}");
        }
    }

    #[test]
    fn old_lossy_setting_becomes_lossless() {
        assert_eq!(serde_json::from_str::<Format>("\"Jpg\"").unwrap(), Format::Png);
        assert_eq!(serde_json::from_str::<Format>("\"Png\"").unwrap(), Format::Png);
        assert_eq!(serde_json::from_str::<Format>("\"Webp\"").unwrap(), Format::Webp);
        assert!(is_lossless_ext("png") && is_lossless_ext("webp") && !is_lossless_ext("jpg") && !is_lossless_ext("jpeg"));
    }

    #[test]
    fn webp_refuses_images_that_are_too_long() {
        let tall = RgbaImage::from_pixel(4, WEBP_MAX_SIDE + 1, image::Rgba([1, 2, 3, 255]));
        assert!(encode_webp(&tall).is_err());
        assert!(encode_png(&tall).is_ok());
    }
}
