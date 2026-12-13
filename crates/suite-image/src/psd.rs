//! 포토샵 파일(PSD·PSB) 읽기.
//!
//! 레이어를 하나하나 합치지 않고, 포토샵이 파일 끝에 넣어 두는 **합친 그림**을 읽는다(다른 프로그램과 주고받으라고
//! 있는 부분이라 레이어 효과·혼합 모드까지 포토샵이 계산한 결과 그대로다). "호환성 최대화"를 끄고 저장한
//! 파일에는 합친 그림이 없어서, 그때는 파일 속 작은 미리보기(JPEG)를 대신 돌려주고 그 사실을 알린다.
//!
//! 지원: 8·16·32비트, RGB·회색·CMYK·색인·Lab·이중톤·다채널·비트맵, 압축 없음·RLE, 투명(합친 알파), 색 프로필.

use anyhow::{bail, ensure, Context, Result};
use image::DynamicImage;

/// 읽은 결과.
pub struct Psd {
    /// 8비트 RGB·RGBA·회색·회색+알파
    pub image: DynamicImage,
    /// 문서 크기(미리보기만 읽었을 때는 `image`보다 크다)
    pub width: u32,
    pub height: u32,
    /// RGB 문서의 색 프로필(CMYK·Lab은 이미 sRGB로 바꿔서 돌려준다)
    pub icc: Option<Vec<u8>>,
    /// 파일에 들어 있던 EXIF(TIFF 구조 그대로)
    pub exif: Option<Vec<u8>>,
    /// 합친 그림이 없어 작은 미리보기만 읽었으면 true
    pub thumbnail_only: bool,
}

pub fn is_psd(head: &[u8]) -> bool {
    head.len() >= 6 && &head[..4] == b"8BPS" && matches!(head[5], 1 | 2) && head[4] == 0
}

/// 문서 크기만 읽는다.
pub fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let h = Header::parse(data).ok()?;
    Some((h.width, h.height))
}

/// 한 번에 읽는 가장 큰 그림(화소 수). 이보다 크면 메모리를 수 GB 쓰게 된다.
const MAX_PIXELS: u64 = 400_000_000;

#[derive(Debug, Clone, Copy)]
struct Header {
    psb: bool,
    channels: usize,
    width: u32,
    height: u32,
    depth: u16,
    mode: u16,
}

const BITMAP: u16 = 0;
const GRAY: u16 = 1;
const INDEXED: u16 = 2;
const RGB: u16 = 3;
const CMYK: u16 = 4;
const MULTI: u16 = 7;
const DUOTONE: u16 = 8;
const LAB: u16 = 9;

impl Header {
    fn parse(data: &[u8]) -> Result<Header> {
        ensure!(data.len() >= 26 && &data[..4] == b"8BPS", "포토샵 파일이 아닙니다");
        let version = be16(data, 4);
        ensure!(version == 1 || version == 2, "알 수 없는 PSD 버전({version})");
        let h = Header {
            psb: version == 2,
            channels: be16(data, 12) as usize,
            height: be32(data, 14),
            width: be32(data, 18),
            depth: be16(data, 22),
            mode: be16(data, 24),
        };
        ensure!((1..=56).contains(&h.channels) && h.width > 0 && h.height > 0, "PSD 머리말이 올바르지 않습니다");
        ensure!(matches!(h.depth, 1 | 8 | 16 | 32), "지원하지 않는 색 깊이({}비트)", h.depth);
        ensure!(
            matches!(h.mode, BITMAP | GRAY | INDEXED | RGB | CMYK | MULTI | DUOTONE | LAB),
            "알 수 없는 색 방식({})",
            h.mode
        );
        Ok(h)
    }

    /// 색을 이루는 채널 수(그 뒤는 알파·별색 채널).
    fn color_channels(&self) -> usize {
        match self.mode {
            RGB | LAB => 3,
            CMYK => 4,
            MULTI if self.channels >= 3 => 3,
            _ => 1,
        }
    }

    fn row_bytes(&self) -> usize {
        match self.depth {
            1 => (self.width as usize).div_ceil(8),
            d => self.width as usize * (d as usize / 8),
        }
    }
}

fn be16(d: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([d[at], d[at + 1]])
}

