//! 이미지를 "보이는 그대로" 읽는 공용 코드: EXIF 방향 보정, 색 프로필(ICC) → sRGB, 고품질 리사이즈,
//! 그리고 작게 나오는 JPEG 인코딩.
//!
//! 뷰어와 이미지 최적화가 같은 코드를 쓰므로, 화면에서 본 색·방향이 변환 결과와 어긋나지 않는다.

pub mod embedded;
pub mod psd;

use anyhow::{Context, Result};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use std::path::Path;

pub type Reader = ImageReader<std::io::BufReader<std::fs::File>>;
/// 메모리에 올라와 있는 이미지 파일 내용(압축 파일에서 꺼낸 그림 등)을 읽는 쪽.
pub type BytesReader<'a> = ImageReader<std::io::Cursor<&'a [u8]>>;

/// 확장자가 아니라 내용으로 형식을 알아낸다.
pub fn open(path: &Path) -> Result<(Reader, ImageFormat)> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    let fmt = reader.format().context("알 수 없는 이미지 형식")?;
    Ok((reader, fmt))
}

/// [`open`]의 메모리판: 이미지 파일 내용 그대로를 받는다.
pub fn open_bytes(bytes: &[u8]) -> Result<(BytesReader<'_>, ImageFormat)> {
    let reader = ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let fmt = reader.format().context("알 수 없는 이미지 형식")?;
    Ok((reader, fmt))
}

/// 방향만 바로잡은 이미지와, 들어 있던 색 프로필(ICC).
///
/// 크게 줄여서 쓸 때는 줄인 다음에 [`convert_to_srgb`]를 부르면 색 변환이 훨씬 빠르다.
pub fn decode_with_profile<R: std::io::BufRead + std::io::Seek>(reader: ImageReader<R>) -> Result<(DynamicImage, Option<Vec<u8>>)> {
    let mut dec = reader.into_decoder().context("지원하지 않는 이미지 형식")?;
    let orientation = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let icc = dec.icc_profile().ok().flatten();
    let mut img = DynamicImage::from_decoder(dec).context("이미지를 해석할 수 없습니다")?;
    img.apply_orientation(orientation);
    Ok((img, icc))
}

/// 방향을 바로잡고 색을 sRGB로 맞춘 이미지.
pub fn decode<R: std::io::BufRead + std::io::Seek>(reader: ImageReader<R>) -> Result<DynamicImage> {
    let (mut img, icc) = decode_with_profile(reader)?;
    if let Some(icc) = icc {
        convert_to_srgb(&mut img, &icc);
    }
    Ok(img)
}

/// 방향을 바로잡고 색을 sRGB로 맞춘 이미지.
pub fn load(path: &Path) -> Result<(DynamicImage, ImageFormat)> {
    let (reader, fmt) = open(path)?;
    Ok((decode(reader)?, fmt))
}

/// [`load`]의 메모리판.
pub fn load_bytes(bytes: &[u8]) -> Result<(DynamicImage, ImageFormat)> {
    let (reader, fmt) = open_bytes(bytes)?;
    Ok((decode(reader)?, fmt))
}

// ───────────────────────── JPEG 인코딩 ─────────────────────────

/// 8비트 픽셀(회색 1바이트 또는 RGB 3바이트)을 JPEG으로 만든다.
///
/// mozjpeg 방식(격자 양자화·점진식·허프만 최적화)이라 `image` 기본 인코더보다 같은 화질에서 16%쯤 작다.
/// 품질 90 이상은 색 해상도를 줄이지 않는다(글자·선의 색 번짐 방지). 그 아래는 4:2:0이 같은 화질에서
/// 14%쯤 더 작다.
pub fn encode_jpeg(pixels: &[u8], width: u32, height: u32, gray: bool, quality: u8) -> Result<Vec<u8>> {
    use mozjpeg_rs::{Encoder, Preset, Subsampling};
    let q = quality.clamp(1, 100);
    let enc = Encoder::new(Preset::ProgressiveBalanced)
        .quality(q)
        .subsampling(if q >= 90 { Subsampling::S444 } else { Subsampling::S420 });
    if gray { enc.encode_gray(pixels, width, height) } else { enc.encode_rgb(pixels, width, height) }
        .map_err(|e| anyhow::anyhow!("JPG 인코딩 실패: {e}"))
}

// ───────────────────────── 색 프로필 ─────────────────────────

/// sRGB가 아닌 RGB 색 프로필이면 픽셀을 sRGB로 바꾼다. 바꿨으면 true.
///
/// 화면과 결과 파일은 sRGB로 다루므로, 이렇게 해야 Display P3(아이폰)·Adobe RGB 사진의 색이
/// 물 빠진 듯 보이지 않는다. 회색·CMYK 프로필은 건드리지 않는다.
pub fn convert_to_srgb(img: &mut DynamicImage, icc: &[u8]) -> bool {
    use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};
    let Ok(src) = ColorProfile::new_from_slice(icc) else { return false };
    if src.color_space != DataColorSpace::Rgb {
        return false;
    }
    let dst = ColorProfile::new_srgb();
    let opt = TransformOptions::default();
    let Ok(rgb8) = src.create_transform_8bit(Layout::Rgb, &dst, Layout::Rgb, opt) else { return false };
    // 대부분의 사진은 sRGB 프로필을 달고 있다. 그런 경우 반올림 오차만 만들 뿐이라 건너뛴다.
    if is_near_identity(&*rgb8) {
        return false;
    }
    match img {
        DynamicImage::ImageRgb8(b) => transform_in_place(&*rgb8, b, 3),
        DynamicImage::ImageRgba8(b) => src
            .create_transform_8bit(Layout::Rgba, &dst, Layout::Rgba, opt)
            .is_ok_and(|t| transform_in_place(&*t, b, 4)),
        DynamicImage::ImageRgb16(b) => src
            .create_transform_16bit(Layout::Rgb, &dst, Layout::Rgb, opt)
            .is_ok_and(|t| transform_in_place(&*t, b, 3)),
        DynamicImage::ImageRgba16(b) => src
            .create_transform_16bit(Layout::Rgba, &dst, Layout::Rgba, opt)
            .is_ok_and(|t| transform_in_place(&*t, b, 4)),
        _ => false,
    }
}

