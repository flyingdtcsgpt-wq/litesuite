//! 카메라 RAW 파일(소니 ARW, 캐논 CR2·CR3, 니콘 NEF, DNG 등).
//!
//! 두 가지 길이 있다.
//! - **카메라 미리보기**: RAW 파일에는 카메라가 직접 만든 JPEG이 들어 있다. 찾아서 그대로 보여 주면 빠르고,
//!   색도 카메라가 낸 그대로다. 요즘 카메라는 원본 크기 JPEG을 넣지만 작은 것(1616×1080 등)만 넣는 기종도 많다.
//! - **현상**: 센서 자료를 직접 풀어 그림으로 만든다(느리다). 미리보기가 작거나 없을 때만 쓴다.
//!   밝기와 색은 카메라 미리보기에 맞춘다([`crate::tone`]). 렌즈 보정(왜곡·주변 광량)은 하지 않는다.
//!
//! 현상은 `lite-view --raw-helper …`로 띄운 **다른 프로세스**가 한다. 센서 자료 해석은 기종마다 다르고 깨진
//! 파일에서 멈출 수 있는데, 그래도 뷰어가 같이 죽지 않고, 다른 사진으로 넘어가면 그 프로세스만 끝내면 되며,
//! 현상에 쓰는 큰 메모리(2,400만 화소에 수백 MB)가 끝나자마자 통째로 돌아온다.

use anyhow::{bail, Context, Result};
use image::DynamicImage;
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// RAW 파일에서 읽은 정보.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    /// 현상했을 때의 크기(방향 보정 전)
    pub width: u32,
    pub height: u32,
    /// EXIF 방향(1~8). 모르면 1
    pub orientation: u8,
    /// 정보 창에 보일 줄(이름, 값)
    pub rows: Vec<(String, String)>,
}

impl Info {
    /// 방향을 바로잡은 뒤의 크기.
    pub fn upright(&self) -> (u32, u32) {
        if self.orientation >= 5 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// 카메라 미리보기 한 장(방향 보정 전).
pub struct Preview {
    pub image: DynamicImage,
    pub icc: Option<Vec<u8>>,
    /// 미리보기 JPEG 자신이 방향을 적어 두었으면 그 값
    pub orientation: Option<u8>,
    pub exif: Vec<(String, String)>,
    /// 파일 속 가장 큰 미리보기의 크기(방향 보정 전). `image`는 이보다 작은 것일 수 있다
    pub largest: (u32, u32),
}

/// 이보다 작은 것은 미리보기로 치지 않는다(목록용 손톱 그림).
const MIN_PREVIEW_SIDE: u32 = 480;

/// 파일 속 미리보기 JPEG들의 크기(큰 것부터).
pub fn previews(data: &[u8]) -> Vec<suite_image::embedded::Embedded> {
    suite_image::embedded::find_jpegs(data, MIN_PREVIEW_SIDE)
}

/// 미리보기를 푼다. 깨진 것은 건너뛰고 다음 것을 본다.
///
/// `side`(화면의 긴 변)를 주면 그만큼을 채우는 것 가운데 가장 작은 것을 고른다. 원본 크기 JPEG과 화면 크기
/// JPEG을 함께 넣는 기종이 많아서, 넘겨 볼 때는 작은 쪽만 풀면 열 배쯤 빠르다. 없으면 가장 큰 것을 푼다.
pub fn decode_preview(data: &[u8], side: Option<u32>) -> Option<Preview> {
    let all = previews(data);
    let largest = *all.first()?;
    let mut order: Vec<_> = all.iter().copied().take(4).collect();
    if let Some(side) = side {
        // 가장 큰 것과 구도가 같아야 한다(검은 띠를 두른 것, 세워서 넣은 것은 바꿔 쓸 수 없다)
        let shape = |e: &suite_image::embedded::Embedded| e.width as f32 / e.height as f32;
        let enough = |e: &suite_image::embedded::Embedded| e.width.max(e.height) as u64 * 5 >= side as u64 * 4 && (shape(e) / shape(&largest) - 1.0).abs() < 0.02;
        if let Some(smallest) = all.iter().rposition(enough).filter(|i| *i > 0) {
            order.insert(0, all[smallest]);
        }
    }
    order.into_iter().find_map(|e| {
        let jpeg = &data[e.offset..];
        let reader = image::ImageReader::with_format(std::io::Cursor::new(jpeg), image::ImageFormat::Jpeg);
        let mut dec = reader.into_decoder().ok()?;
        let icc = image::ImageDecoder::icc_profile(&mut dec).ok().flatten();
        let image = DynamicImage::from_decoder(dec).ok()?;
        let (mut orientation, mut exif) = jpeg_exif(jpeg);
        if e.offset != largest.offset && (orientation.is_none() || exif.is_empty()) {
            // 방향·촬영 정보를 원본 크기 JPEG에만 적어 두는 기종이 있다(화면 크기 것은 알맹이뿐)
            let (o, rows) = jpeg_exif(&data[largest.offset..]);
            orientation = orientation.or(o);
            if exif.is_empty() {
                exif = rows;
            }
        }
        Some(Preview { image, icc, orientation, exif, largest: (largest.width, largest.height) })
    })
}

fn jpeg_exif(jpeg: &[u8]) -> (Option<u8>, Vec<(String, String)>) {
    let Ok(ex) = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(jpeg)) else { return (None, vec![]) };
    let orientation = ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)).and_then(|v| u8::try_from(v).ok()).filter(|v| (1..=8).contains(v));
    (orientation, crate::loader::exif_rows(&ex))
}

