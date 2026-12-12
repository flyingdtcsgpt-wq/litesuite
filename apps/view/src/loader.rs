//! 백그라운드 디코딩 + 이웃 이미지 미리 읽기. 현재·이전·다음 3장만 메모리에 둔다.

use anyhow::{Context, Result};
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use suite_ui::egui;

pub struct Decoded {
    /// 화면 표시용(최대 텍스처 크기 이하로 축소됐을 수 있음)
    pub rgba: RgbaImage,
    pub orig_w: u32,
    pub orig_h: u32,
    pub exif: Vec<(String, String)>,
    pub file_size: u64,
    pub format: String,
}

enum Slot {
    Loading,
    Ready(Arc<Decoded>),
    Failed(String),
}

pub enum State {
    None,
    Loading,
    Ready(Arc<Decoded>),
    Failed(String),
}

pub struct Loader {
    slots: Arc<Mutex<HashMap<PathBuf, Slot>>>,
    pub max_side: u32,
}

impl Loader {
    pub fn new() -> Loader {
        Loader { slots: Arc::default(), max_side: 8192 }
    }

    pub fn request(&self, path: &Path, ctx: &egui::Context) {
        let mut slots = self.slots.lock().unwrap();
        if slots.contains_key(path) {
            return;
        }
        slots.insert(path.to_path_buf(), Slot::Loading);
        let (slots, path, ctx, max) = (self.slots.clone(), path.to_path_buf(), ctx.clone(), self.max_side);
        std::thread::spawn(move || {
            let slot = match decode(&path, max) {
                Ok(d) => Slot::Ready(Arc::new(d)),
                Err(e) => Slot::Failed(format!("{e:#}")),
            };
            // 그 사이 목록에서 빠졌으면 버린다(메모리 반환)
            if let Some(s) = slots.lock().unwrap().get_mut(&path) {
                *s = slot;
            }
            ctx.request_repaint();
        });
    }

    pub fn state(&self, path: &Path) -> State {
        match self.slots.lock().unwrap().get(path) {
            None => State::None,
            Some(Slot::Loading) => State::Loading,
            Some(Slot::Ready(d)) => State::Ready(d.clone()),
            Some(Slot::Failed(e)) => State::Failed(e.clone()),
        }
    }

    pub fn get(&self, path: &Path) -> Option<Arc<Decoded>> {
        match self.state(path) {
            State::Ready(d) => Some(d),
            _ => None,
        }
    }

    pub fn retain(&self, keep: &[&PathBuf]) {
        self.slots.lock().unwrap().retain(|p, _| keep.contains(&p));
    }

    pub fn invalidate(&self, path: &Path) {
        self.slots.lock().unwrap().remove(path);
    }
}

/// EXIF 방향을 적용해 읽는다(세로 사진이 눕지 않게).
pub fn load_oriented(path: &Path) -> Result<(DynamicImage, String)> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    let format = reader.format().map(|f| format!("{f:?}").to_uppercase()).unwrap_or_else(|| "?".into());
    let mut decoder = reader.into_decoder().context("지원하지 않는 이미지 형식")?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).context("이미지를 해석할 수 없습니다")?;
    img.apply_orientation(orientation);
    Ok((img, format))
}

fn decode(path: &Path, max_side: u32) -> Result<Decoded> {
    let (img, format) = load_oriented(path)?;
    let (orig_w, orig_h) = (img.width(), img.height());
    let img = if orig_w > max_side || orig_h > max_side { img.thumbnail(max_side, max_side) } else { img };
    Ok(Decoded {
        rgba: img.into_rgba8(),
        orig_w,
        orig_h,
        exif: read_exif(path),
        file_size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        format,
    })
}

fn read_exif(path: &Path) -> Vec<(String, String)> {
    use exif::{In, Tag};
    let Ok(file) = std::fs::File::open(path) else { return vec![] };
    let Ok(ex) = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file)) else { return vec![] };
    let wanted = [
        (Tag::Make, "제조사"),
        (Tag::Model, "모델"),
        (Tag::LensModel, "렌즈"),
        (Tag::DateTimeOriginal, "촬영 일시"),
        (Tag::ExposureTime, "노출 시간"),
        (Tag::FNumber, "조리개"),
        (Tag::PhotographicSensitivity, "ISO"),
        (Tag::FocalLength, "초점 거리"),
        (Tag::Flash, "플래시"),
        (Tag::Software, "소프트웨어"),
        (Tag::GPSLatitude, "위도"),
        (Tag::GPSLongitude, "경도"),
    ];
    wanted
        .iter()
        .filter_map(|(tag, label)| {
            ex.get_field(*tag, In::PRIMARY)
                .map(|f| (label.to_string(), f.display_value().with_unit(&ex).to_string().trim_matches('"').to_string()))
        })
        .collect()
}

/// 회전(시계 방향 90°×n)과 자르기(회전 후 좌표, 원본 픽셀 [x,y,w,h])를 원본 해상도로 적용해 저장.
pub fn save_edited(src: &Path, dst: &Path, quarter_turns: u8, crop: Option<[f32; 4]>) -> Result<()> {
    let (mut img, _) = load_oriented(src)?;
    img = match quarter_turns % 4 {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img,
    };
    if let Some([x, y, w, h]) = crop {
        let x = x.max(0.0) as u32;
        let y = y.max(0.0) as u32;
        let w = (w as u32).min(img.width().saturating_sub(x)).max(1);
        let h = (h as u32).min(img.height().saturating_sub(y)).max(1);
        img = img.crop_imm(x, y, w, h);
    }
    let tmp = suite_core::fsutil::tmp_sibling(dst);
    let ext = suite_core::fsutil::ext_lower(dst);
    let format = image::ImageFormat::from_extension(&ext).context("저장할 수 없는 확장자")?;
    {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        if format == image::ImageFormat::Jpeg {
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
            img.to_rgb8().write_with_encoder(enc)?;
        } else {
            img.write_to(&mut out, format)?;
        }
    }
    suite_core::fsutil::replace_file(&tmp, dst)
}
