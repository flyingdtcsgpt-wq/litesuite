//! 이미지 일괄 변환 엔진: 방향 보정 → 색 프로필(sRGB) → 리사이즈 → 워터마크 → 인코딩.
//!
//! 인코더는 "같은 화질에서 더 작게"를 기준으로 골랐다(Kodak 24장·스크린샷 표본, DSSIM 동일 기준).
//! - JPG: mozjpeg 방식(격자 양자화·점진식·허프만 최적화). `image` 기본 인코더보다 약 16% 작다.
//! - PNG: oxipng(필터 탐색 + libdeflate). 사진 6%, 스크린샷 17% 작다. 선택하면 256색으로 줄인다.
//! - WebP: libwebp method 6. method 4보다 5~7% 작다.
//!
//! 메타데이터(EXIF·GPS·ICC)는 쓰지 않는다. 대신 sRGB가 아닌 색 프로필은 픽셀을 sRGB로 바꿔 색을 지킨다.

use anyhow::{anyhow, bail, Context, Result};
use image::{DynamicImage, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use suite_core::fsutil;
use suite_core::sys::MemoryGate;
use suite_image::{decode, open, resize};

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
    /// PNG를 256색으로 줄여 저장(손실). 무손실보다 작아질 때만 적용한다.
    pub png_quantize: bool,
    /// 목표 용량(KB). 0이면 끔. 품질을 낮추고, 그래도 넘으면 크기를 줄여 맞춘다.
    pub target_kb: u32,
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
            png_quantize: false,
            target_kb: 0,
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

/// 방향을 바로잡고 색을 sRGB로 맞춘 이미지.
pub fn load_oriented(path: &Path) -> Result<(DynamicImage, ImageFormat)> {
    suite_image::load(path)
}

/// 움직이는 이미지(GIF·APNG·애니메이션 WebP)인지. 첫 장만 남기는 사고를 막는 데 쓴다.
fn is_animated(path: &Path, fmt: ImageFormat) -> bool {
    use image::AnimationDecoder;
    let Ok(file) = std::fs::File::open(path) else { return false };
    let r = std::io::BufReader::new(file);
    match fmt {
        ImageFormat::Gif => image::codecs::gif::GifDecoder::new(r).map(|d| d.into_frames().take(2).count() > 1).unwrap_or(false),
        ImageFormat::Png => image::codecs::png::PngDecoder::new(r).and_then(|d| d.is_apng()).unwrap_or(false),
        ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(r).map(|d| d.has_animation()).unwrap_or(false),
        _ => false,
    }
}

// ───────────────────────── 크기·워터마크 ─────────────────────────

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

// ───────────────────────── 인코딩 ─────────────────────────

/// JPG에 넣을 8비트 픽셀. 투명 배경은 흰색으로 합성하고, 흑백 이미지는 1채널로 둔다(더 작다).
enum Flat<'a> {
    Gray(Cow<'a, [u8]>),
    Rgb(Cow<'a, [u8]>),
}

fn over_white(c: u8, a: u8) -> u8 {
    let a = a as u32;
    ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8
}

fn flatten_white(img: &DynamicImage) -> Flat<'_> {
    let color = img.color();
    match img {
        DynamicImage::ImageLuma8(b) => Flat::Gray(Cow::Borrowed(b.as_raw())),
        DynamicImage::ImageRgb8(b) => Flat::Rgb(Cow::Borrowed(b.as_raw())),
        _ if !color.has_color() && !color.has_alpha() => Flat::Gray(Cow::Owned(img.to_luma8().into_raw())),
        _ if !color.has_color() => {
            Flat::Gray(Cow::Owned(img.to_luma_alpha8().pixels().map(|p| over_white(p.0[0], p.0[1])).collect()))
        }
        _ if !color.has_alpha() => Flat::Rgb(Cow::Owned(img.to_rgb8().into_raw())),
        _ => {
            let rgba = img.to_rgba8();
            let mut out = Vec::with_capacity(rgba.as_raw().len() / 4 * 3);
            for p in rgba.pixels() {
                out.extend([over_white(p.0[0], p.0[3]), over_white(p.0[1], p.0[3]), over_white(p.0[2], p.0[3])]);
            }
            Flat::Rgb(Cow::Owned(out))
        }
    }
}

fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let (w, h) = (img.width(), img.height());
    match flatten_white(img) {
        Flat::Gray(px) => suite_image::encode_jpeg(&px, w, h, true, quality),
        Flat::Rgb(px) => suite_image::encode_jpeg(&px, w, h, false, quality),
    }
}