fn be32(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

/// 길이가 앞에 붙은 구역을 하나 잘라 내고 그 뒤 자리를 돌려준다.
fn section(data: &[u8], at: usize, wide: bool) -> Result<(&[u8], usize)> {
    let n = if wide { 8 } else { 4 };
    ensure!(at + n <= data.len(), "PSD가 중간에 끊겼습니다");
    let len = if wide { u64::from_be_bytes(data[at..at + 8].try_into().unwrap()) } else { be32(data, at) as u64 };
    let start = at + n;
    let end = (start as u64).checked_add(len).filter(|e| *e <= data.len() as u64).context("PSD가 중간에 끊겼습니다")? as usize;
    Ok((&data[start..end], end))
}

#[derive(Default)]
struct Resources<'a> {
    icc: Option<&'a [u8]>,
    exif: Option<&'a [u8]>,
    /// 미리보기 JPEG
    thumbnail: Option<&'a [u8]>,
    /// 합친 그림이 진짜인지(없으면 모름)
    real_merged: Option<bool>,
    /// 색인 색에서 투명으로 쓰는 번호
    transparent_index: Option<u8>,
}

fn resources(mut d: &[u8]) -> Resources<'_> {
    let mut r = Resources::default();
    while d.len() >= 12 {
        let id = be16(d, 4);
        // 이름(파스칼 문자열)은 길이 바이트까지 합쳐 짝수로 맞춘다
        let name = 1 + d[6] as usize;
        let at = 6 + name + (name & 1);
        if at + 4 > d.len() {
            break;
        }
        let size = be32(d, at) as usize;
        let Some(body) = d.get(at + 4..at + 4 + size) else { break };
        match id {
            0x040F => r.icc = Some(body),
            0x0422 => r.exif = Some(body),
            0x040C if body.len() > 28 && be32(body, 0) == 1 => r.thumbnail = Some(&body[28..]),
            0x0421 if body.len() >= 5 => r.real_merged = Some(body[4] != 0),
            0x0417 if body.len() >= 2 => r.transparent_index = u8::try_from(be16(body, 0)).ok(),
            _ => {}
        }
        d = d.get(at + 4 + size + (size & 1)..).unwrap_or(&[]);
    }
    r
}

/// 합친 그림의 첫 여분 채널이 투명도인가: 레이어 수가 음수로 적혀 있으면 그렇다.
/// (그렇지 않은 여분 채널은 저장해 둔 선택 영역이나 별색이라 투명도로 쓰면 그림이 뜯겨 보인다.)
fn merged_alpha(layers: &[u8], psb: bool) -> bool {
    let Ok((info, mut at)) = section(layers, 0, psb) else { return false };
    if info.len() >= 2 {
        return (be16(info, 0) as i16) < 0;
    }
    // 16·32비트 문서는 레이어 정보를 덧붙임 블록(Lr16·Lr32)에 둔다
    let Ok((_mask, next)) = section(layers, at, false) else { return false };
    at = next;
    while at + 12 <= layers.len() {
        let (sig, key) = (&layers[at..at + 4], &layers[at + 4..at + 8]);
        if sig != b"8BIM" && sig != b"8B64" {
            return false;
        }
        let wide = psb && matches!(key, b"LMsk" | b"Lr16" | b"Lr32" | b"Layr" | b"Mt16" | b"Mt32" | b"Mtrn" | b"Alph" | b"FMsk" | b"lnk2" | b"FEid" | b"FXid" | b"PxSD");
        let Ok((body, next)) = section(layers, at + 8, wide) else { return false };
        if matches!(key, b"Lr16" | b"Lr32") {
            return body.len() >= 2 && (be16(body, 0) as i16) < 0;
        }
        // 길이는 4의 배수로 올림
        at = next + ((4 - (body.len() & 3)) & 3);
    }
    false
}

