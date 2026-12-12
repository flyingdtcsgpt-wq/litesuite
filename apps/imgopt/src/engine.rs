//! 이미지 일괄 변환 엔진: 방향 보정 → 리사이즈 → 워터마크 → 인코딩(메타데이터 제거).

use anyhow::{bail, Context, Result};
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use suite_core::fsutil;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutFormat { Keep, Jpeg, Png, Webp }

impl OutFormat {
    pub fn label(self) -> &'static str {
        match self {
            OutFormat::Keep => "원본 형식 유지",
            OutFormat::Jpeg => "JPG",
            OutFormat::Png => "PNG",
            OutFormat::Webp => "WebP",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResizeMode {
    None,
    /// 가로·세로 최대 크기 안에 맞춤(비율 유지)
    Fit,
    /// 비율(%)
    Percent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Corner { TopLeft, TopRight, BottomLeft, BottomRight, Center }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputMode {
    /// 원본 옆에 접미사를 붙여 저장
    Suffix,
    /// 지정 폴더에 같은 이름으로
    Folder,
    /// 원본 덮어쓰기(형식이 바뀌면 확장자만 바뀐 새 파일 + 원본 삭제)
    Overwrite,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Options {
    pub format: OutFormat,
    /// JPG/WebP 품질 1~100
    pub quality: u8,
    pub webp_lossless: bool,
    pub resize: ResizeMode,
    pub max_w: u32,
    pub max_h: u32,
    pub percent: u32,
    /// 작은 이미지는 키우지 않음
    pub no_upscale: bool,
    pub watermark: Option<PathBuf>,
    pub wm_corner: Corner,
    /// 워터마크 너비 = 결과 너비의 %
    pub wm_scale: u32,
    /// 0~100
    pub wm_opacity: u32,
    pub output: OutputMode,
    pub suffix: String,
    pub out_dir: Option<PathBuf>,
    /// 결과가 원본보다 크면 원본을 그대로 둔다(형식이 같을 때만)
    pub keep_if_larger: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            format: OutFormat::Keep,
            quality: 82,
            webp_lossless: false,
            resize: ResizeMode::Fit,
            max_w: 1920,
            max_h: 1920,
            percent: 50,
            no_upscale: true,
            watermark: None,
            wm_corner: Corner::BottomRight,
            wm_scale: 20,
            wm_opacity: 60,
            output: OutputMode::Suffix,
            suffix: "_opt".into(),
            out_dir: None,
            keep_if_larger: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub dst: PathBuf,
    pub before: u64,
    pub after: u64,
    pub dims: (u32, u32),
    pub note: Option<String>,
}

pub fn load_oriented(path: &Path) -> Result<(DynamicImage, image::ImageFormat)> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    let fmt = reader.format().context("알 수 없는 이미지 형식")?;
    let mut dec = reader.into_decoder()?;
    let orientation = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    Ok((img, fmt))
}

pub fn target_size(w: u32, h: u32, o: &Options) -> (u32, u32) {
    let (tw, th) = match o.resize {
        ResizeMode::None => (w, h),
        ResizeMode::Percent => {
            let p = o.percent.max(1) as f64 / 100.0;
            ((w as f64 * p).round() as u32, (h as f64 * p).round() as u32)
        }
        ResizeMode::Fit => {
            let s = (o.max_w.max(1) as f64 / w as f64).min(o.max_h.max(1) as f64 / h as f64);
            ((w as f64 * s).round() as u32, (h as f64 * s).round() as u32)
        }
    };
    if o.no_upscale && (tw > w || th > h) {
        (w, h)
    } else {
        (tw.max(1), th.max(1))
    }
}

fn resize(img: DynamicImage, w: u32, h: u32) -> Result<DynamicImage> {
    if (img.width(), img.height()) == (w, h) {
        return Ok(img);
    }
    use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
    // 고속 리사이저가 받는 8비트 RGB/RGBA로 통일
    let src = if img.color().has_alpha() { DynamicImage::ImageRgba8(img.into_rgba8()) } else { DynamicImage::ImageRgb8(img.into_rgb8()) };
    let mut dst = DynamicImage::new(w, h, src.color());
    Resizer::new()
        .resize(&src, &mut dst, &ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3)))
        .context("리사이즈 실패")?;
    Ok(dst)
}

fn apply_watermark(img: DynamicImage, wm_path: &Path, o: &Options) -> Result<DynamicImage> {
    let (wm, _) = load_oriented(wm_path).context("워터마크 이미지를 읽을 수 없습니다")?;
    let mut base: RgbaImage = img.into_rgba8();
    let (bw, bh) = base.dimensions();
    let target_w = ((bw as f64) * o.wm_scale.clamp(1, 100) as f64 / 100.0).round().max(1.0) as u32;
    let target_h = ((wm.height() as f64) * target_w as f64 / wm.width() as f64).round().max(1.0) as u32;
    let mut mark = resize(wm, target_w, target_h)?.into_rgba8();
    let alpha = o.wm_opacity.min(100) as f32 / 100.0;
    for p in mark.pixels_mut() {
        p.0[3] = (p.0[3] as f32 * alpha) as u8;
    }
    let margin = (bw.min(bh) as f64 * 0.03) as i64;
    let (mw, mh) = (mark.width() as i64, mark.height() as i64);
    let (x, y) = match o.wm_corner {
        Corner::TopLeft => (margin, margin),
        Corner::TopRight => (bw as i64 - mw - margin, margin),
        Corner::BottomLeft => (margin, bh as i64 - mh - margin),
        Corner::BottomRight => (bw as i64 - mw - margin, bh as i64 - mh - margin),
        Corner::Center => ((bw as i64 - mw) / 2, (bh as i64 - mh) / 2),
    };
    image::imageops::overlay(&mut base, &mark, x, y);
    Ok(DynamicImage::ImageRgba8(base))
}

/// 투명 배경을 흰색으로 합성(JPG 저장용).
fn flatten_white(img: &DynamicImage) -> image::RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = p.0[3] as u32;
        for c in 0..3 {
            o.0[c] = ((p.0[c] as u32 * a + 255 * (255 - a)) / 255) as u8;
        }
    }
    out
}