/// 미리보기에 적용할 방향. 미리보기가 스스로 적어 둔 값이 먼저다.
///
/// RAW에 적힌 방향은 센서 기준인데, 세로로 찍은 사진의 미리보기를 이미 세워서 넣는 기종이 있다.
/// 그런 미리보기를 또 돌리지 않도록, 미리보기와 센서의 가로·세로가 같을 때만 돌린다.
pub fn preview_orientation(own: Option<u8>, preview: (u32, u32), info: Option<&Info>) -> u8 {
    if let Some(o) = own {
        return o;
    }
    let Some(info) = info else { return 1 };
    let o = info.orientation;
    if o >= 5 && (preview.0 >= preview.1) != (info.width >= info.height) {
        return 1;
    }
    o
}

pub fn apply_orientation(img: &mut DynamicImage, orientation: u8) {
    if let Some(o) = image::metadata::Orientation::from_exif(orientation) {
        img.apply_orientation(o);
    }
}

/// 미리보기가 원본 크기라고 볼 수 있는가(가장자리를 조금 잘라 낸 정도는 같은 크기로 친다).
pub fn is_full_size(preview: (u32, u32), info: &Info) -> bool {
    let long = |(w, h): (u32, u32)| w.max(h) as u64;
    long(preview) * 100 >= long((info.width, info.height)) * 90
}

/// 옛 캐논 CRW(CIFF) 파일에 적힌 회전을 EXIF 방향값으로 읽는다. CRW가 아니거나 적혀 있지 않으면 None.
///
/// CIFF는 TIFF가 아니라서 EXIF 방향 꼬리표가 없고, 그림 정보 묶음(0x1810)에 회전 각도(0·90·180·270)를 둔다.
#[cfg(any(feature = "raw", test))]
pub fn ciff_orientation(data: &[u8]) -> Option<u8> {
    let u16le = |at: usize| data.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32le = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    if data.get(..2)? != b"II" || data.get(6..14)? != b"HEAPCCDR" {
        return None;
    }
    // (묶음의 시작, 끝). 묶음의 마지막 4바이트가 목록의 위치다
    let mut heaps = vec![(u32le(2)?, data.len(), 0u8)];
    while let Some((start, end, depth)) = heaps.pop() {
        let Some(dir) = end.checked_sub(4).and_then(u32le).and_then(|off| start.checked_add(off)) else { continue };
        let Some(count) = u16le(dir) else { continue };
        for i in 0..count.min(512) {
            let entry = dir + 2 + i * 10;
            let (Some(tag), Some(size), Some(offset)) = (u16le(entry), u32le(entry + 2), u32le(entry + 6)) else { break };
            // 위 두 비트가 0이 아니면 값이 목록 안에 들어 있는 작은 항목이다
            if tag & 0xc000 != 0 {
                continue;
            }
            let Some(at) = start.checked_add(offset).filter(|at| at.checked_add(size).is_some_and(|e| e <= end)) else { continue };
            if tag == 0x1810 && size >= 16 {
                let degrees = i32::from_le_bytes(data[at + 12..at + 16].try_into().ok()?);
                return Some(match degrees.rem_euclid(360) {
                    90 => 6,
                    180 => 3,
                    270 => 8,
                    _ => 1,
                });
            }
            if matches!(tag & 0x3800, 0x2800 | 0x3000) && depth < 8 {
                heaps.push((at, at + size, depth + 1));
            }
        }
    }
    None
}