pub fn decode(data: &[u8]) -> Result<Psd> {
    let h = Header::parse(data)?;
    let (palette, at) = section(data, 26, false)?;
    let (res, at) = section(data, at, false)?;
    let (layers, at) = section(data, at, h.psb)?;
    let res = resources(res);
    let exif = res.exif.map(<[u8]>::to_vec);
    let thumb = |why: anyhow::Error| -> Result<Psd> {
        let jpeg = res.thumbnail.context(why)?;
        let image = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).context("PSD 미리보기를 읽지 못했습니다")?;
        Ok(Psd { image, width: h.width, height: h.height, icc: None, exif: exif.clone(), thumbnail_only: true })
    };
    if res.real_merged == Some(false) && res.thumbnail.is_some() {
        return thumb(anyhow::anyhow!("합친 그림이 없습니다"));
    }
    match merged(data, at, &h, palette, &res, merged_alpha(layers, h.psb)) {
        Ok((image, icc)) => Ok(Psd { image, width: h.width, height: h.height, icc, exif: exif.clone(), thumbnail_only: false }),
        Err(e) => thumb(e),
    }
}

/// 합친 그림 구역을 읽어 화면용 8비트 그림으로 만든다.
fn merged(data: &[u8], at: usize, h: &Header, palette: &[u8], res: &Resources, alpha: bool) -> Result<(DynamicImage, Option<Vec<u8>>)> {
    let (w, hh) = (h.width as usize, h.height as usize);
    ensure!(h.width as u64 * h.height as u64 <= MAX_PIXELS, "너무 큰 그림입니다({}×{})", h.width, h.height);
    ensure!(at + 2 <= data.len(), "합친 그림이 들어 있지 않습니다");
    let compression = be16(data, at);
    let body = &data[at + 2..];
    let color = h.color_channels();
    ensure!(h.channels >= color, "채널 수가 색 모드와 맞지 않습니다");
    let alpha = alpha && h.channels > color && h.depth != 1;
    // 읽어 둘 채널(색 + 알파). 그 뒤 채널은 건너뛴다
    let keep = color + alpha as usize;
    let row_bytes = h.row_bytes();
    let mut px = vec![0u8; w * hh * keep];
    let mut row = vec![0u8; row_bytes];
    let mut put = |c: usize, y: usize, row: &[u8]| {
        let out = &mut px[y * w * keep..(y + 1) * w * keep];
        match h.depth {
            // 비트맵은 1이 검정
            1 => (0..w).for_each(|x| out[x] = if row[x / 8] & (0x80 >> (x % 8)) != 0 { 0 } else { 255 }),
            8 => (0..w).for_each(|x| out[x * keep + c] = row[x]),
            16 => (0..w).for_each(|x| out[x * keep + c] = ((be16(row, x * 2) as u32 * 255 + 32767) / 65535) as u8),
            // 32비트는 빛의 세기(선형)라 화면용 곡선을 입힌다. 알파는 그대로
            _ => (0..w).for_each(|x| {
                let v = f32::from_be_bytes(row[x * 4..x * 4 + 4].try_into().unwrap());
                let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
                out[x * keep + c] = (if c < color { linear_to_srgb(v) } else { v } * 255.0 + 0.5) as u8;
            }),
        }
    };
    match compression {
        0 => {
            ensure!(body.len() >= row_bytes * hh * keep, "합친 그림이 중간에 끊겼습니다");
            for c in 0..keep {
                for y in 0..hh {
                    let start = (c * hh + y) * row_bytes;
                    put(c, y, &body[start..start + row_bytes]);
                }
            }
        }
        1 => {
            // 줄마다 압축된 길이가 먼저 모두 나온다(채널 수 × 높이)
            let n = if h.psb { 4 } else { 2 };
            let rows = h.channels * hh;
            ensure!(body.len() >= rows * n, "합친 그림이 중간에 끊겼습니다");
            let len_of = |i: usize| if h.psb { be32(body, i * 4) as usize } else { be16(body, i * 2) as usize };
            let mut at = rows * n;
            for c in 0..keep {
                for y in 0..hh {
                    let len = len_of(c * hh + y);
                    let packed = body.get(at..at + len).context("합친 그림이 중간에 끊겼습니다")?;
                    unpack_bits(packed, &mut row);
                    put(c, y, &row);
                    at += len;
                }
            }
        }
        2 | 3 => bail!("ZIP으로 압축된 합친 그림은 읽지 못합니다"),
        other => bail!("알 수 없는 압축 방식({other})"),
    }

    let size = (h.width, h.height);
    let rgb = |px: Vec<u8>, with_alpha: bool| -> Result<DynamicImage> {
        Ok(if with_alpha {
            DynamicImage::ImageRgba8(image::RgbaImage::from_raw(size.0, size.1, px).context("그림 크기 오류")?)
        } else {
            DynamicImage::ImageRgb8(image::RgbImage::from_raw(size.0, size.1, px).context("그림 크기 오류")?)
        })
    };
    let icc = res.icc.map(<[u8]>::to_vec);
    match h.mode {
        RGB | MULTI if color == 3 => {
            if alpha {
                unmatte(&mut px, 4);
            }
            Ok((rgb(px, alpha)?, icc.filter(|_| h.mode == RGB)))
        }
        CMYK => {
            let px = cmyk_to_rgb(px, keep, alpha, res.icc);
            Ok((rgb(px, alpha)?, None))
        }
        LAB => {
            let mut out = px;
            for p in out.chunks_exact_mut(keep) {
                let [r, g, b] = lab_to_srgb(p[0], p[1], p[2]);
                p[..3].copy_from_slice(&[r, g, b]);
            }
            Ok((rgb(out, alpha)?, None))
        }
        INDEXED => {
            ensure!(palette.len() >= 768, "색인 색 표가 없습니다");
            let transparent = res.transparent_index;
            let n = if transparent.is_some() { 4 } else { 3 };
            let mut out = Vec::with_capacity(w * hh * n);
            for &i in px.iter().step_by(keep) {
                let i = i as usize;
                out.extend([palette[i], palette[256 + i], palette[512 + i]]);
                if let Some(t) = transparent {
                    out.push(if i == t as usize { 0 } else { 255 });
                }
            }
            Ok((rgb(out, transparent.is_some())?, None))
        }
        // 회색·이중톤·비트맵·채널이 모자란 다채널
        _ => {
            if alpha {
                unmatte(&mut px, 2);
                Ok((DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_raw(size.0, size.1, px).context("그림 크기 오류")?), None))
            } else {
                Ok((DynamicImage::ImageLuma8(image::GrayImage::from_raw(size.0, size.1, px).context("그림 크기 오류")?), None))
            }
        }
    }
}