pub fn encode(img: &DynamicImage, fmt: image::ImageFormat, o: &Options) -> Result<Vec<u8>> {
    use image::codecs::{jpeg::JpegEncoder, png::{CompressionType, FilterType, PngEncoder}};
    let mut buf = Vec::new();
    match fmt {
        image::ImageFormat::Jpeg => {
            let enc = JpegEncoder::new_with_quality(&mut buf, o.quality.clamp(1, 100));
            flatten_white(img).write_with_encoder(enc)?;
        }
        image::ImageFormat::Png => {
            let enc = PngEncoder::new_with_quality(&mut buf, CompressionType::Best, FilterType::Adaptive);
            // 불필요한 알파 채널 제거로 용량 절약
            let img = if img.color().has_alpha() && img.to_rgba8().pixels().all(|p| p.0[3] == 255) {
                DynamicImage::ImageRgb8(img.to_rgb8())
            } else {
                img.clone()
            };
            img.write_with_encoder(enc)?;
        }
        image::ImageFormat::WebP => {
            let converted;
            let src = match img {
                DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_) => img,
                _ => {
                    converted = if img.color().has_alpha() { DynamicImage::ImageRgba8(img.to_rgba8()) } else { DynamicImage::ImageRgb8(img.to_rgb8()) };
                    &converted
                }
            };
            let enc = webp::Encoder::from_image(src).map_err(|e| anyhow::anyhow!("WebP 인코더: {e}"))?;
            let mem = if o.webp_lossless { enc.encode_lossless() } else { enc.encode(o.quality.clamp(1, 100) as f32) };
            buf.extend_from_slice(&mem);
        }
        other => {
            img.write_to(&mut std::io::Cursor::new(&mut buf), other)?;
        }
    }
    Ok(buf)
}

fn ext_for(fmt: image::ImageFormat) -> &'static str {
    match fmt {
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Png => "png",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::Bmp => "bmp",
        image::ImageFormat::Tiff => "tif",
        image::ImageFormat::Ico => "ico",
        _ => "img",
    }
}

pub fn output_path(src: &Path, fmt: image::ImageFormat, o: &Options) -> Result<PathBuf> {
    let stem = src.file_stem().unwrap_or_default().to_string_lossy();
    let ext = ext_for(fmt);
    let p = match o.output {
        OutputMode::Suffix => src.with_file_name(format!("{stem}{}.{ext}", o.suffix)),
        OutputMode::Folder => {
            let dir = o.out_dir.as_ref().context("출력 폴더를 지정하세요")?;
            std::fs::create_dir_all(dir)?;
            dir.join(format!("{stem}.{ext}"))
        }
        OutputMode::Overwrite => return Ok(src.with_extension(ext)),
    };
    Ok(fsutil::unique_path(&p))
}

