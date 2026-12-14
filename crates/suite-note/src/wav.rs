//! 녹음 파일(WAV) 읽고 쓰기와 표본율 바꾸기.
//!
//! 녹음은 언제나 16kHz·모노·16비트 PCM으로 쓴다. 말소리에 넉넉하고 받아쓰기 모델이 쓰는 표본율이며,
//! 어느 프로그램에서나 열린다(1분에 1.9MB). 읽을 때는 다른 프로그램이 만든 WAV(8·16·24·32비트 정수,
//! 32·64비트 실수, 여러 채널)도 받아 모노로 섞는다.

use anyhow::{bail, ensure, Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// 녹음 파일의 표본율.
pub const RATE: u32 = 16_000;

/// 16비트 모노 WAV의 머리(44바이트).
fn header(rate: u32, frames: u64) -> [u8; 44] {
    let data = (frames * 2).min(u32::MAX as u64 - 36) as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&1u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

/// 표본들을 16비트 모노 WAV 파일 내용으로 만든다(받아쓰기 서버로 보낼 조각).
pub fn encode(rate: u32, samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(&header(rate, samples.len() as u64));
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// -1..1 실수 표본을 16비트로.
pub fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

// ───────────────────────── 쓰기 ─────────────────────────

/// 녹음을 받아 적는 곳. 받는 대로 파일에 이어 쓴다.
pub struct Writer {
    file: File,
    /// 아직 파일에 쓰지 않은 것
    pending: Vec<u8>,
    frames: u64,
    rate: u32,
}

impl Writer {
    pub fn create(path: &Path, rate: u32) -> Result<Writer> {
        let mut file = File::create(path).with_context(|| format!("녹음 파일을 만들지 못했습니다: {}", path.display()))?;
        file.write_all(&header(rate, 0))?;
        Ok(Writer { file, pending: Vec::new(), frames: 0, rate })
    }

    pub fn write(&mut self, samples: &[i16]) -> Result<()> {
        for s in samples {
            self.pending.extend_from_slice(&s.to_le_bytes());
        }
        self.frames += samples.len() as u64;
        if self.pending.len() >= 64 * 1024 {
            self.file.write_all(&self.pending)?;
            self.pending.clear();
        }
        Ok(())
    }

    /// 지금까지 받은 것을 파일에 쓰고 머리에 적힌 길이를 맞춘다.
    /// 녹음하는 동안 가끔 불러 두면, 프로그램이 갑자기 꺼져도 그때까지는 온전한 파일로 남는다.
    pub fn sync(&mut self) -> Result<()> {
        self.file.write_all(&self.pending)?;
        self.pending.clear();
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header(self.rate, self.frames))?;
        self.file.seek(SeekFrom::End(0))?;
        self.file.flush()?;
        Ok(())
    }

    /// 지금까지 받은 표본 수.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// 마무리한다. 받은 표본 수를 돌려준다.
    pub fn finish(mut self) -> Result<u64> {
        self.sync()?;
        let _ = self.file.sync_all();
        Ok(self.frames)
    }
}

// ───────────────────────── 읽기 ─────────────────────────

/// WAV 파일에 든 소리의 꼴.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    pub rate: u32,
    pub channels: u16,
    /// 표본 하나의 비트 수
    pub bits: u16,
    /// 실수 표본인가
    pub float: bool,
    /// 프레임(모든 채널의 표본 한 묶음) 수
    pub frames: u64,
    /// 소리 자료가 시작하는 파일 위치
    data_start: u64,
}

impl Spec {
    pub fn secs(&self) -> f64 {
        self.frames as f64 / self.rate.max(1) as f64
    }

    fn frame_bytes(&self) -> usize {
        self.channels as usize * (self.bits as usize / 8)
    }
}

/// WAV 파일을 필요한 곳부터 조금씩 읽는다(긴 녹음을 통째로 메모리에 올리지 않는다).
pub struct Reader {
    file: File,
    spec: Spec,
}

impl Reader {
    pub fn open(path: &Path) -> Result<Reader> {
        let mut file = File::open(path).with_context(|| format!("열기 실패: {}", path.display()))?;
        let len = file.metadata()?.len();
        let spec = read_spec(&mut file, len)?;
        Ok(Reader { file, spec })
    }

    pub fn spec(&self) -> Spec {
        self.spec
    }

    /// `from`번째 프레임부터 `count`개를 모노(-1..1)로 읽는다. 파일 끝에 닿으면 있는 만큼만 돌려준다.
    pub fn read(&mut self, from: u64, count: usize) -> Result<Vec<f32>> {
        let spec = self.spec;
        let count = (spec.frames.saturating_sub(from)).min(count as u64) as usize;
        if count == 0 {
            return Ok(vec![]);
        }
        let size = spec.frame_bytes();
        let mut raw = vec![0u8; count * size];
        self.file.seek(SeekFrom::Start(spec.data_start + from * size as u64))?;
        self.file.read_exact(&mut raw)?;
        let width = spec.bits as usize / 8;
        let channels = spec.channels as usize;
        let mut out = Vec::with_capacity(count);
        for frame in raw.chunks_exact(size) {
            let sum: f32 = frame.chunks_exact(width).map(|b| sample(b, spec.float)).sum();
            out.push(sum / channels as f32);
        }
        Ok(out)
    }
}

/// 표본 하나(작은 끝 바이트 순서)를 -1..1로.
fn sample(b: &[u8], float: bool) -> f32 {
    match (b.len(), float) {
        (1, false) => (b[0] as f32 - 128.0) / 128.0,
        (2, false) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        (3, false) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        (4, false) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (4, true) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (8, true) => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        _ => 0.0,
    }
}

/// 머리를 읽어 소리의 꼴과 자료 위치를 알아낸다.
fn read_spec(file: &mut File, len: u64) -> Result<Spec> {
    let mut head = [0u8; 12];
    file.read_exact(&mut head).context("WAV 파일이 아닙니다")?;
    ensure!(&head[0..4] == b"RIFF" && &head[8..12] == b"WAVE", "WAV 파일이 아닙니다");
    let mut format: Option<(u16, u16, u32, u16)> = None;
    let mut at = 12u64;
    loop {
        let mut chunk = [0u8; 8];
        file.seek(SeekFrom::Start(at))?;
        if file.read_exact(&mut chunk).is_err() {
            bail!("WAV 파일에 소리 자료가 없습니다");
        }
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
        let body = at + 8;
        match &chunk[0..4] {
            b"fmt " => {
                let mut f = [0u8; 40];
                let n = size.min(40) as usize;
                file.read_exact(&mut f[..n])?;
                ensure!(n >= 16, "WAV 파일의 형식 정보가 짧습니다");
                let u16_at = |i: usize| u16::from_le_bytes([f[i], f[i + 1]]);
                let mut tag = u16_at(0);
                // 확장 형식: 실제 형식 번호는 뒤쪽 식별자의 앞 두 바이트에 있다
                if tag == 0xFFFE && n >= 26 {
                    tag = u16_at(24);
                }
                format = Some((tag, u16_at(2), u32::from_le_bytes([f[4], f[5], f[6], f[7]]), u16_at(14)));
            }
            b"data" => {
                let (tag, channels, rate, bits) = format.context("WAV 파일에 형식 정보가 없습니다")?;
                let float = match (tag, bits) {
                    (1, 8 | 16 | 24 | 32) => false,
                    (3, 32 | 64) => true,
                    _ => bail!("이 WAV 형식은 메모 안에서 들려주지 못합니다(압축된 소리이거나 드문 비트 수)"),
                };
                ensure!(channels >= 1 && rate >= 1000, "WAV 파일의 형식 정보가 이상합니다");
                // 길이가 적혀 있지 않거나(녹음하다 꺼진 파일) 파일보다 길면 파일 끝까지로 본다
                let rest = len.saturating_sub(body);
                let bytes = if size == 0 || size > rest { rest } else { size };
                let frame = channels as u64 * (bits as u64 / 8);
                return Ok(Spec { rate, channels, bits, float, frames: bytes / frame, data_start: body });
            }
            _ => {}
        }
        // 조각은 짝수 바이트로 맞춰져 있다
        at = body + size + (size & 1);
    }
}

/// 녹음 길이(초). 읽지 못하는 파일이면 None.
pub fn duration(path: &Path) -> Option<f64> {
    Some(Reader::open(path).ok()?.spec().secs())
}

// ───────────────────────── 표본율 바꾸기 ─────────────────────────

/// 커널이 한쪽으로 지나는 영점의 수(클수록 깨끗하고 느리다).
const ZEROS: usize = 16;
/// 커널 표의 촘촘함(영점 사이를 나눈 수).
const FINE: usize = 64;

/// 띠를 제한해 표본율을 바꾼다(창을 씌운 sinc 보간). 조각조각 넣어도 이어서 계산한다.
pub struct Resampler {
    /// 출력 표본 하나마다 입력에서 나아가는 양
    step: f64,
    /// 통과시키는 띠(입력 표본율의 절반에 대한 비율)
    band: f64,
    /// 커널의 한쪽 너비(입력 표본 수)
    half: usize,
    /// 아직 쓸 입력. 앞쪽 `half`개는 지난 것이다
    buf: Vec<f32>,
    /// 다음 출력이 놓일 입력 위치(`buf` 기준)
    pos: f64,
    table: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Resampler {
        let (from, to) = (from.max(1) as f64, to.max(1) as f64);
        // 낮추는 쪽에서는 새 표본율의 절반 위를 걸러야 접혀 들어오지 않는다
        let band = (to / from).min(1.0) * 0.92;
        let half = (ZEROS as f64 / band).ceil() as usize;
        let table = (0..=ZEROS * FINE + 1)
            .map(|i| {
                let u = i as f64 / FINE as f64;
                let sinc = if i == 0 { 1.0 } else { (std::f64::consts::PI * u).sin() / (std::f64::consts::PI * u) };
                let t = (u / ZEROS as f64).min(1.0);
                // 블랙먼 창
                let window = 0.42 + 0.5 * (std::f64::consts::PI * t).cos() + 0.08 * (2.0 * std::f64::consts::PI * t).cos();
                (sinc * window) as f32
            })
            .collect();
        Resampler { step: from / to, band, half, buf: vec![0.0; half], pos: half as f64, table }
    }

    /// 입력을 넣고, 그만큼 만들어진 출력을 `out`에 붙인다.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.step == 1.0 {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        let half = self.half as isize;
        let reach = (ZEROS * FINE) as f32;
        let scale = (self.band * FINE as f64) as f32;
        while (self.pos as usize) + self.half < self.buf.len() {
            let center = self.pos.floor() as isize;
            let frac = (self.pos - center as f64) as f32;
            let (mut sum, mut weight) = (0.0f32, 0.0f32);
            for k in (center - half + 1)..=(center + half) {
                // 커널 표에서의 자리
                let at = ((k - center) as f32 - frac).abs() * scale;
                if at >= reach {
                    continue;
                }
                let i = at as usize;
                let w = self.table[i] + (self.table[i + 1] - self.table[i]) * (at - i as f32);
                sum += self.buf[k as usize] * w;
                weight += w;
            }
            out.push(if weight.abs() > 1e-6 { sum / weight } else { 0.0 });
            self.pos += self.step;
        }
        // 더는 쓰지 않는 앞부분을 버린다
        let keep_from = (self.pos.floor() as usize).saturating_sub(self.half);
        if keep_from > 0 {
            self.buf.drain(..keep_from);
            self.pos -= keep_from as f64;
        }
    }

    /// 입력이 끝났다: 남아 있던 끝부분을 내보낸다.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.step != 1.0 {
            let tail = vec![0.0; self.half];
            self.push(&tail, out);
        }
    }
}