/// 남은 메모리로 현상할 수 있는지 본다. 모자라면 시작하지 않는다(PC 전체가 느려지는 것보다 미리보기가 낫다).
/// 현상은 잠깐이지만 화소당 30바이트쯤을 쓴다(잰 값: 2,400만 화소 750MB, 3,600만 화소 1.1GB).
#[cfg(any(feature = "raw", test))]
pub fn check_memory(pixels: u64, free: u64) -> Result<()> {
    let need = pixels * 30;
    if need > free {
        bail!("메모리가 모자랍니다(현상에 약 {}MB가 필요한데 남은 메모리는 {}MB)", need >> 20, free >> 20);
    }
    Ok(())
}

// ───────────────────────── 현상 프로세스와 주고받기 ─────────────────────────

const MAGIC: &str = "LVRAW1";
/// 정보만 읽는 데 주는 시간
const INFO_TIMEOUT: Duration = Duration::from_secs(8);
/// 현상에 주는 시간(1억 화소 파일도 이 안에 끝난다)
const DEVELOP_TIMEOUT: Duration = Duration::from_secs(180);

/// 띄워 둔 현상 프로세스. 답을 읽는 스레드가 딸려 있다.
pub struct Pending {
    child: std::process::Child,
    reader: Option<std::thread::JoinHandle<Result<Answer>>>,
    started: Instant,
    limit: Duration,
}

pub struct Answer {
    pub info: Info,
    /// 현상한 그림(방향까지 바로잡은 RGB)
    pub image: Option<image::RgbImage>,
}