fn oxipng_options() -> oxipng::Options {
    // 프리셋 2: 필터 4종을 견줘 보고 libdeflate 11단계로 압축. 3 이상은 시간이 몇 배 드는데 1~3%만 준다.
    let mut o = oxipng::Options::from_preset(2);
    o.optimize_alpha = true; // 완전히 투명한 픽셀의 색은 보이지 않으므로 압축이 잘 되게 바꿔도 된다
    o.interlace = Some(false);
    o
}

fn be16(v: &[u16]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

/// 무손실 PNG. 색 형식 축소(알파 제거·회색·팔레트)는 oxipng가 알아서 한다.
fn encode_png_lossless(img: &DynamicImage, opts: &oxipng::Options) -> Result<Vec<u8>> {
    use oxipng::{BitDepth::{Eight, Sixteen}, ColorType, RawImage};
    let gray = ColorType::Grayscale { transparent_shade: None };
    let rgb = ColorType::RGB { transparent_color: None };
    let (color, depth, data) = match img {
        DynamicImage::ImageLuma8(b) => (gray, Eight, b.as_raw().clone()),
        DynamicImage::ImageLumaA8(b) => (ColorType::GrayscaleAlpha, Eight, b.as_raw().clone()),
        DynamicImage::ImageRgb8(b) => (rgb, Eight, b.as_raw().clone()),
        DynamicImage::ImageRgba8(b) => (ColorType::RGBA, Eight, b.as_raw().clone()),
        DynamicImage::ImageLuma16(b) => (gray, Sixteen, be16(b.as_raw())),
        DynamicImage::ImageLumaA16(b) => (ColorType::GrayscaleAlpha, Sixteen, be16(b.as_raw())),
        DynamicImage::ImageRgb16(b) => (rgb, Sixteen, be16(b.as_raw())),
        DynamicImage::ImageRgba16(b) => (ColorType::RGBA, Sixteen, be16(b.as_raw())),
        _ if img.color().has_alpha() => (ColorType::RGBA, Eight, img.to_rgba8().into_raw()),
        _ => (rgb, Eight, img.to_rgb8().into_raw()),
    };
    RawImage::new(img.width(), img.height(), color, depth, data)
        .and_then(|raw| raw.create_optimized_png(opts))
        .map_err(|e| anyhow!("PNG 인코딩 실패: {e}"))
}

/// 색이 256가지 이하인지(이미 팔레트로 무손실 저장되는 이미지).
fn few_colors(rgba: &RgbaImage) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(512);
    let mut last = None;
    for p in rgba.pixels() {
        if last == Some(p.0) {
            continue;
        }
        last = Some(p.0);
        if seen.insert(p.0) && seen.len() > 256 {
            return false;
        }
    }
    true
}

/// 256색 팔레트 PNG(손실, 오차 확산 디더링). 이미 256색 이하이거나 실패하면 None.
///
/// 불투명 이미지는 Oklab k-means(quantette)가 가장 좋았고(스크린샷 -56%, DSSIM 0.00002),
/// 반투명이 섞이면 RGBA를 다루는 quantizr를 쓴다.
fn encode_png_quantized(img: &DynamicImage, opts: &oxipng::Options) -> Option<Vec<u8>> {
    use oxipng::{BitDepth, ColorType, RawImage, RGBA8};
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if few_colors(&rgba) {
        return None;
    }
    let opaque = rgba.pixels().all(|p| p.0[3] == 255);
    let (palette, indices): (Vec<RGBA8>, Vec<u8>) = if opaque {
        let rgb = DynamicImage::ImageRgba8(rgba).into_rgb8();
        let buf = quantette::ImageBuf::try_from(rgb).ok()?;
        let out = quantette::Pipeline::new()
            .quantize_method(quantette::QuantizeMethod::kmeans())
            .parallel(true)
            .input_image(buf.as_ref())
            .output_srgb8_indexed_image();
        let (palette, indices) = out.into_parts();
        (palette.iter().map(|c| RGBA8::new(c.red, c.green, c.blue, 255)).collect(), indices)
    } else {
        let src = quantizr::Image::new(rgba.as_raw(), w as usize, h as usize).ok()?;
        let res = quantizr::QuantizeResult::quantize(&src, &quantizr::Options::default());
        let mut indices = vec![0u8; w as usize * h as usize];
        res.remap_image(&src, &mut indices).ok()?;
        let p = res.get_palette();
        (p.entries[..p.count as usize].iter().map(|c| RGBA8::new(c.r, c.g, c.b, c.a)).collect(), indices)
    };
    RawImage::new(w, h, ColorType::Indexed { palette }, BitDepth::Eight, indices).ok()?.create_optimized_png(opts).ok()
}

