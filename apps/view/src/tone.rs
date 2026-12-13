//! 현상한 RAW의 밝기와 색을 카메라 미리보기에 맞춘다.
//!
//! 센서 자료를 그대로 현상하면(화이트밸런스 → 색 행렬 → sRGB 감마) 색은 맞아도 카메라가 만든 JPEG보다
//! 어둡고 밋밋하다. 카메라는 그 위에 자기만의 계조 곡선을 입히기 때문이다. 그 곡선은 기종·설정마다 달라
//! 알 수 없지만, RAW 파일 안에 결과물(미리보기 JPEG)이 들어 있으므로 거꾸로 맞출 수 있다.
//! 현상한 그림과 미리보기의 채널별 밝기 분포가 같아지는 변환표를 만든다(히스토그램 맞춤).
//! 같은 장면을 같은 구도로 담은 두 그림이라 분포가 잘 대응하고, 화면에서 미리보기가 현상한 그림으로
//! 바뀔 때 밝기가 튀지 않는다.
//!
//! 미리보기가 없는 파일은 가장 밝은 1%가 흰색에 닿도록 노출만 올린다.
#![cfg_attr(not(feature = "raw"), allow(dead_code))]

use image::{ImageBuffer, Rgb, RgbImage};

pub type Rgb16 = ImageBuffer<Rgb<u16>, Vec<u16>>;

/// 16비트 값의 위 12비트로 칸을 나눈다
const BINS: usize = 4096;

pub struct Tone {
    /// 채널별 변환표: 입력 칸 → 출력(0~255를 256배 한 값). 칸 사이는 곧게 잇는다
    lut: [Vec<u16>; 3],
}

/// 가장자리(렌즈 보정으로 잘려 나가거나 어두운 곳)를 빼고, 많아야 100만 점쯤만 센다.
fn sample_area(w: u32, h: u32) -> (std::ops::Range<u32>, std::ops::Range<u32>, usize) {
    let (mx, my) = (w / 32, h / 32);
    let step = (((w as u64 * h as u64) as f64 / 1e6).sqrt().ceil() as usize).max(1);
    (mx..w - mx, my..h - my, step)
}

fn histogram16(img: &Rgb16) -> [Vec<u32>; 3] {
    let mut hist = [vec![0u32; BINS], vec![0u32; BINS], vec![0u32; BINS]];
    let (xs, ys, step) = sample_area(img.width(), img.height());
    for y in ys.step_by(step) {
        for x in xs.clone().step_by(step) {
            let p = img.get_pixel(x, y).0;
            for c in 0..3 {
                hist[c][(p[c] >> 4) as usize] += 1;
            }
        }
    }
    hist
}

fn histogram8(img: &RgbImage) -> [Vec<u32>; 3] {
    let mut hist = [vec![0u32; 256], vec![0u32; 256], vec![0u32; 256]];
    let (xs, ys, step) = sample_area(img.width(), img.height());
    for y in ys.step_by(step) {
        for x in xs.clone().step_by(step) {
            let p = img.get_pixel(x, y).0;
            for c in 0..3 {
                hist[c][p[c] as usize] += 1;
            }
        }
    }
    hist
}

/// 한 채널의 변환표: 현상한 그림에서 아래에서 q%째인 밝기를, 기준 그림에서 q%째인 밝기로 보낸다.
fn match_channel(developed: &[u32], reference: &[u32]) -> Vec<u16> {
    let total_d = developed.iter().map(|v| *v as f64).sum::<f64>().max(1.0);
    let total_r = reference.iter().map(|v| *v as f64).sum::<f64>().max(1.0);
    let mut cum_r = [0f64; 257];
    for k in 0..256 {
        cum_r[k + 1] = cum_r[k] + reference[k] as f64 / total_r;
    }
    let mut levels = Vec::with_capacity(BINS);
    let (mut seen, mut k) = (0f64, 0usize);
    for count in developed {
        let q = (seen + *count as f64 * 0.5) / total_d;
        seen += *count as f64;
        while k < 255 && cum_r[k + 1] < q {
            k += 1;
        }
        let span = cum_r[k + 1] - cum_r[k];
        let inside = if span > 0.0 { ((q - cum_r[k]) / span).clamp(0.0, 1.0) } else { 0.5 };
        levels.push((k as f64 - 0.5 + inside).clamp(0.0, 255.0));
    }
    // 점이 적은 칸에서 생기는 잔 계단을 고른다(양옆 8칸 평균. 늘 오르기만 하는 성질은 그대로다)
    const R: usize = 8;
    let mut sums = vec![0f64; BINS + 1];
    for (i, v) in levels.iter().enumerate() {
        sums[i + 1] = sums[i] + v;
    }
    let mut lut: Vec<u16> = (0..BINS)
        .map(|i| {
            let (a, b) = (i.saturating_sub(R), (i + R + 1).min(BINS));
            ((sums[b] - sums[a]) / (b - a) as f64 * 256.0).round() as u16
        })
        .collect();
    lut.push(*lut.last().unwrap());
    lut
}

fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(v: f64) -> f64 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

impl Tone {
    /// `reference`(카메라 미리보기)와 같은 밝기·색 분포가 되게 한다.
    pub fn matching(developed: &Rgb16, reference: &RgbImage) -> Tone {
        let (d, r) = (histogram16(developed), histogram8(reference));
        Tone { lut: [0, 1, 2].map(|c| match_channel(&d[c], &r[c])) }
    }

    /// 기준이 없을 때: 가장 밝은 1%가 흰색 가까이 오도록 노출을 올린다(많아야 4배). 밝은 쪽은 부드럽게 눌러 준다.
    pub fn auto(developed: &Rgb16) -> Tone {
        let hist = histogram16(developed);
        let total: u64 = hist[1].iter().map(|v| *v as u64).sum();
        let mut seen = 0u64;
        let top = hist[1].iter().position(|c| {
            seen += *c as u64;
            seen * 100 >= total * 99
        });
        let top = srgb_to_linear(top.unwrap_or(BINS - 1) as f64 / (BINS - 1) as f64).max(1e-4);
        let gain = (0.9 / top).clamp(1.0, 4.0);
        let lut: Vec<u16> = (0..=BINS)
            .map(|i| {
                let mut v = srgb_to_linear(i.min(BINS - 1) as f64 / (BINS - 1) as f64) * gain;
                // 0.8 위는 1.0에 서서히 다가가게 한다(올린 노출 때문에 하얗게 날아가는 곳을 줄인다)
                if v > 0.8 {
                    v = 0.8 + 0.2 * ((v - 0.8) / 0.2).tanh();
                }
                (linear_to_srgb(v).clamp(0.0, 1.0) * 255.0 * 256.0).round() as u16
            })
            .collect();
        Tone { lut: [lut.clone(), lut.clone(), lut] }
    }

    /// 16비트 그림을 변환표에 따라 8비트로 내린다.
    pub fn apply(&self, img: &Rgb16) -> RgbImage {
        let mut out = Vec::with_capacity(img.as_raw().len());
        for px in img.as_raw().chunks_exact(3) {
            for (v, lut) in px.iter().zip(&self.lut) {
                let v = *v as usize;
                let (i, f) = (v >> 4, (v & 15) as u32);
                let (a, b) = (lut[i] as u32, lut[i + 1] as u32);
                out.push(((a * (16 - f) + b * f + 2048) >> 12) as u8);
            }
        }
        RgbImage::from_raw(img.width(), img.height(), out).expect("같은 크기")
    }
}