impl Pending {
    /// 답이 올 때까지 기다린다. `gone`이 true가 되거나 시간이 다 되면 프로세스를 끝낸다.
    pub fn wait(mut self, gone: &dyn Fn() -> bool) -> Result<Answer> {
        let reader = self.reader.take().context("이미 끝난 작업입니다")?;
        while !reader.is_finished() {
            if gone() {
                let _ = self.child.kill();
                let _ = reader.join();
                return Err(suite_archive::Cancelled.into());
            }
            if self.started.elapsed() > self.limit {
                let _ = self.child.kill();
                let _ = reader.join();
                bail!("RAW 파일을 읽는 데 너무 오래 걸려 그만두었습니다");
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let answer = reader.join().map_err(|_| anyhow::anyhow!("RAW 파일을 읽다가 멈췄습니다"))?;
        let _ = self.child.wait();
        answer
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // 답을 다 받았으면 이미 끝난 프로세스다. 버려진 작업이면 여기서 끝낸다
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 현상 프로세스를 띄운다. `max_side`가 None이면 정보만 묻는다.
pub fn ask(path: &Path, max_side: Option<u32>) -> Result<Pending> {
    let mut cmd = std::process::Command::new(helper_exe()?);
    cmd.arg("--raw-helper").arg(match max_side {
        Some(side) => format!("develop:{side}"),
        None => "info".to_string(),
    });
    cmd.arg(path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().context("RAW 현상 프로세스를 띄우지 못했습니다")?;
    let out = child.stdout.take().context("RAW 현상 프로세스와 연결하지 못했습니다")?;
    let reader = std::thread::spawn(move || read_answer(std::io::BufReader::new(out)));
    let limit = if max_side.is_some() { DEVELOP_TIMEOUT } else { INFO_TIMEOUT };
    Ok(Pending { child, reader: Some(reader), started: Instant::now(), limit })
}

/// 현상을 맡길 실행 파일: 자기 자신.
fn helper_exe() -> Result<std::path::PathBuf> {
    // 시험에서는 시험 실행 파일이 아니라 진짜 lite-view를 띄워야 한다
    #[cfg(test)]
    if let Some(exe) = std::env::var_os("LITE_VIEW_EXE") {
        return Ok(exe.into());
    }
    std::env::current_exe().context("실행 파일 위치를 알 수 없습니다")
}

fn read_answer(mut r: impl BufRead) -> Result<Answer> {
    let mut line = String::new();
    let mut next = |line: &mut String| -> Result<bool> {
        line.clear();
        Ok(r.read_line(line)? > 0)
    };
    if !next(&mut line)? || line.trim_end() != MAGIC {
        bail!("RAW 파일을 읽다가 멈췄습니다");
    }
    let mut info = Info { orientation: 1, ..Default::default() };
    let mut pixels = None;
    while next(&mut line)? {
        let l = line.trim_end_matches(['\n', '\r']);
        let mut parts = l.split('\t');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("error"), Some(why), _) => bail!("{why}"),
            (Some("width"), Some(v), _) => info.width = v.parse()?,
            (Some("height"), Some(v), _) => info.height = v.parse()?,
            (Some("orientation"), Some(v), _) => info.orientation = v.parse::<u8>()?.clamp(1, 8),
            (Some("row"), Some(k), Some(v)) => info.rows.push((k.to_string(), v.to_string())),
            (Some("pixels"), Some(w), Some(h)) => {
                pixels = Some((w.parse::<u32>()?, h.parse::<u32>()?));
                break;
            }
            (Some("end"), _, _) => break,
            _ => {}
        }
    }
    if info.width == 0 || info.height == 0 {
        bail!("RAW 파일을 읽다가 멈췄습니다");
    }
    let image = match pixels {
        Some((w, h)) => {
            let mut buf = vec![0u8; w as usize * h as usize * 3];
            r.read_exact(&mut buf).context("RAW 현상이 중간에 끊겼습니다")?;
            Some(image::RgbImage::from_raw(w, h, buf).context("RAW 현상 결과가 올바르지 않습니다")?)
        }
        None => None,
    };
    Ok(Answer { info, image })
}

/// `lite-view --raw-helper <info|develop:긴변> <파일>`: 결과를 표준 출력으로 내보낸다.
pub fn helper_main(mode: &str, path: &Path) -> ! {
    let out = std::io::stdout();
    let mut out = std::io::BufWriter::new(out.lock());
    let _ = writeln!(out, "{MAGIC}");
    let side = mode.strip_prefix("develop:").and_then(|s| s.parse::<u32>().ok());
    let code = match helper_run(path, side, &mut out) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(out, "error\t{}", format!("{e:#}").replace(['\n', '\t'], " "));
            1
        }
    };
    let _ = out.flush();
    std::process::exit(code)
}

fn helper_run(path: &Path, side: Option<u32>, out: &mut impl Write) -> Result<()> {
    let write_info = |out: &mut dyn Write, info: &Info| -> Result<()> {
        writeln!(out, "width\t{}\nheight\t{}\norientation\t{}", info.width, info.height, info.orientation)?;
        for (k, v) in &info.rows {
            writeln!(out, "row\t{k}\t{}", v.replace(['\n', '\t'], " "))?;
        }
        Ok(())
    };
    match side {
        None => {
            write_info(out, &engine::info(path)?)?;
            writeln!(out, "end")?;
        }
        Some(side) => {
            let (info, img) = engine::develop(path, side)?;
            write_info(out, &info)?;
            writeln!(out, "pixels\t{}\t{}", img.width(), img.height())?;
            out.write_all(img.as_raw())?;
        }
    }
    Ok(())
}

/// 센서 자료 해석(현상 프로세스 안에서만 돈다).
#[cfg(feature = "raw")]
pub mod engine {
    use super::Info;
    use crate::tone::Tone;
    use anyhow::{anyhow, Context, Result};
    use image::DynamicImage;
    use rawler::decoders::RawDecodeParams;
    use rawler::imgop::develop::RawDevelop;
    use rawler::rawsource::RawSource;
    use std::path::Path;

    fn err(e: rawler::RawlerError) -> anyhow::Error {
        anyhow!("{e}")
    }