fn encode_png(img: &DynamicImage, quantize: bool) -> Result<Vec<u8>> {
    let opts = oxipng_options();
    if !quantize {
        return encode_png_lossless(img, &opts);
    }
    // 부드러운 그라데이션은 디더링한 팔레트보다 무손실이 더 작기도 하다. 둘 다 만들어 작은 쪽을 쓴다.
    let (lossless, quantized) = rayon::join(|| encode_png_lossless(img, &opts), || encode_png_quantized(img, &opts));
    let lossless = lossless?;
    Ok(match quantized {
        Some(q) if q.len() < lossless.len() => q,
        _ => lossless,
    })
}

fn encode_webp(img: &DynamicImage, quality: u8, lossless: bool) -> Result<Vec<u8>> {
    let converted;
    let src = match img {
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_) => img,
        _ => {
            converted = if img.color().has_alpha() { DynamicImage::ImageRgba8(img.to_rgba8()) } else { DynamicImage::ImageRgb8(img.to_rgb8()) };
            &converted
        }
    };
    let enc = webp::Encoder::from_image(src).map_err(|e| anyhow!("WebP 인코더: {e}"))?;
    let mut cfg = webp::WebPConfig::new().map_err(|_| anyhow!("WebP 설정을 만들 수 없습니다"))?;
    if lossless {
        // 무손실은 기본 노력도가 균형점이다(최대로 올려도 0.8% 줄고 40배 느려진다).
        cfg.lossless = 1;
        cfg.alpha_compression = 0;
        cfg.quality = 75.0;
    } else {
        cfg.quality = quality.clamp(1, 100) as f32;
        cfg.method = 6; // 가장 꼼꼼한 탐색: 기본(4)보다 2배쯤 느리고 5~7% 작다
    }
    let mem = enc.encode_advanced(&cfg).map_err(|e| anyhow!("WebP 인코딩 실패: {e:?}"))?;
    Ok(mem.to_vec())
}

pub fn encode(img: &DynamicImage, fmt: ImageFormat, o: &Options) -> Result<Vec<u8>> {
    match fmt {
        ImageFormat::Jpeg => encode_jpeg(img, o.quality),
        ImageFormat::Png => encode_png(img, o.png_quantize),
        ImageFormat::WebP => encode_webp(img, o.quality, o.webp_lossless),
        other => {
            let mut buf = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut buf), other)?;
            Ok(buf)
        }
    }
}

/// 목표 용량에 맞출 때 품질을 이보다 낮추지는 않는다. 그 아래는 화질 손상이 눈에 띄어,
/// 차라리 크기를 줄이는 편이 보기 좋다.
const TARGET_MIN_QUALITY: u8 = 60;

/// 인코딩 결과: (바이트, (너비, 높이), 사용자에게 알릴 말)
type Encoded = (Vec<u8>, (u32, u32), Option<String>);

/// 목표 용량 이하가 되도록 인코딩한다. ① 품질을 낮추고(손실 형식) ② PNG는 색을 줄이고
/// ③ 그래도 넘으면 크기를 줄인다. 끝내 못 맞추면 가장 작은 결과를 돌려준다.
fn encode_to_target(mut img: DynamicImage, fmt: ImageFormat, o: &Options) -> Result<Encoded> {
    let target = o.target_kb as usize * 1024;
    let lossy = fmt == ImageFormat::Jpeg || (fmt == ImageFormat::WebP && !o.webp_lossless);
    let shrunk = |img: &DynamicImage, resized: bool| if resized { format!(", {}×{}로 축소", img.width(), img.height()) } else { String::new() };
    let mut resized = false;
    for _ in 0..10 {
        let dims = (img.width(), img.height());
        let first = encode(&img, fmt, o)?;
        if first.len() <= target {
            let note = resized.then(|| format!("목표 {}KB{}", o.target_kb, shrunk(&img, true)));
            return Ok((first, dims, note));
        }
        let mut smallest = first;
        let floor = TARGET_MIN_QUALITY.min(o.quality);
        if lossy && floor < o.quality {
            let at = |q: u8| encode(&img, fmt, &Options { quality: q, ..o.clone() });
            // 가장 낮은 품질로도 넘으면 품질 탐색은 헛일이다. 바로 크기를 줄이러 간다.
            let lowest = at(floor)?;
            if lowest.len() <= target {
                // 목표 이하인 가장 높은 품질을 이분 탐색(floor는 이미 통과)
                let mut found = (lowest, floor);
                let (mut lo, mut hi) = (floor + 1, o.quality - 1);
                while lo <= hi {
                    let mid = lo + (hi - lo) / 2;
                    let out = at(mid)?;
                    if out.len() <= target {
                        found = (out, mid);
                        lo = mid + 1;
                    } else {
                        hi = mid - 1;
                    }
                }
                let (out, q) = found;
                return Ok((out, dims, Some(format!("목표 {}KB: 품질 {q}{}", o.target_kb, shrunk(&img, resized)))));
            }
            smallest = lowest;
        } else if fmt == ImageFormat::Png && !o.png_quantize {
            let out = encode_png(&img, true)?;
            if out.len() <= target {
                return Ok((out, dims, Some(format!("목표 {}KB: 256색으로 줄임{}", o.target_kb, shrunk(&img, resized)))));
            }
            if out.len() < smallest.len() {
                smallest = out;
            }
        }
        // 용량은 대략 픽셀 수에 비례한다. 5% 여유를 두고 줄인다.
        let ratio = ((target as f64 / smallest.len() as f64).sqrt() * 0.95).clamp(0.25, 0.95);
        let w = ((dims.0 as f64 * ratio).round() as u32).max(1);
        let h = ((dims.1 as f64 * ratio).round() as u32).max(1);
        if (w, h) == dims || (w < 8 && h < 8) {
            return Ok((smallest, dims, Some(format!("목표 {}KB에 못 맞춤", o.target_kb))));
        }
        img = resize(img, w, h)?;
        resized = true;
    }
    let dims = (img.width(), img.height());
    Ok((encode(&img, fmt, o)?, dims, Some(format!("목표 {}KB에 못 맞춤", o.target_kb))))
}