/// PackBits 한 줄 풀기. 모자라는 부분은 0으로 둔다.
fn unpack_bits(mut src: &[u8], dst: &mut [u8]) {
    let mut at = 0;
    while at < dst.len() {
        let Some((&n, rest)) = src.split_first() else { break };
        src = rest;
        if n < 128 {
            let len = (n as usize + 1).min(dst.len() - at).min(src.len());
            dst[at..at + len].copy_from_slice(&src[..len]);
            src = &src[len..];
            at += len;
        } else if n > 128 {
            let Some((&v, rest)) = src.split_first() else { break };
            src = rest;
            let len = (257 - n as usize).min(dst.len() - at);
            dst[at..at + len].fill(v);
            at += len;
        }
    }
    dst[at..].fill(0);
}

/// 합친 그림은 투명한 곳이 흰 바탕과 섞여 저장된다. 원래 색으로 되돌린다.
fn unmatte(px: &mut [u8], n: usize) {
    for p in px.chunks_exact_mut(n) {
        let a = p[n - 1] as i32;
        if a == 0 || a == 255 {
            continue;
        }
        for c in &mut p[..n - 1] {
            *c = ((*c as i32 + a - 255) * 255 / a).clamp(0, 255) as u8;
        }
    }
}

fn linear_to_srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// PSD의 CMYK는 뒤집혀 저장된다(255 = 잉크 없음). 색 프로필이 있으면 그것으로, 없으면 간단한 식으로 바꾼다.
fn cmyk_to_rgb(mut px: Vec<u8>, keep: usize, alpha: bool, icc: Option<&[u8]>) -> Vec<u8> {
    use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};
    let n = if alpha { 4 } else { 3 };
    let transform = icc
        .and_then(|icc| ColorProfile::new_from_slice(icc).ok())
        .filter(|p| p.color_space == DataColorSpace::Cmyk)
        .and_then(|p| p.create_transform_8bit(Layout::Rgba, &ColorProfile::new_srgb(), Layout::Rgb, TransformOptions::default()).ok());
    let mut out = vec![0u8; px.len() / keep * n];
    const CHUNK: usize = 1 << 14;
    let (mut ink, mut rgb) = (vec![0u8; CHUNK * 4], vec![0u8; CHUNK * 3]);
    for (src, dst) in px.chunks_mut(CHUNK * keep).zip(out.chunks_mut(CHUNK * n)) {
        let count = src.len() / keep;
        let done = transform.as_ref().is_some_and(|t| {
            for (i, p) in src.chunks_exact(keep).enumerate() {
                ink[i * 4..i * 4 + 4].copy_from_slice(&[255 - p[0], 255 - p[1], 255 - p[2], 255 - p[3]]);
            }
            t.transform(&ink[..count * 4], &mut rgb[..count * 3]).is_ok()
        });
        for (i, (p, o)) in src.chunks_exact(keep).zip(dst.chunks_exact_mut(n)).enumerate() {
            if done {
                o[..3].copy_from_slice(&rgb[i * 3..i * 3 + 3]);
            } else {
                let k = p[3] as u32;
                o[..3].copy_from_slice(&[(p[0] as u32 * k / 255) as u8, (p[1] as u32 * k / 255) as u8, (p[2] as u32 * k / 255) as u8]);
            }
            if alpha {
                o[3] = p[4];
            }
        }
    }
    if alpha {
        unmatte(&mut out, 4);
    }
    out
}