    fn describe(raw: &rawler::RawImage, md: &rawler::decoders::RawMetadata) -> Info {
        let (w, h) = raw.crop_area.or(raw.active_area).map(|r| (r.d.w, r.d.h)).unwrap_or((raw.width, raw.height));
        let ex = &md.exif;
        let orientation = ex.orientation.filter(|o| (1..=8).contains(o)).unwrap_or_else(|| raw.orientation.to_u16()).clamp(1, 8) as u8;
        let mut rows: Vec<(String, String)> = vec![];
        let mut add = |k: &str, v: Option<String>| {
            if let Some(v) = v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
                rows.push((k.to_string(), v));
            }
        };
        add("제조사", Some(md.make.clone()));
        add("모델", Some(md.model.clone()));
        add("렌즈", md.lens.as_ref().map(|l| l.lens_name.clone()).or_else(|| ex.lens_model.clone()));
        add("촬영 일시", ex.date_time_original.clone().or_else(|| ex.create_date.clone()));
        add("노출 시간", ex.exposure_time.filter(|r| r.d != 0 && r.n != 0).map(|r| {
            if r.n < r.d {
                format!("1/{:.0}초", r.d as f64 / r.n as f64)
            } else {
                format!("{}초", trim(r.n as f64 / r.d as f64))
            }
        }));
        add("조리개", ex.fnumber.filter(|r| r.d != 0 && r.n != 0).map(|r| format!("f/{}", trim(r.n as f64 / r.d as f64))));
        add("ISO", ex.iso_speed.or(ex.iso_speed_ratings.map(u32::from)).filter(|v| *v > 0).map(|v| v.to_string()));
        add("초점 거리", ex.focal_length.filter(|r| r.d != 0 && r.n != 0).map(|r| format!("{} mm", trim(r.n as f64 / r.d as f64))));
        Info { width: w as u32, height: h as u32, orientation, rows }
    }

    /// 소수 첫째 자리까지, 끝의 .0은 뗀다.
    fn trim(v: f64) -> String {
        let s = format!("{v:.1}");
        s.strip_suffix(".0").map(String::from).unwrap_or(s)
    }

    /// 센서 자료는 풀지 않고 크기·방향·촬영 정보만 읽는다.
    pub fn info(path: &Path) -> Result<Info> {
        let src = RawSource::new(path).with_context(|| format!("읽기 실패: {}", path.display()))?;
        let decoder = rawler::get_decoder(&src).map_err(err)?;
        let params = RawDecodeParams::default();
        let raw = decoder.raw_image(&src, &params, true).map_err(err)?;
        let md = decoder.raw_metadata(&src, &params).map_err(err)?;
        let mut info = describe(&raw, &md);
        info.orientation = super::ciff_orientation(src.buf()).unwrap_or(info.orientation);
        Ok(info)
    }

    /// 센서 자료를 풀어 sRGB 그림으로 만든다(방향 보정, 긴 변 `max_side` 이하로, 밝기·색은 카메라 미리보기에 맞춰).
    pub fn develop(path: &Path, max_side: u32) -> Result<(Info, image::RgbImage)> {
        let src = RawSource::new(path).with_context(|| format!("읽기 실패: {}", path.display()))?;
        let decoder = rawler::get_decoder(&src).map_err(err)?;
        let params = RawDecodeParams::default();
        let raw = decoder.raw_image(&src, &params, false).map_err(err)?;
        let md = decoder.raw_metadata(&src, &params).map_err(err)?;
        let mut info = describe(&raw, &md);
        info.orientation = super::ciff_orientation(src.buf()).unwrap_or(info.orientation);
        super::check_memory(raw.width as u64 * raw.height as u64, suite_core::sys::available_memory())?;
        let developed = RawDevelop::default().develop_intermediate(&raw).map_err(err)?;
        drop(raw);
        let img = developed.to_dynamic_image().context("현상 결과를 그림으로 바꾸지 못했습니다")?;
        (info.width, info.height) = (img.width(), img.height());
        let (w, h) = suite_image::fit_within(img.width(), img.height(), max_side, max_side);
        // 16비트 그대로 줄인 다음 8비트로 내린다(계단이 덜 생긴다)
        let img = suite_image::resize(img, w, h)?.into_rgb16();
        let tone = match crate::tone::reference(src.buf(), (w, h)) {
            Some(reference) => Tone::matching(&img, &reference),
            None => Tone::auto(&img),
        };
        let mut img = DynamicImage::ImageRgb8(tone.apply(&img));
        super::apply_orientation(&mut img, info.orientation);
        Ok((info, img.into_rgb8()))
    }
}