fn ext_for(fmt: ImageFormat) -> &'static str {
    match fmt {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Png => "png",
        ImageFormat::WebP => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tif",
        ImageFormat::Ico => "ico",
        _ => "img",
    }
}

pub fn output_path(src: &Path, fmt: ImageFormat, o: &Options) -> Result<PathBuf> {
    let stem = src.file_stem().unwrap_or_default().to_string_lossy();
    let ext = ext_for(fmt);
    let p = match o.output {
        OutputMode::Suffix => src.with_file_name(format!("{stem}{}.{ext}", o.suffix)),
        OutputMode::Folder => {
            let dir = o.out_dir.as_ref().context("출력 폴더를 지정하세요")?;
            std::fs::create_dir_all(dir)?;
            dir.join(format!("{stem}.{ext}"))
        }
        OutputMode::Overwrite => {
            // 형식이 그대로면 그 자리에 덮어쓴다(.jpeg 같은 확장자도 그대로 둔다).
            if ImageFormat::from_path(src).ok() == Some(fmt) {
                return Ok(src.to_path_buf());
            }
            // 형식이 바뀌어 이름이 달라지는데 그 이름의 다른 파일이 이미 있으면(사진.png와
            // 사진.jpg가 함께 있는 폴더) 그것까지 덮어쓰지 않도록 새 이름을 찾는다.
            src.with_extension(ext)
        }
    };
    Ok(fsutil::unique_path(&p))
}

fn out_format(src: ImageFormat, o: &Options) -> ImageFormat {
    match o.format {
        OutFormat::Keep => match src {
            ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP => src,
            // 그 외(BMP/TIFF/GIF 등)는 PNG로
            _ => ImageFormat::Png,
        },
        OutFormat::Jpeg => ImageFormat::Jpeg,
        OutFormat::Png => ImageFormat::Png,
        OutFormat::Webp => ImageFormat::WebP,
    }
}

/// 결과 이름 정하기와 쓰기를 한 번에 하나씩만. 여러 파일을 동시에 처리할 때 `a.bmp`와 `a.png`가
/// 같은 `a_opt.png`를 골라 서로 덮어쓰는 일을 막는다.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 파일 하나 처리.
pub fn process(src: &Path, o: &Options) -> Result<Outcome> {
    let before = std::fs::metadata(src)?.len();
    let (reader, src_fmt) = open(src)?;
    if is_animated(src, src_fmt) {
        bail!("움직이는 이미지는 첫 장만 남게 되어 건너뜁니다");
    }
    let img = decode(reader)?;
    let out_fmt = out_format(src_fmt, o);
    let orig_dims = (img.width(), img.height());
    let (w, h) = target_size(orig_dims.0, orig_dims.1, o);
    let mut img = resize(img, w, h)?;
    if let Some(wm) = &o.watermark {
        img = apply_watermark(img, wm, o)?;
    }
    let (bytes, dims, note) = if o.target_kb > 0 {
        encode_to_target(img, out_fmt, o)?
    } else {
        (encode(&img, out_fmt, o)?, (w, h), None)
    };

    let _writing = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dst = output_path(src, out_fmt, o)?;
    let same_fmt = out_fmt == src_fmt;
    let untouched = orig_dims == dims && o.watermark.is_none();
    if o.keep_if_larger && same_fmt && bytes.len() as u64 >= before && untouched {
        if dst != src {
            std::fs::copy(src, &dst)?;
            if o.output == OutputMode::Overwrite {
                std::fs::remove_file(src).ok();
            }
        }
        return Ok(Outcome { dst, before, after: before, dims, note: Some("결과가 더 커서 원본 유지".into()) });
    }

    fsutil::atomic_write(&dst, &bytes)?;
    if o.output == OutputMode::Overwrite && dst != src {
        std::fs::remove_file(src).ok();
    }
    Ok(Outcome { dst, before, after: bytes.len() as u64, dims, note })
}