/// Lab(D50) 8비트 → sRGB.
fn lab_to_srgb(l: u8, a: u8, b: u8) -> [u8; 3] {
    let l = l as f32 * (100.0 / 255.0);
    let (a, b) = (a as f32 - 128.0, b as f32 - 128.0);
    let fy = (l + 16.0) / 116.0;
    let (fx, fz) = (fy + a / 500.0, fy - b / 200.0);
    let f = |t: f32| if t > 6.0 / 29.0 { t * t * t } else { 3.0 * (6.0f32 / 29.0).powi(2) * (t - 4.0 / 29.0) };
    // D50 기준 흰색
    let (x, y, z) = (0.964_22 * f(fx), f(fy), 0.825_21 * f(fz));
    // D50 XYZ → 선형 sRGB(브래드퍼드 보정 포함)
    let r = 3.133_856 * x - 1.616_866_7 * y - 0.490_614_6 * z;
    let g = -0.978_768_4 * x + 1.916_141_5 * y + 0.033_454 * z;
    let bl = 0.071_945_3 * x - 0.228_991_4 * y + 1.405_242_7 * z;
    [r, g, bl].map(|v| (linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0 + 0.5) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 시험용 PSD를 만든다. `planes`는 채널별 화소(8비트는 1바이트, 16비트는 2바이트 빅엔디언).
    #[allow(clippy::too_many_arguments)]
    fn build(psb: bool, mode: u16, depth: u16, w: u32, h: u32, planes: &[Vec<u8>], rle: bool, palette: &[u8], resources: &[(u16, Vec<u8>)], layer_count: Option<i16>) -> Vec<u8> {
        let mut f = b"8BPS".to_vec();
        f.extend((if psb { 2u16 } else { 1 }).to_be_bytes());
        f.extend([0; 6]);
        f.extend((planes.len() as u16).to_be_bytes());
        f.extend(h.to_be_bytes());
        f.extend(w.to_be_bytes());
        f.extend(depth.to_be_bytes());
        f.extend(mode.to_be_bytes());
        f.extend((palette.len() as u32).to_be_bytes());
        f.extend(palette);
        let mut res = Vec::new();
        for (id, body) in resources {
            res.extend(b"8BIM");
            res.extend(id.to_be_bytes());
            res.extend([0, 0]); // 빈 이름
            res.extend((body.len() as u32).to_be_bytes());
            res.extend(body);
            if body.len() % 2 == 1 {
                res.push(0);
            }
        }
        f.extend((res.len() as u32).to_be_bytes());
        f.extend(res);
        // 레이어 구역: 레이어 정보(개수만) + 빈 마스크 정보
        let mut layers = Vec::new();
        let info: Vec<u8> = layer_count.map(|n| n.to_be_bytes().to_vec()).unwrap_or_default();
        if psb {
            layers.extend((info.len() as u64).to_be_bytes());
        } else {
            layers.extend((info.len() as u32).to_be_bytes());
        }
        layers.extend(&info);
        layers.extend(0u32.to_be_bytes());
        if psb {
            f.extend((layers.len() as u64).to_be_bytes());
        } else {
            f.extend((layers.len() as u32).to_be_bytes());
        }
        f.extend(layers);
        let row_bytes = planes[0].len() / h as usize;
        if rle {
            f.extend(1u16.to_be_bytes());
            let mut counts = Vec::new();
            let mut body = Vec::new();
            for plane in planes {
                for row in plane.chunks(row_bytes) {
                    let packed = pack_bits(row);
                    if psb {
                        counts.extend((packed.len() as u32).to_be_bytes());
                    } else {
                        counts.extend((packed.len() as u16).to_be_bytes());
                    }
                    body.extend(packed);
                }
            }
            f.extend(counts);
            f.extend(body);
        } else {
            f.extend(0u16.to_be_bytes());
            planes.iter().for_each(|p| f.extend(p));
        }
        f
    }

    /// 같은 값이 이어지면 묶고 아니면 그대로 적는 간단한 PackBits.
    fn pack_bits(row: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < row.len() {
            let run = row[i..].iter().take(128).take_while(|b| **b == row[i]).count();
            if run >= 2 {
                out.extend([(257 - run) as u8, row[i]]);
                i += run;
            } else {
                let mut len = 1;
                while i + len < row.len() && len < 128 && !(i + len + 1 < row.len() && row[i + len] == row[i + len + 1]) {
                    len += 1;
                }
                out.push((len - 1) as u8);
                out.extend(&row[i..i + len]);
                i += len;
            }
        }
        out
    }

    fn plane(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| f(x, y)).collect()
    }

    #[test]
    fn rgb_raw_rle_and_psb_give_the_same_pixels() {
        let (w, h) = (37, 11);
        let planes = [plane(w, h, |x, _| (x * 6) as u8), plane(w, h, |_, y| (y * 20) as u8), plane(w, h, |x, y| if (x / 8 + y / 4) % 2 == 0 { 200 } else { 10 })];
        let want: Vec<u8> = (0..(w * h) as usize).flat_map(|i| [planes[0][i], planes[1][i], planes[2][i]]).collect();
        for (psb, rle) in [(false, false), (false, true), (true, false), (true, true)] {
            let file = build(psb, RGB, 8, w, h, &planes, rle, &[], &[(0x040F, b"icc bytes".to_vec())], None);
            assert!(is_psd(&file));
            assert_eq!(dimensions(&file), Some((w, h)));
            let psd = decode(&file).unwrap();
            assert_eq!((psd.width, psd.height, psd.thumbnail_only), (w, h, false));
            assert_eq!(psd.image.as_rgb8().unwrap().as_raw(), &want, "psb {psb} rle {rle}");
            assert_eq!(psd.icc.as_deref(), Some(&b"icc bytes"[..]));
        }
    }

    #[test]
    fn extra_channel_is_alpha_only_when_the_file_says_so() {
        let (w, h) = (4, 2);
        // 반투명 빨강: 저장된 색은 흰 바탕과 섞여 있다 (255·a + 255·(1-a), 0·a + 255·(1-a))
        let a = 128u32;
        let mixed = (255 - a) as u8;
        let planes = [plane(w, h, |_, _| 255), plane(w, h, |_, _| mixed), plane(w, h, |_, _| mixed), plane(w, h, |_, _| a as u8)];
        let with = decode(&build(false, RGB, 8, w, h, &planes, true, &[], &[], Some(-1))).unwrap();
        assert_eq!(with.image.as_rgba8().unwrap().get_pixel(0, 0).0, [255, 0, 0, 128]);
        // 레이어 수가 양수이거나 레이어가 없으면 넷째 채널은 저장해 둔 선택 영역이다: 색을 건드리지 않는다
        for count in [Some(1), None] {
            let without = decode(&build(false, RGB, 8, w, h, &planes, true, &[], &[], count)).unwrap();
            assert_eq!(without.image.as_rgb8().unwrap().get_pixel(0, 0).0, [255, mixed, mixed]);
        }
    }

    #[test]
    fn gray_sixteen_bit_indexed_bitmap_cmyk_and_lab() {
        // 16비트 회색: 0x0000, 0x8080, 0xFFFF → 0, 128, 255
        let deep: Vec<u8> = [0u16, 0x8080, 0xFFFF].iter().flat_map(|v| v.to_be_bytes()).collect();
        let psd = decode(&build(false, GRAY, 16, 3, 1, &[deep], false, &[], &[], None)).unwrap();
        assert_eq!(psd.image.as_luma8().unwrap().as_raw(), &[0, 128, 255]);

        // 색인: 표는 R 256개, G 256개, B 256개 순서. 투명 번호는 알파 0
        let mut palette = vec![0u8; 768];
        (palette[1], palette[257], palette[513]) = (10, 20, 30);
        (palette[2], palette[258], palette[514]) = (200, 100, 50);
        let psd = decode(&build(false, INDEXED, 8, 3, 1, &[vec![1, 2, 0]], true, &palette, &[(0x0417, vec![0, 0])], None)).unwrap();
        assert_eq!(psd.image.as_rgba8().unwrap().as_raw(), &[10, 20, 30, 255, 200, 100, 50, 255, 0, 0, 0, 0]);

        // 비트맵: 1이 검정, 줄은 바이트 단위로 채운다
        let psd = decode(&build(false, BITMAP, 1, 10, 2, &[vec![0b1010_0000, 0b0100_0000, 0xFF, 0xFF]], false, &[], &[], None)).unwrap();
        assert_eq!(psd.image.as_luma8().unwrap().as_raw()[..10], [0, 255, 0, 255, 255, 255, 255, 255, 255, 0]);
        assert!(psd.image.as_luma8().unwrap().as_raw()[10..].iter().all(|v| *v == 0));

        // CMYK(프로필 없음): 저장값 255 = 잉크 없음. 잉크 없음 → 흰색, 검정 잉크 가득 → 검정, 청록 잉크 가득 → 빨강이 0
        let planes = [vec![255, 255, 0], vec![255, 255, 255], vec![255, 255, 255], vec![255, 0, 255]];
        let psd = decode(&build(false, CMYK, 8, 3, 1, &planes, false, &[], &[], None)).unwrap();
        assert_eq!(psd.image.as_rgb8().unwrap().as_raw(), &[255, 255, 255, 0, 0, 0, 0, 255, 255]);
        assert!(psd.icc.is_none());

        // Lab: L 100% → 흰색, L 0 → 검정, 가운데 회색은 세 값이 같다
        let psd = decode(&build(false, LAB, 8, 3, 1, &[vec![255, 0, 128], vec![128, 128, 128], vec![128, 128, 128]], false, &[], &[], None)).unwrap();
        let px = psd.image.as_rgb8().unwrap().as_raw().clone();
        assert_eq!(px[..6], [255, 255, 255, 0, 0, 0]);
        assert!(px[6].abs_diff(px[7]) <= 1 && px[7].abs_diff(px[8]) <= 1 && (110..130).contains(&px[6]), "{px:?}");
    }

    #[test]
    fn files_without_a_merged_picture_fall_back_to_the_thumbnail() {
        let jpeg = {
            let img = image::RgbImage::from_pixel(40, 30, image::Rgb([200, 30, 30]));
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&img).unwrap();
            out
        };
        let mut thumb = 1u32.to_be_bytes().to_vec(); // 형식 1 = JPEG
        thumb.extend([0; 24]);
        thumb.extend(&jpeg);
        let no_merged = (0x0421, vec![0, 0, 0, 1, 0]);
        let planes = [plane(400, 300, |_, _| 255), plane(400, 300, |_, _| 255), plane(400, 300, |_, _| 255)];
        let psd = decode(&build(false, RGB, 8, 400, 300, &planes, true, &[], &[(0x040C, thumb.clone()), no_merged], None)).unwrap();
        assert!(psd.thumbnail_only);
        assert_eq!((psd.width, psd.height, psd.image.width(), psd.image.height()), (400, 300, 40, 30));

        // 합친 그림이 끊긴 파일도 미리보기가 있으면 그것을 보여 준다
        let mut cut = build(false, RGB, 8, 400, 300, &planes, false, &[], &[(0x040C, thumb)], None);
        cut.truncate(cut.len() - 1000);
        assert!(decode(&cut).unwrap().thumbnail_only);
        // 아무것도 없으면 오류
        let mut cut = build(false, RGB, 8, 400, 300, &planes, false, &[], &[], None);
        cut.truncate(cut.len() - 1000);
        assert!(decode(&cut).is_err());
        assert!(decode(b"8BPS\0\x03 not a real one at all....").is_err());
        assert!(decode(b"").is_err());
    }
}