/// 파일 속 JPEG 가운데 현상한 그림과 구도가 같은 것(가로세로 비가 같은 것)을 골라 푼다.
///
/// 분포만 볼 것이라 작은 것이 좋다(푸는 시간). 다만 너무 작으면 거칠어서 긴 변 600 이상을 먼저 찾는다.
pub fn reference(data: &[u8], developed: (u32, u32)) -> Option<RgbImage> {
    let aspect = |w: u32, h: u32| w.max(h) as f32 / w.min(h).max(1) as f32;
    let want = aspect(developed.0, developed.1);
    let mut fits: Vec<_> = suite_image::embedded::find_jpegs(data, 120).into_iter().filter(|e| (aspect(e.width, e.height) / want - 1.0).abs() < 0.035).collect();
    fits.sort_by_key(|e| e.pixels());
    let from = fits.iter().position(|e| e.width.max(e.height) >= 600).unwrap_or(fits.len().saturating_sub(1));
    fits.iter().skip(from).find_map(|e| image::load_from_memory_with_format(&data[e.offset..], image::ImageFormat::Jpeg).ok()).map(|img| img.into_rgb8())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 카메라가 입힌 곡선을 모르는 채로, 결과물(미리보기)만 보고 같은 밝기·색을 낸다.
    #[test]
    fn developed_pictures_take_the_look_of_the_camera_preview() {
        // 장면: 부드러운 그러데이션에 색이 섞인 그림(센서를 그대로 현상한 16비트)
        let (w, h) = (480u32, 320u32);
        let scene = Rgb16::from_fn(w, h, |x, y| {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            let r = 0.05 + 0.5 * fx * fx + 0.1 * fy;
            let g = 0.04 + 0.45 * fx * (0.4 + 0.6 * fy);
            let b = 0.03 + 0.4 * (1.0 - fx) * fy + 0.1 * fx;
            Rgb([r, g, b].map(|v| (v.clamp(0.0, 1.0) * 65535.0) as u16))
        });
        // 카메라의 곡선: 채널마다 다른 밝기 올림 + 대비(작게 줄인 미리보기로만 남아 있다)
        let camera = |v: u16, c: usize| -> u8 {
            let v = v as f32 / 65535.0;
            let lifted = v.powf([0.55, 0.6, 0.65][c]);
            let curved = lifted * lifted * (3.0 - 2.0 * lifted) * 0.6 + lifted * 0.4;
            (curved.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
        };
        let preview = RgbImage::from_fn(w / 2, h / 2, |x, y| {
            let p = scene.get_pixel(x * 2, y * 2).0;
            Rgb([camera(p[0], 0), camera(p[1], 1), camera(p[2], 2)])
        });

        let out = Tone::matching(&scene, &preview).apply(&scene);
        let (mut worst, mut sum, mut n) = (0u8, 0u64, 0u64);
        for (x, y, p) in out.enumerate_pixels() {
            // 가장자리는 분포를 셀 때 빼므로 안쪽만 견준다
            if x < w / 16 || x >= w - w / 16 || y < h / 16 || y >= h - h / 16 {
                continue;
            }
            let s = scene.get_pixel(x, y).0;
            for (c, v) in s.iter().enumerate() {
                let d = p.0[c].abs_diff(camera(*v, c));
                worst = worst.max(d);
                sum += d as u64;
                n += 1;
            }
        }
        assert!(worst <= 6 && sum as f64 / n as f64 <= 1.5, "가장 큰 차이 {worst}, 평균 {:.2}", sum as f64 / n as f64);

        // 곡선을 안 입힌 원래 그림은 훨씬 어둡다(맞추지 않으면 화면에서 밝기가 튄다)
        let plain = scene.get_pixel(w / 2, h / 2).0[1] >> 8;
        assert!(out.get_pixel(w / 2, h / 2).0[1] as u16 > plain + 25);
    }

    #[test]
    fn pictures_without_a_preview_are_brightened_until_the_top_reaches_white() {
        // 어둡게 찍힌 그림: 가장 밝은 곳이 선형 0.2쯤
        let dark = Rgb16::from_fn(200, 100, |x, _| {
            let v = linear_to_srgb(0.2 * x as f64 / 199.0);
            Rgb([(v * 65535.0) as u16; 3])
        });
        let out = Tone::auto(&dark).apply(&dark);
        let (lo, mid, hi) = (out.get_pixel(8, 50).0[0], out.get_pixel(100, 50).0[0], out.get_pixel(190, 50).0[0]);
        assert!(lo < mid && mid < hi && hi > 225, "{lo} {mid} {hi}");
        assert!(mid > (dark.get_pixel(100, 50).0[0] >> 8) as u8 + 40, "가운데 밝기도 따라 올라간다");
        // 이미 충분히 밝은 그림은 그대로 둔다
        let bright = Rgb16::from_fn(200, 100, |x, _| Rgb([(x * 327) as u16; 3]));
        let out = Tone::auto(&bright).apply(&bright);
        for x in [10u32, 60, 120] {
            assert!(out.get_pixel(x, 50).0[0].abs_diff((bright.get_pixel(x, 50).0[0] >> 8) as u8) <= 1);
        }
    }

    #[test]
    fn the_preview_with_the_same_framing_is_chosen_as_reference() {
        let jpeg = |w: u32, h: u32, shade: u8| -> Vec<u8> {
            let mut out = std::io::Cursor::new(Vec::new());
            RgbImage::from_pixel(w, h, Rgb([shade; 3])).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
            out.into_inner()
        };
        // 4:3 틀에 넣은 작은 손톱 그림, 3:2 미리보기 둘(작은 것·큰 것), 그 사이에 센서 자료 흉내
        let mut file = vec![0x49u8; 1000];
        file.extend(jpeg(160, 120, 10));
        file.extend(vec![0x11u8; 5000]);
        file.extend(jpeg(1616, 1080, 120));
        file.extend(vec![0x22u8; 5000]);
        file.extend(jpeg(3000, 2000, 200));
        // 세로로 찍은 사진(현상 결과는 세워져 있다)에도 같은 미리보기가 맞는다
        for developed in [(6000, 4000), (4000, 6000)] {
            let r = reference(&file, developed).expect("3:2 미리보기가 있다");
            assert_eq!((r.width(), r.height()), (1616, 1080), "긴 변 600 이상 가운데 가장 작은 것");
            assert!(r.get_pixel(800, 500).0[0].abs_diff(120) < 4);
        }
        // 구도가 다른 것(4:3 손톱 그림)뿐이면 기준으로 삼지 않는다
        assert!(reference(&file, (4000, 4000)).is_none());
        assert_eq!(reference(&file, (4000, 3000)).map(|r| r.width()), Some(160));
    }
}