// ───────────────────────── 일괄 처리 ─────────────────────────

/// 한 파일을 처리하는 동안 쓸 메모리 어림값(바이트). 헤더만 읽으므로 빠르다.
///
/// 2400만 화소 JPG로 잰 최대 사용량에 맞췄다: 디코딩만 112MB(원본 화소당 약 5바이트),
/// 여기에 결과 화소당 JPG 12 · WebP 6 · PNG 17 · PNG 색 줄이기 28바이트가 더 든다.
fn estimate_memory(path: &Path, o: &Options) -> u64 {
    let (dims, src_fmt) = match open(path) {
        Ok((reader, fmt)) => (reader.into_dimensions().ok(), fmt),
        Err(_) => (None, ImageFormat::Jpeg),
    };
    let (w, h) = dims.unwrap_or((4000, 3000));
    let (tw, th) = target_size(w, h, o);
    let per_out = match out_format(src_fmt, o) {
        ImageFormat::Jpeg => 12,
        ImageFormat::WebP => 8,
        _ if o.png_quantize || o.target_kb > 0 => 30,
        _ => 20,
    };
    w as u64 * h as u64 * 5 + tw as u64 * th as u64 * per_out + (8 << 20)
}

/// 여러 파일을 코어 수만큼 동시에 처리한다. 끝난 파일마다 `on_done(번호, 결과)`를 부른다.
///
/// 큰 사진 수십 장을 한꺼번에 디코딩해 메모리가 바닥나지 않도록, 남은 메모리의 절반을 예산으로
/// 삼아 동시 처리량을 조절한다. 파일 단위 작업은 전용 스레드에서 돌린다 — rayon 작업자 안에서
/// 기다리면, 안쪽 병렬 처리(oxipng 등)가 훔쳐 온 다른 파일 작업이 같은 문 앞에서 멈춰 교착된다.
pub fn run_batch<F>(files: &[PathBuf], o: &Options, cancel: &AtomicBool, on_done: F)
where
    F: Fn(usize, Result<Outcome>) + Sync,
{
    let gate = MemoryGate::for_this_pc();
    let next = AtomicUsize::new(0);
    let workers = suite_core::sys::cpu_count().min(files.len()).max(1);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= files.len() || cancel.load(Ordering::Relaxed) {
                    break;
                }
                let _permit = gate.acquire(estimate_memory(&files[i], o));
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                on_done(i, process(&files[i], o));
            });
        }
    });
}