/// 파일 하나 처리.
pub fn process(src: &Path, o: &Options) -> Result<Outcome> {
    let before = std::fs::metadata(src)?.len();
    let (img, src_fmt) = load_oriented(src)?;
    let out_fmt = match o.format {
        OutFormat::Keep => match src_fmt {
            image::ImageFormat::Jpeg | image::ImageFormat::Png | image::ImageFormat::WebP => src_fmt,
            // 그 외(BMP/TIFF/GIF 등)는 PNG로
            _ => image::ImageFormat::Png,
        },
        OutFormat::Jpeg => image::ImageFormat::Jpeg,
        OutFormat::Png => image::ImageFormat::Png,
        OutFormat::Webp => image::ImageFormat::WebP,
    };
    let orig_dims = (img.width(), img.height());
    let (w, h) = target_size(orig_dims.0, orig_dims.1, o);
    let mut img = resize(img, w, h)?;
    if let Some(wm) = &o.watermark {
        img = apply_watermark(img, wm, o)?;
    }
    let bytes = encode(&img, out_fmt, o)?;
    let dst = output_path(src, out_fmt, o)?;

    let same_fmt = out_fmt == src_fmt;
    let untouched = orig_dims == (w, h) && o.watermark.is_none();
    if o.keep_if_larger && same_fmt && bytes.len() as u64 >= before && untouched {
        if o.output != OutputMode::Overwrite {
            std::fs::copy(src, &dst)?;
        }
        return Ok(Outcome { dst, before, after: before, dims: (w, h), note: Some("결과가 더 커서 원본 유지".into()) });
    }

    fsutil::atomic_write(&dst, &bytes)?;
    if o.output == OutputMode::Overwrite && dst != src {
        std::fs::remove_file(src).ok();
    }
    Ok(Outcome { dst, before, after: bytes.len() as u64, dims: (w, h), note: None })
}

/// 폴더는 안의 이미지로 펼친다.
pub fn expand_inputs(paths: &[PathBuf]) -> Vec<PathBuf> {
    let exts = suite_core::catalog::IMAGE_EXTS;
    let mut out = vec![];
    for p in paths {
        if p.is_dir() {
            out.extend(fsutil::list_files_with_ext(p, exts));
        } else if exts.contains(&fsutil::ext_lower(p).as_str()) && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

pub fn validate(o: &Options) -> Result<()> {
    if o.output == OutputMode::Folder && o.out_dir.is_none() {
        bail!("출력 폴더를 지정하세요");
    }
    if o.output == OutputMode::Suffix && o.suffix.is_empty() {
        bail!("접미사가 비어 있으면 원본을 덮어쓰게 됩니다. '덮어쓰기'를 선택하세요");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;

    fn sample(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x * y) % 256) as u8]));
        let p = dir.join(name);
        img.save(&p).unwrap();
        p
    }

    #[test]
    fn resize_fit_and_formats() {
        let dir = std::env::temp_dir().join(format!("imgopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = sample(&dir, "사진.png", 1600, 900);
        for (fmt, ext) in [(OutFormat::Webp, "webp"), (OutFormat::Jpeg, "jpg"), (OutFormat::Png, "png")] {
            let o = Options { format: fmt, max_w: 800, max_h: 800, ..Default::default() };
            let r = process(&src, &o).unwrap();
            assert_eq!(r.dims, (800, 450));
            assert!(r.dst.to_string_lossy().ends_with(&format!("사진_opt.{ext}")), "{}", r.dst.display());
            let back = image::open(&r.dst).unwrap();
            assert_eq!(back.dimensions(), (800, 450));
        }
        // 작은 이미지는 키우지 않음
        assert_eq!(target_size(100, 50, &Options::default()), (100, 50));
        assert_eq!(target_size(1000, 500, &Options { resize: ResizeMode::Percent, percent: 10, ..Default::default() }), (100, 50));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watermark_applies() {
        let dir = std::env::temp_dir().join(format!("imgopt-wm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = sample(&dir, "a.png", 400, 300);
        let wm = dir.join("logo.png");
        image::RgbaImage::from_pixel(50, 20, image::Rgba([255, 0, 0, 255])).save(&wm).unwrap();
        let o = Options { format: OutFormat::Png, resize: ResizeMode::None, watermark: Some(wm), wm_opacity: 100, wm_scale: 25, ..Default::default() };
        let r = process(&src, &o).unwrap();
        let out = image::open(&r.dst).unwrap().to_rgb8();
        // 오른쪽 아래(여백 3%) 안쪽은 빨간색
        let p = out.get_pixel(400 - 9 - 10, 300 - 9 - 5);
        assert_eq!(p.0, [255, 0, 0]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