/// 17×17×17 격자 색을 통과시켜 1단계 이하로만 달라지면 사실상 sRGB로 본다.
fn is_near_identity(t: &moxcms::Transform8BitExecutor) -> bool {
    let step = |i: u32| (i * 255 / 16) as u8;
    let mut src = Vec::with_capacity(17 * 17 * 17 * 3);
    for r in 0..17 {
        for g in 0..17 {
            for b in 0..17 {
                src.extend([step(r), step(g), step(b)]);
            }
        }
    }
    let mut dst = vec![0u8; src.len()];
    t.transform(&src, &mut dst).is_err() || src.iter().zip(&dst).all(|(a, b)| a.abs_diff(*b) <= 1)
}

/// 변환기는 원본과 결과 버퍼를 따로 받으므로, 이미지 전체를 복사하지 않도록 조각 단위로 돌린다.
fn transform_in_place<V>(t: &(dyn moxcms::TransformExecutor<V> + Send + Sync), data: &mut [V], channels: usize) -> bool
where
    V: Copy + Default + Send + Sync,
{
    use rayon::prelude::*;
    const PIXELS: usize = 1 << 14;
    data.par_chunks_mut(PIXELS * channels)
        .map_init(
            || vec![V::default(); PIXELS * channels],
            |tmp, chunk| {
                let out = &mut tmp[..chunk.len()];
                if t.transform(chunk, out).is_err() {
                    return false;
                }
                chunk.copy_from_slice(out);
                true
            },
        )
        .reduce(|| true, |a, b| a && b)
}

// ───────────────────────── 크기 ─────────────────────────

/// 픽셀 형식(흑백·16비트 포함)을 그대로 둔 채 Lanczos3로 줄이거나 키운다.
pub fn resize(img: DynamicImage, w: u32, h: u32) -> Result<DynamicImage> {
    if (img.width(), img.height()) == (w, h) {
        return Ok(img);
    }
    use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
    let mut dst = DynamicImage::new(w, h, img.color());
    Resizer::new()
        .resize(&img, &mut dst, &ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3)))
        .context("리사이즈 실패")?;
    Ok(dst)
}

/// 비율을 지키며 `max_w`×`max_h` 안에 들어가는 크기. 이미 들어가면 그대로(키우지 않는다).
pub fn fit_within(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_ratio_and_never_enlarges() {
        assert_eq!(fit_within(6000, 4000, 1920, 1920), (1920, 1280));
        assert_eq!(fit_within(4000, 6000, 1920, 1920), (1280, 1920));
        assert_eq!(fit_within(800, 600, 1920, 1920), (800, 600));
        assert_eq!(fit_within(10000, 10, 100, 100), (100, 1));
    }

    #[test]
    fn resize_keeps_pixel_format() {
        let gray = DynamicImage::ImageLuma8(image::GrayImage::from_fn(64, 48, |x, y| image::Luma([(x * 3 + y) as u8])));
        let small = resize(gray, 32, 24).unwrap();
        assert_eq!((small.width(), small.height(), small.color()), (32, 24, image::ColorType::L8));
        let deep = DynamicImage::ImageRgb16(image::ImageBuffer::from_fn(64, 48, |x, y| image::Rgb([x as u16 * 900, y as u16 * 1200, 7])));
        assert_eq!(resize(deep, 16, 12).unwrap().color(), image::ColorType::Rgb16);
    }

    #[test]
    fn display_p3_becomes_srgb_and_srgb_is_left_alone() {
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let px = |c: [u8; 3]| DynamicImage::ImageRgb8(image::RgbImage::from_pixel(4, 4, image::Rgb(c)));
        // P3의 순수한 빨강은 sRGB 범위 밖이라 255,0,0으로 잘리고, 중간색은 값이 달라진다
        let mut img = px([200, 60, 60]);
        assert!(convert_to_srgb(&mut img, &p3));
        let got = img.to_rgb8().get_pixel(0, 0).0;
        assert!(got[0] > 200 && got[1] < 60, "{got:?}");
        // sRGB 프로필은 반올림 오차만 만들므로 건드리지 않는다
        let srgb = moxcms::ColorProfile::new_srgb().encode().unwrap();
        let mut same = px([200, 60, 60]);
        assert!(!convert_to_srgb(&mut same, &srgb));
        assert_eq!(same.to_rgb8().get_pixel(0, 0).0, [200, 60, 60]);
        // 깨진 프로필은 무시한다
        assert!(!convert_to_srgb(&mut same, b"not a profile"));
    }
}