/// 폴더는 안의 이미지로 펼친다.
pub fn expand_inputs(paths: &[PathBuf]) -> Vec<PathBuf> {
    let exts = suite_core::catalog::IMAGE_EXTS;
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for p in paths {
        if p.is_dir() {
            out.extend(fsutil::list_files_with_ext(p, exts).into_iter().filter(|f| seen.insert(f.clone())));
        } else if exts.contains(&fsutil::ext_lower(p).as_str()) && seen.insert(p.clone()) {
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
    use suite_image::convert_to_srgb;
    use image::GenericImageView;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("imgopt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn gradient(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x * y) % 256) as u8]))
    }

    fn sample(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let p = dir.join(name);
        gradient(w, h).save(&p).unwrap();
        p
    }

    /// 사진처럼 부드러운 무늬(목표 용량·화질 시험용).
    fn photo(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32 / 37.0, y as f32 / 23.0);
            let v = |p: f32| ((fx + p).sin() * (fy * 1.3 + p).cos() * 100.0 + 128.0 + ((x * 7 + y * 13) % 17) as f32) as u8;
            image::Rgb([v(0.0), v(1.1), v(2.3)])
        })
    }

    fn max_diff(a: &image::RgbImage, b: &image::RgbImage) -> u8 {
        a.as_raw().iter().zip(b.as_raw()).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
    }

    #[test]
    fn resize_fit_and_formats() {
        let dir = temp("fmt");
        let src = sample(&dir, "사진.png", 800, 450);
        for (fmt, ext) in [(OutFormat::Webp, "webp"), (OutFormat::Jpeg, "jpg"), (OutFormat::Png, "png")] {
            let o = Options { format: fmt, max_w: 400, max_h: 400, ..Default::default() };
            let r = process(&src, &o).unwrap();
            assert_eq!(r.dims, (400, 225));
            assert!(r.dst.to_string_lossy().ends_with(&format!("사진_opt.{ext}")), "{}", r.dst.display());
            let back = image::open(&r.dst).unwrap();
            assert_eq!(back.dimensions(), (400, 225));
        }
        // 작은 이미지는 키우지 않음
        assert_eq!(target_size(100, 50, &Options::default()), (100, 50));
        assert_eq!(target_size(1000, 500, &Options { resize: ResizeMode::Percent, percent: 10, ..Default::default() }), (100, 50));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watermark_applies() {
        let dir = temp("wm");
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

    #[test]
    fn png_is_lossless_and_smaller_than_plain_encoder() {
        // 8비트·16비트·흑백·투명 모두 픽셀이 그대로 돌아와야 한다
        let rgb = DynamicImage::ImageRgb8(gradient(300, 200));
        let images = [
            rgb.clone(),
            DynamicImage::ImageRgba8(image::RgbaImage::from_fn(120, 90, |x, y| image::Rgba([x as u8, y as u8, (x + y) as u8, (x * 2) as u8]))),
            DynamicImage::ImageLuma8(image::GrayImage::from_fn(120, 90, |x, y| image::Luma([(x * y) as u8]))),
            DynamicImage::ImageRgb16(image::ImageBuffer::from_fn(64, 48, |x, y| image::Rgb([(x * 1000) as u16, (y * 1300) as u16, 54321]))),
            DynamicImage::ImageLumaA16(image::ImageBuffer::from_fn(64, 48, |x, y| image::LumaA([(x * 1000 + 7) as u16, (y * 1300) as u16 | 1]))),
        ];
        for img in images {
            let bytes = encode_png(&img, false).unwrap();
            let back = image::load_from_memory(&bytes).unwrap();
            // 완전 투명 픽셀의 색은 바뀔 수 있으므로 알파를 곱한 값으로 견준다
            let premul = |i: &DynamicImage| -> Vec<u32> {
                i.to_rgba16().pixels().flat_map(|p| [p.0[0] as u32 * p.0[3] as u32, p.0[1] as u32 * p.0[3] as u32, p.0[2] as u32 * p.0[3] as u32, p.0[3] as u32]).collect()
            };
            assert_eq!(premul(&img), premul(&back), "{:?}", img.color());
        }
        let mut plain = Vec::new();
        rgb.write_with_encoder(image::codecs::png::PngEncoder::new_with_quality(
            &mut plain,
            image::codecs::png::CompressionType::Best,
            image::codecs::png::FilterType::Adaptive,
        ))
        .unwrap();
        assert!(encode_png(&rgb, false).unwrap().len() < plain.len());
    }

    #[test]
    fn png_quantize_only_when_smaller() {
        // 사진 같은 이미지는 256색으로 줄이면 훨씬 작아진다
        let img = DynamicImage::ImageRgb8(photo(400, 300));
        let lossless = encode_png(&img, false).unwrap();
        let reduced = encode_png(&img, true).unwrap();
        assert!(reduced.len() * 10 < lossless.len() * 7, "{} vs {}", reduced.len(), lossless.len());
        let back = image::load_from_memory(&reduced).unwrap();
        assert_eq!(back.dimensions(), (400, 300));
        let d = back.to_rgb8().as_raw().iter().zip(img.to_rgb8().as_raw()).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
        assert!(d / (400 * 300 * 3) < 6, "평균 오차가 너무 큼");

        // 반투명이 섞여도 동작하고 알파가 유지된다
        let base = photo(200, 200);
        let alpha = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(200, 200, |x, y| {
            let p = base.get_pixel(x, y).0;
            image::Rgba([p[0], p[1], p[2], if x < 100 { 255 } else { (y * 255 / 199) as u8 }])
        }));
        let out = image::load_from_memory(&encode_png(&alpha, true).unwrap()).unwrap().to_rgba8();
        assert_eq!(out.get_pixel(10, 10).0[3], 255);
        assert!(out.get_pixel(150, 0).0[3] < 16);

        // 색이 몇 가지뿐이면 무손실 팔레트 그대로(색 줄이기를 켜도 결과가 같다)
        let flat = DynamicImage::ImageRgb8(image::RgbImage::from_fn(200, 100, |x, _| image::Rgb([(x / 50 * 60) as u8, 10, 200])));
        assert_eq!(encode_png(&flat, true).unwrap(), encode_png(&flat, false).unwrap());

        // 매끈한 반투명 그라데이션은 무손실이 더 작다 → 무손실을 고른다
        let smooth = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(500, 300, |x, y| image::Rgba([255, (x * 255 / 500) as u8, 40, (y * 255 / 300) as u8])));
        let (a, b) = (encode_png(&smooth, true).unwrap(), encode_png(&smooth, false).unwrap());
        assert!(a.len() <= b.len());
    }

    #[test]
    fn jpeg_gray_alpha_and_smaller_than_plain_encoder() {
        let img = DynamicImage::ImageRgb8(photo(640, 480));
        let ours = encode_jpeg(&img, 82).unwrap();
        let mut plain = Vec::new();
        img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut plain, 82)).unwrap();
        assert!(ours.len() < plain.len(), "{} vs {}", ours.len(), plain.len());
        let back = image::load_from_memory(&ours).unwrap();
        assert_eq!(back.dimensions(), (640, 480));

        // 흑백은 1채널 JPG로
        let gray = DynamicImage::ImageLuma8(image::GrayImage::from_fn(200, 100, |x, y| image::Luma([((x + y) % 256) as u8])));
        let back = image::load_from_memory(&encode_jpeg(&gray, 85).unwrap()).unwrap();
        assert_eq!(back.color(), image::ColorType::L8);

        // 투명은 흰색 위에 합성
        let clear = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 0, 0])));
        let back = image::load_from_memory(&encode_jpeg(&clear, 90).unwrap()).unwrap().to_rgb8();
        assert!(back.get_pixel(32, 32).0.iter().all(|c| *c > 250));
    }

    #[test]
    fn target_size_lowers_quality_then_dimensions() {
        let dir = temp("target");
        let src = dir.join("큰사진.png");
        photo(800, 600).save(&src).unwrap();
        let base = Options { format: OutFormat::Jpeg, resize: ResizeMode::None, quality: 90, ..Default::default() };
        let full = process(&src, &base).unwrap();
        let full_kb = (full.after / 1024) as u32;
        assert!(full_kb > 24, "표본이 너무 작다: {}", full.after);

        // 품질만 낮춰 맞출 수 있는 목표
        let kb = full_kb * 7 / 10;
        let r = process(&src, &Options { target_kb: kb, ..base.clone() }).unwrap();
        assert!(r.after <= kb as u64 * 1024, "{} > {kb}KB", r.after);
        assert_eq!(r.dims, (800, 600));
        assert!(r.note.as_deref().unwrap_or("").contains("품질"), "{:?}", r.note);

        // 크기까지 줄여야 하는 목표
        let kb = full_kb / 8;
        let r = process(&src, &Options { target_kb: kb, ..base.clone() }).unwrap();
        assert!(r.after <= kb as u64 * 1024, "{} > {kb}KB", r.after);
        assert!(r.dims.0 < 800 && r.note.as_deref().unwrap_or("").contains("축소"), "{:?} {:?}", r.dims, r.note);
        assert_eq!(image::open(&r.dst).unwrap().dimensions(), r.dims);

        // PNG는 색 줄이기 → 축소 순서
        let png = process(&src, &Options { format: OutFormat::Png, ..base.clone() }).unwrap();
        let kb = (png.after / 1024 / 4) as u32;
        let r = process(&src, &Options { format: OutFormat::Png, target_kb: kb, ..base.clone() }).unwrap();
        assert!(r.after <= kb as u64 * 1024, "{} > {kb}KB", r.after);
        assert!(r.note.is_some());

        // 이미 목표보다 작으면 그대로
        let r = process(&src, &Options { target_kb: 100_000, ..base }).unwrap();
        assert_eq!((r.after, r.note), (full.after, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wide_gamut_profile_is_converted_to_srgb() {
        // Display P3 프로필을 단 PNG: (200,40,40)은 sRGB에서 더 센 빨강이라 변환하면 값이 달라져야 한다
        let dir = temp("icc");
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let px: Vec<u8> = (0..64 * 64).flat_map(|i| if i % 2 == 0 { [200, 40, 40] } else { [40, 160, 220] }).collect();
        let mut raw = oxipng::RawImage::new(64, 64, oxipng::ColorType::RGB { transparent_color: None }, oxipng::BitDepth::Eight, px).unwrap();
        raw.add_icc_profile(&p3);
        let mut opts = oxipng::Options::from_preset(0);
        opts.color_type_reduction = false;
        opts.palette_reduction = false;
        let src = dir.join("p3.png");
        std::fs::write(&src, raw.create_optimized_png(&opts).unwrap()).unwrap();

        let (img, _) = load_oriented(&src).unwrap();
        let got = img.to_rgb8().get_pixel(0, 0).0;
        // P3(200,40,40) → sRGB 약 (216,24,34): 빨강은 더 세지고 초록은 줄어든다
        assert!(got[0] > 208 && got[1] < 34, "{got:?}");

        // sRGB 프로필은 손대지 않는다(반올림 오차도 없어야 한다)
        let srgb = moxcms::ColorProfile::new_srgb().encode().unwrap();
        let mut same = DynamicImage::ImageRgb8(gradient(64, 64));
        assert!(!convert_to_srgb(&mut same, &srgb));
        assert_eq!(max_diff(&same.to_rgb8(), &gradient(64, 64)), 0);

        // 16비트·알파도 변환되고 알파는 유지
        let mut wide = DynamicImage::ImageRgba16(image::ImageBuffer::from_pixel(8, 8, image::Rgba([51400u16, 10280, 10280, 12345])));
        assert!(convert_to_srgb(&mut wide, &p3));
        let p = wide.to_rgba16().get_pixel(3, 3).0;
        assert!(p[0] > 53500 && p[1] < 8800 && p[3] == 12345, "{p:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn animated_images_are_skipped() {
        let dir = temp("anim");
        let gif = dir.join("움짤.gif");
        {
            let mut enc = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
            for c in [0u8, 255] {
                enc.encode_frame(image::Frame::new(image::RgbaImage::from_pixel(16, 16, image::Rgba([c, 0, 0, 255])))).unwrap();
            }
        }
        let err = process(&gif, &Options::default()).unwrap_err();
        assert!(format!("{err:#}").contains("움직이는"), "{err:#}");
        // 한 장짜리 GIF는 PNG로 바뀐다
        let still = dir.join("그림.gif");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 200, 0, 255])).save(&still).unwrap();
        let r = process(&still, &Options::default()).unwrap();
        assert!(r.dst.to_string_lossy().ends_with("그림_opt.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_never_clobbers_a_different_file() {
        let dir = temp("over");
        let png = sample(&dir, "사진.png", 64, 64);
        let other = dir.join("사진.jpg");
        std::fs::write(&other, b"not mine").unwrap();
        let o = Options { format: OutFormat::Jpeg, output: OutputMode::Overwrite, resize: ResizeMode::None, ..Default::default() };
        let r = process(&png, &o).unwrap();
        assert_ne!(r.dst, other);
        assert_eq!(std::fs::read(&other).unwrap(), b"not mine");
        assert!(!png.exists() && r.dst.exists());

        // 형식이 같으면 그 자리에 덮어쓴다(.jpeg 확장자도 그대로)
        let jpg = dir.join("b.jpeg");
        DynamicImage::ImageRgb8(photo(320, 240)).save(&jpg).unwrap();
        let r = process(&jpg, &Options { format: OutFormat::Keep, quality: 50, ..o }).unwrap();
        assert_eq!(r.dst, jpg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_reports_every_file_and_names_do_not_collide() {
        let dir = temp("batch");
        // 같은 이름·다른 형식 → 결과 이름이 겹치지 않아야 한다
        let mut files = vec![];
        for i in 0..6 {
            let sub = dir.join(format!("{i}"));
            std::fs::create_dir_all(&sub).unwrap();
            files.push(sample(&sub, "a.png", 200 + i * 10, 100));
        }
        let bmp = dir.join("0").join("a.bmp");
        gradient(90, 60).save(&bmp).unwrap();
        files.push(bmp);
        files.push(dir.join("없는파일.png"));
        let out = dir.join("out");
        let o = Options { output: OutputMode::Folder, out_dir: Some(out.clone()), ..Default::default() };
        let results = Mutex::new(vec![None; files.len()]);
        run_batch(&files, &o, &AtomicBool::new(false), |i, r| results.lock().unwrap()[i] = Some(r.map(|o| o.dst).map_err(|e| e.to_string())));
        let results = results.into_inner().unwrap();
        assert!(results.iter().all(|r| r.is_some()));
        assert!(results[7].as_ref().unwrap().is_err());
        let mut names: Vec<PathBuf> = results.iter().flatten().filter_map(|r| r.clone().ok()).collect();
        assert_eq!(names.len(), 7);
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 7, "결과 이름이 겹쳤다");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 7);

        // 취소하면 더 시작하지 않는다
        let count = AtomicUsize::new(0);
        run_batch(&files, &o, &AtomicBool::new(true), |_, _| {
            count.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