/// 소리 전체의 표본율을 한 번에 바꾼다.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    let mut r = Resampler::new(from, to);
    let mut out = Vec::with_capacity((input.len() as f64 * to as f64 / from.max(1) as f64) as usize + 16);
    r.push(input, &mut out);
    r.finish(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("suite-note-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn tone(rate: u32, hz: f64, secs: f64) -> Vec<f32> {
        (0..(rate as f64 * secs) as usize).map(|i| (i as f64 * hz * std::f64::consts::TAU / rate as f64).sin() as f32 * 0.5).collect()
    }

    /// 한 주파수의 세기(그 주파수와의 상관).
    fn power(samples: &[f32], rate: u32, hz: f64) -> f64 {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, s) in samples.iter().enumerate() {
            let a = i as f64 * hz * std::f64::consts::TAU / rate as f64;
            re += *s as f64 * a.cos();
            im += *s as f64 * a.sin();
        }
        (re * re + im * im).sqrt() * 2.0 / samples.len() as f64
    }

    #[test]
    fn a_recording_is_written_and_read_back() {
        let path = temp("녹음.wav");
        let samples: Vec<i16> = (0..RATE as usize * 2).map(|i| ((i % 200) as i16 - 100) * 300).collect();
        let mut w = Writer::create(&path, RATE).unwrap();
        for part in samples.chunks(3000) {
            w.write(part).unwrap();
        }
        assert_eq!(w.frames(), samples.len() as u64);
        assert_eq!(w.finish().unwrap(), samples.len() as u64);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 44 + samples.len() as u64 * 2);
        assert_eq!(std::fs::read(&path).unwrap(), encode(RATE, &samples), "파일과 메모리에서 만든 것이 같다");

        let mut r = Reader::open(&path).unwrap();
        let spec = r.spec();
        assert_eq!((spec.rate, spec.channels, spec.bits, spec.float, spec.frames), (RATE, 1, 16, false, samples.len() as u64));
        assert_eq!(spec.secs(), 2.0);
        assert_eq!(duration(&path), Some(2.0));
        let part = r.read(16_000, 4).unwrap();
        assert_eq!(part, samples[16_000..16_004].iter().map(|s| *s as f32 / 32768.0).collect::<Vec<_>>());
        assert_eq!(r.read(samples.len() as u64 - 2, 100).unwrap().len(), 2, "끝에서는 있는 만큼만");
        assert!(r.read(samples.len() as u64 + 5, 100).unwrap().is_empty());
        assert_eq!(to_i16(2.0), 32767);
        assert_eq!(to_i16(-0.5), -16384);
    }

    #[test]
    fn a_recording_that_was_cut_off_is_still_readable() {
        // 녹음하다 꺼진 파일: 머리에는 길이 0이 적혀 있고 자료는 그 뒤에 있다
        let path = temp("끊긴.wav");
        let mut w = Writer::create(&path, RATE).unwrap();
        w.write(&[1000; 40_000]).unwrap();
        w.sync().unwrap();
        w.write(&[2000; 40_000]).unwrap();
        // 마무리하지 않고 닫힌 것처럼: 뒤쪽 일부는 파일에 닿지 않았을 수 있다
        let written = std::fs::metadata(&path).unwrap().len();
        drop(w);
        let spec = Reader::open(&path).unwrap().spec();
        assert_eq!(spec.frames, 40_000, "마지막으로 맞춰 둔 데까지는 길이가 적혀 있다");
        assert!(written >= 44 + 80_000);

        // 길이가 아예 0으로 남은 파일은 파일 끝까지 읽는다
        let mut bytes = encode(RATE, &[7; 1000]);
        bytes[40..44].copy_from_slice(&0u32.to_le_bytes());
        let path = temp("길이없음.wav");
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(Reader::open(&path).unwrap().spec().frames, 1000);
    }

    #[test]
    fn other_programs_wav_files_are_mixed_to_mono() {
        // 스테레오 24비트, 앞에 다른 조각(LIST)이 끼어 있는 파일
        let mut bytes = b"RIFF\0\0\0\0WAVELIST\x03\0\0\0abc\0fmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&44_100u32.to_le_bytes());
        bytes.extend_from_slice(&(44_100u32 * 6).to_le_bytes());
        bytes.extend_from_slice(&6u16.to_le_bytes());
        bytes.extend_from_slice(&24u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&12u32.to_le_bytes());
        // 프레임 1: 왼쪽 +0.5, 오른쪽 -0.5 → 0 / 프레임 2: 둘 다 +0.25
        for v in [0x400000i32, -0x400000, 0x200000, 0x200000] {
            bytes.extend_from_slice(&v.to_le_bytes()[..3]);
        }
        let path = temp("스테레오.wav");
        std::fs::write(&path, &bytes).unwrap();
        let mut r = Reader::open(&path).unwrap();
        assert_eq!((r.spec().rate, r.spec().channels, r.spec().frames), (44_100, 2, 2));
        assert_eq!(r.read(0, 10).unwrap(), [0.0, 0.25]);

        // 32비트 실수
        let mut bytes = encode(8000, &[]);
        bytes[20..22].copy_from_slice(&3u16.to_le_bytes());
        bytes[32..36].copy_from_slice(&[4, 0, 32, 0]);
        bytes[40..44].copy_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&0.5f32.to_le_bytes());
        bytes.extend_from_slice(&(-0.25f32).to_le_bytes());
        let path = temp("실수.wav");
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(Reader::open(&path).unwrap().read(0, 2).unwrap(), [0.5, -0.25]);

        // 압축된 WAV와 WAV가 아닌 파일
        let mut adpcm = encode(8000, &[0; 8]);
        adpcm[20..22].copy_from_slice(&0x11u16.to_le_bytes());
        let path = temp("압축.wav");
        std::fs::write(&path, &adpcm).unwrap();
        assert!(Reader::open(&path).is_err());
        std::fs::write(&path, b"ID3 not a wav file at all").unwrap();
        assert!(Reader::open(&path).is_err());
        assert_eq!(duration(&path), None);
    }

    #[test]
    fn resampling_keeps_the_voice_and_drops_what_would_fold_back() {
        // 48kHz → 16kHz: 1kHz는 그대로, 12kHz(새 표본율의 절반보다 높다)는 사라져야 한다
        let mut input = tone(48_000, 1000.0, 1.0);
        for (a, b) in input.iter_mut().zip(tone(48_000, 12_000.0, 1.0)) {
            *a += b;
        }
        let out = resample(&input, 48_000, 16_000);
        assert!((out.len() as i64 - 16_000).abs() <= 2, "길이 {}", out.len());
        let body = &out[800..15_200];
        assert!((power(body, 16_000, 1000.0) - 0.5).abs() < 0.01, "1kHz 세기 {}", power(body, 16_000, 1000.0));
        // 12kHz는 16kHz로 낮추면 4kHz로 접혀 들어온다
        assert!(power(body, 16_000, 4000.0) < 0.002, "접힌 소리 {}", power(body, 16_000, 4000.0));

        // 44.1kHz → 16kHz(비율이 딱 떨어지지 않는다)
        let out = resample(&tone(44_100, 440.0, 1.0), 44_100, 16_000);
        assert!((out.len() as i64 - 16_000).abs() <= 2);
        assert!((power(&out[800..15_200], 16_000, 440.0) - 0.5).abs() < 0.01);

        // 16kHz → 48kHz(들려줄 때): 소리 높이가 그대로다
        let out = resample(&tone(16_000, 440.0, 1.0), 16_000, 48_000);
        assert!((out.len() as i64 - 48_000).abs() <= 3);
        assert!((power(&out[2400..45_600], 48_000, 440.0) - 0.5).abs() < 0.01);

        // 같은 표본율이면 그대로
        assert_eq!(resample(&[0.1, 0.2, 0.3], 16_000, 16_000), [0.1, 0.2, 0.3]);
    }

    #[test]
    fn resampling_in_pieces_gives_the_same_sound() {
        let input = tone(48_000, 700.0, 0.5);
        let whole = resample(&input, 48_000, 16_000);
        let mut r = Resampler::new(48_000, 16_000);
        let mut pieces = Vec::new();
        for part in input.chunks(481) {
            r.push(part, &mut pieces);
        }
        r.finish(&mut pieces);
        assert_eq!(whole.len(), pieces.len());
        assert!(whole.iter().zip(&pieces).all(|(a, b)| (a - b).abs() < 1e-5));
    }
}