#[cfg(not(feature = "raw"))]
pub mod engine {
    use super::Info;
    use anyhow::{bail, Result};
    use std::path::Path;

    pub fn info(_: &Path) -> Result<Info> {
        bail!("RAW 현상 기능 없이 만든 프로그램입니다")
    }

    pub fn develop(_: &Path, _: u32) -> Result<(Info, image::RgbImage)> {
        bail!("RAW 현상 기능 없이 만든 프로그램입니다")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_back_exactly() {
        let mut wire = Vec::new();
        writeln!(wire, "{MAGIC}\nwidth\t3\nheight\t2\norientation\t6\nrow\t모델\tILCE-7M3\nrow\tISO\t100\npixels\t2\t1").unwrap();
        wire.extend([1, 2, 3, 4, 5, 6]);
        let a = read_answer(&wire[..]).unwrap();
        assert_eq!(a.info, Info { width: 3, height: 2, orientation: 6, rows: vec![("모델".into(), "ILCE-7M3".into()), ("ISO".into(), "100".into())] });
        assert_eq!(a.info.upright(), (2, 3));
        assert_eq!(a.image.unwrap().as_raw(), &[1, 2, 3, 4, 5, 6]);

        let info_only = format!("{MAGIC}\nwidth\t6000\nheight\t4000\norientation\t1\nend\n");
        let a = read_answer(info_only.as_bytes()).unwrap();
        assert!(a.image.is_none() && a.info.upright() == (6000, 4000));

        // 프로세스가 죽었거나(빈 답), 오류를 알렸거나, 그림이 중간에 끊긴 경우
        assert!(read_answer(&b""[..]).is_err());
        assert!(read_answer(format!("{MAGIC}\n").as_bytes()).is_err());
        let failed = format!("{MAGIC}\nerror\t지원하지 않는 카메라입니다\n");
        assert_eq!(read_answer(failed.as_bytes()).err().unwrap().to_string(), "지원하지 않는 카메라입니다");
        let cut = format!("{MAGIC}\nwidth\t3\nheight\t2\npixels\t3\t2\nabc");
        assert!(read_answer(cut.as_bytes()).is_err());
    }

    #[test]
    fn previews_that_are_already_upright_are_not_turned_again() {
        let info = Info { width: 3008, height: 2000, orientation: 8, rows: vec![] };
        // 센서와 같은 가로 방향 미리보기: RAW에 적힌 대로 돌린다
        assert_eq!(preview_orientation(None, (1616, 1080), Some(&info)), 8);
        // 카메라가 이미 세워서 넣은 미리보기
        assert_eq!(preview_orientation(None, (2000, 3008), Some(&info)), 1);
        // 미리보기가 스스로 적어 둔 값이 먼저
        assert_eq!(preview_orientation(Some(6), (1616, 1080), Some(&info)), 6);
        assert_eq!(preview_orientation(None, (1616, 1080), None), 1);
        let upside_down = Info { orientation: 3, ..info.clone() };
        assert_eq!(preview_orientation(None, (1616, 1080), Some(&upside_down)), 3);

        assert!(is_full_size((5184, 3456), &Info { width: 5202, height: 3465, ..Default::default() }));
        assert!(!is_full_size((1616, 1080), &Info { width: 6000, height: 4000, ..Default::default() }));
        // 세워서 넣은 미리보기도 긴 변끼리 견준다
        assert!(is_full_size((2000, 3008), &info));
    }

    /// 넘겨 볼 때는 화면을 채우는 가장 작은 미리보기만 푼다. 확대용으로는 가장 큰 것을 푼다.
    #[test]
    fn the_smallest_preview_that_fills_the_screen_is_shown_first() {
        let jpeg = |w: u32, h: u32, shade: u8| -> Vec<u8> {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::from_pixel(w, h, image::Rgb([shade; 3])).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
            out.into_inner()
        };
        // 방향(6 = 시계 방향 90°)이 적힌 EXIF를 JPEG 머리 바로 뒤에 끼운다
        let with_orientation = |jpeg: Vec<u8>| -> Vec<u8> {
            let mut tiff = b"II*\0\x08\0\0\0\x01\0".to_vec();
            tiff.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
            let mut out = jpeg[..2].to_vec();
            out.extend([0xFF, 0xE1]);
            out.extend(((tiff.len() + 8) as u16).to_be_bytes());
            out.extend(b"Exif\0\0");
            out.extend(tiff);
            out.extend(&jpeg[2..]);
            out
        };
        // 4:3 틀에 검은 띠를 둘러 넣은 것, 화면 크기(3:2), 원본 크기(3:2, 방향은 여기에만 적혀 있다)가 든 파일
        let mut file = b"II*\0 raw header".to_vec();
        for (w, h, shade) in [(1600, 1200, 30), (1620, 1080, 120)] {
            file.extend(jpeg(w, h, shade));
            file.extend(vec![0x5au8; 3000]);
        }
        file.extend(with_orientation(jpeg(3000, 2000, 200)));
        let size = |p: &Preview| (p.image.width(), p.image.height());
        let shown = decode_preview(&file, Some(1920)).unwrap();
        assert_eq!((size(&shown), shown.largest), ((1620, 1080), (3000, 2000)));
        assert_eq!(shown.orientation, Some(6), "작은 미리보기에 방향이 없으면 큰 것에 적힌 방향을 따른다");
        assert_eq!(decode_preview(&file, None).unwrap().orientation, Some(6));
        // 화면이 더 크면(4K) 작은 것으로는 모자라니 큰 것을 쓴다
        assert_eq!(size(&decode_preview(&file, Some(3840)).unwrap()), (3000, 2000));
        assert_eq!(size(&decode_preview(&file, None).unwrap()), (3000, 2000));
        assert!(decode_preview(b"no pictures in here", Some(1920)).is_none());
    }

    #[test]
    fn developing_is_refused_when_memory_is_short() {
        // 2,400만 화소는 720MB쯤 든다
        assert!(check_memory(24_000_000, 2 << 30).is_ok());
        let e = check_memory(24_000_000, 512 << 20).unwrap_err().to_string();
        assert!(e.contains("686MB") && e.contains("512MB"), "{e}");
    }

    #[test]
    fn rotation_of_old_canon_crw_files_is_read() {
        // 머리말(26바이트) + 그림 속성 묶음(0x300a) 하나, 그 안에 그림 정보(0x1810) 하나
        let ciff = |degrees: i32| -> Vec<u8> {
            let mut image_info = vec![0u8; 28];
            image_info[12..16].copy_from_slice(&degrees.to_le_bytes());
            // 안쪽 묶음: [값][목록: 개수, (꼬리표, 크기, 위치)][목록 위치]
            let mut inner = image_info.clone();
            let dir = inner.len() as u32;
            inner.extend(1u16.to_le_bytes());
            inner.extend(0x1810u16.to_le_bytes());
            inner.extend(28u32.to_le_bytes());
            inner.extend(0u32.to_le_bytes());
            inner.extend(dir.to_le_bytes());
            let mut file = b"II".to_vec();
            file.extend(26u32.to_le_bytes());
            file.extend(b"HEAPCCDR");
            file.extend([0u8; 12]);
            let mut outer = inner.clone();
            let dir = outer.len() as u32;
            outer.extend(1u16.to_le_bytes());
            outer.extend(0x300au16.to_le_bytes());
            outer.extend((inner.len() as u32).to_le_bytes());
            outer.extend(0u32.to_le_bytes());
            outer.extend(dir.to_le_bytes());
            file.extend(outer);
            file
        };
        assert_eq!(ciff_orientation(&ciff(0)), Some(1));
        assert_eq!(ciff_orientation(&ciff(90)), Some(6));
        assert_eq!(ciff_orientation(&ciff(180)), Some(3));
        assert_eq!(ciff_orientation(&ciff(270)), Some(8));
        assert_eq!(ciff_orientation(b"II*\0 this is a TIFF based raw file"), None);
        let mut cut = ciff(90);
        cut.truncate(40);
        assert_eq!(ciff_orientation(&cut), None);
    }
}
