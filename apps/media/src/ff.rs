//! FFmpeg 연결: 파일 정보(ffprobe), 작업별 명령 인자 만들기, 진행률을 읽으며 실행·취소.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub fn command(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    /// 'v' 영상, 'a' 소리, 's' 자막, 'd' 기타
    pub kind: char,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub sample_rate: u32,
    pub channels: u32,
    /// 표지 그림(mp3 앨범 아트 등)
    pub attached_pic: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub duration: f64,
    pub streams: Vec<Stream>,
}

impl Probe {
    pub fn video(&self) -> Option<&Stream> {
        self.streams.iter().find(|s| s.kind == 'v' && !s.attached_pic)
    }
    pub fn audio(&self) -> Option<&Stream> {
        self.streams.iter().find(|s| s.kind == 'a')
    }
    pub fn summary(&self) -> String {
        let mut parts = vec![];
        if let Some(v) = self.video() {
            parts.push(format!("{}×{} {}{}", v.width, v.height, v.codec, if v.fps > 0.0 { format!(" {:.3}", v.fps).trim_end_matches('0').trim_end_matches('.').to_string() + "fps" } else { String::new() }));
        }
        if let Some(a) = self.audio() {
            parts.push(format!("{} {}kHz {}", a.codec, a.sample_rate / 1000, match a.channels {
                1 => "모노".to_string(),
                2 => "스테레오".to_string(),
                n => format!("{n}ch"),
            }));
        }
        if self.duration > 0.0 {
            parts.push(fmt_time(self.duration, false));
        }
        parts.join(" · ")
    }
}

fn parse_rate(s: &str) -> f64 {
    match s.split_once('/') {
        Some((a, b)) => {
            let (a, b) = (a.parse::<f64>().unwrap_or(0.0), b.parse::<f64>().unwrap_or(0.0));
            if b > 0.0 { a / b } else { 0.0 }
        }
        None => s.parse().unwrap_or(0.0),
    }
}

pub fn parse_probe_json(text: &str) -> Result<Probe> {
    let v: serde_json::Value = serde_json::from_str(text)?;
    let num = |x: &serde_json::Value| -> f64 { x.as_str().and_then(|s| s.parse().ok()).or_else(|| x.as_f64()).unwrap_or(0.0) };
    let mut p = Probe { duration: num(&v["format"]["duration"]), streams: vec![] };
    for s in v["streams"].as_array().map(|a| a.as_slice()).unwrap_or_default() {
        let kind = match s["codec_type"].as_str() {
            Some("video") => 'v',
            Some("audio") => 'a',
            Some("subtitle") => 's',
            _ => 'd',
        };
        p.streams.push(Stream {
            kind,
            codec: s["codec_name"].as_str().unwrap_or("?").to_string(),
            width: s["width"].as_u64().unwrap_or(0) as u32,
            height: s["height"].as_u64().unwrap_or(0) as u32,
            fps: parse_rate(s["avg_frame_rate"].as_str().unwrap_or("0")),
            sample_rate: num(&s["sample_rate"]) as u32,
            channels: s["channels"].as_u64().unwrap_or(0) as u32,
            attached_pic: s["disposition"]["attached_pic"].as_u64() == Some(1),
        });
        if p.duration <= 0.0 {
            p.duration = num(&s["duration"]);
        }
    }
    Ok(p)
}

pub fn probe(ffprobe: &Path, file: &Path) -> Result<Probe> {
    let out = command(ffprobe)
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .context("ffprobe 실행 실패")?;
    if !out.status.success() {
        bail!("미디어 파일이 아니거나 읽을 수 없습니다: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or_default());
    }
    parse_probe_json(&String::from_utf8_lossy(&out.stdout))
}

/// 1:02:03.5 / 2:03.5 형식(소수점은 필요할 때만)
pub fn fmt_time(secs: f64, millis: bool) -> String {
    let secs = secs.max(0.0);
    let total_ms = (secs * 1000.0).round() as u64;
    let (h, m, s, ms) = (total_ms / 3_600_000, total_ms / 60_000 % 60, total_ms / 1000 % 60, total_ms % 1000);
    let frac = if millis { format!(".{ms:03}") } else { String::new() };
    if h > 0 { format!("{h}:{m:02}:{s:02}{frac}") } else { format!("{m}:{s:02}{frac}") }
}

/// "1:02:03.5", "2:03", "123.4" → 초
pub fn parse_time(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut total = 0.0;
    for part in s.split(':') {
        let v: f64 = part.trim().parse().ok()?;
        if v < 0.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preset {
    Mp4H264,
    Mp4H265,
    WebM,
    /// 컨테이너만 바꾸기(무손실)
    MkvCopy,
    Gif,
    Mp3,
    M4a,
    Opus,
    Flac,
    Wav,
    /// 소리만 원본 그대로 꺼내기(무손실)
    AudioCopy,
}

impl Preset {
    pub const ALL: [Preset; 11] = [Preset::Mp4H264, Preset::Mp4H265, Preset::WebM, Preset::MkvCopy, Preset::Gif, Preset::Mp3, Preset::M4a, Preset::Opus, Preset::Flac, Preset::Wav, Preset::AudioCopy];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Mp4H264 => "MP4 (H.264) — 어디서나 재생",
            Preset::Mp4H265 => "MP4 (H.265) — 같은 화질에 더 작게",
            Preset::WebM => "WebM (VP9·Opus) — 웹용",
            Preset::MkvCopy => "MKV로 옮겨 담기 — 무손실·빠름",
            Preset::Gif => "GIF 움짤 — 짧은 구간용",
            Preset::Mp3 => "MP3 — 소리만",
            Preset::M4a => "M4A (AAC) — 소리만",
            Preset::Opus => "Opus — 소리만, 작게",
            Preset::Flac => "FLAC — 소리만, 무손실 압축",
            Preset::Wav => "WAV — 소리만, 무압축",
            Preset::AudioCopy => "소리 원본 그대로 꺼내기 — 무손실",
        }
    }

    pub fn audio_only(self) -> bool {
        matches!(self, Preset::Mp3 | Preset::M4a | Preset::Opus | Preset::Flac | Preset::Wav | Preset::AudioCopy)
    }

    /// 다시 인코딩하지 않는 방식(필터를 쓸 수 없음)
    pub fn is_copy(self) -> bool {
        matches!(self, Preset::MkvCopy | Preset::AudioCopy)
    }

    pub fn ext(self, probe: &Probe) -> &'static str {
        match self {
            Preset::Mp4H264 | Preset::Mp4H265 => "mp4",
            Preset::WebM => "webm",
            Preset::MkvCopy => "mkv",
            Preset::Gif => "gif",
            Preset::Mp3 => "mp3",
            Preset::M4a => "m4a",
            Preset::Opus => "opus",
            Preset::Flac => "flac",
            Preset::Wav => "wav",
            Preset::AudioCopy => audio_copy_ext(probe.audio().map(|a| a.codec.as_str()).unwrap_or("")),
        }
    }
}

/// 소리 코덱에 맞는 담을 그릇(확장자)
pub fn audio_copy_ext(codec: &str) -> &'static str {
    match codec {
        "aac" | "alac" => "m4a",
        "mp3" => "mp3",
        "opus" => "opus",
        "vorbis" => "ogg",
        "flac" => "flac",
        "ac3" => "ac3",
        "eac3" => "eac3",
        c if c.starts_with("pcm_") => "wav",
        _ => "mka",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConvertOpts {
    pub preset: Preset,
    /// 0 높음, 1 보통, 2 작게
    pub quality: u8,
    /// 세로 해상도 상한(0 = 원본)
    pub max_height: u32,
    pub normalize: bool,
    pub denoise_audio: bool,
    pub denoise_video: bool,
    /// 이 구간만(초). 둘 다 0이면 전체
    pub start: f64,
    pub end: f64,
}

impl Default for ConvertOpts {
    fn default() -> Self {
        ConvertOpts { preset: Preset::Mp4H264, quality: 1, max_height: 0, normalize: false, denoise_audio: false, denoise_video: false, start: 0.0, end: 0.0 }
    }
}

fn s(v: &str) -> String {
    v.to_string()
}

/// 변환 명령 인자(입출력 포함, 공통 앞부분 제외)
pub fn convert_args(input: &Path, output: &Path, probe: &Probe, o: &ConvertOpts) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    if o.start > 0.0 {
        a.extend([s("-ss"), format!("{:.3}", o.start)]);
    }
    if o.end > o.start && o.end > 0.0 {
        a.extend([s("-to"), format!("{:.3}", o.end)]);
    }
    a.extend([s("-i"), input.to_string_lossy().into_owned()]);

    let q = o.quality.min(2) as i32;
    let mut vf: Vec<String> = vec![];
    let mut af: Vec<String> = vec![];
    let filters = !o.preset.is_copy();
    if filters {
        if o.denoise_audio {
            af.push(s("afftdn=nf=-25"));
        }
        if o.normalize {
            af.push(s("loudnorm=I=-16:TP=-1.5:LRA=11"));
        }
        if o.denoise_video && !o.preset.audio_only() {
            vf.push(s("hqdn3d"));
        }
        if o.max_height > 0 && !o.preset.audio_only() && o.preset != Preset::Gif && probe.video().is_some_and(|v| v.height > o.max_height) {
            vf.push(format!("scale=-2:{}", o.max_height));
        }
    }
    let audio_rate = ["192k", "160k", "128k"][q as usize];
    match o.preset {
        Preset::Mp4H264 => {
            a.extend(["-map", "0:v:0?", "-map", "0:a?", "-c:v", "libx264", "-preset", "medium", "-pix_fmt", "yuv420p"].map(s));
            a.extend([s("-crf"), (18 + q * 5).to_string(), s("-c:a"), s("aac"), s("-b:a"), audio_rate.into(), s("-movflags"), s("+faststart")]);
        }
        Preset::Mp4H265 => {
            a.extend(["-map", "0:v:0?", "-map", "0:a?", "-c:v", "libx265", "-preset", "medium", "-pix_fmt", "yuv420p", "-tag:v", "hvc1"].map(s));
            a.extend([s("-crf"), (22 + q * 5).to_string(), s("-c:a"), s("aac"), s("-b:a"), audio_rate.into(), s("-movflags"), s("+faststart")]);
        }
        Preset::WebM => {
            a.extend(["-map", "0:v:0?", "-map", "0:a?", "-c:v", "libvpx-vp9", "-b:v", "0", "-row-mt", "1", "-c:a", "libopus"].map(s));
            a.extend([s("-crf"), (28 + q * 6).to_string(), s("-b:a"), ["160k", "128k", "96k"][q as usize].into()]);
        }
        Preset::MkvCopy => a.extend(["-map", "0", "-c", "copy"].map(s)),
        Preset::Gif => {
            let width = [640, 480, 360][q as usize];
            let fps = [15, 12, 10][q as usize];
            vf.push(format!("fps={fps},scale={width}:-2:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer"));
            a.extend(["-an", "-loop", "0"].map(s));
        }
        Preset::Mp3 => a.extend([s("-vn"), s("-c:a"), s("libmp3lame"), s("-q:a"), ["0", "2", "5"][q as usize].into()]),
        Preset::M4a => a.extend([s("-vn"), s("-c:a"), s("aac"), s("-b:a"), ["256k", "192k", "128k"][q as usize].into()]),
        Preset::Opus => a.extend([s("-vn"), s("-c:a"), s("libopus"), s("-b:a"), ["160k", "112k", "64k"][q as usize].into()]),
        Preset::Flac => a.extend(["-vn", "-c:a", "flac"].map(s)),
        Preset::Wav => a.extend(["-vn", "-c:a", "pcm_s16le"].map(s)),
        Preset::AudioCopy => a.extend(["-vn", "-map", "0:a:0", "-c:a", "copy"].map(s)),
    }
    if !vf.is_empty() {
        a.extend([s("-vf"), vf.join(",")]);
    }
    if !af.is_empty() {
        a.extend([s("-af"), af.join(",")]);
    }
    a.push(output.to_string_lossy().into_owned());
    a
}

/// 무손실 자르기: 키프레임 단위라 시작이 조금 앞당겨질 수 있다.
pub fn cut_args(input: &Path, output: &Path, start: f64, end: f64) -> Vec<String> {
    let mut a = vec![s("-ss"), format!("{start:.3}")];
    if end > start {
        a.extend([s("-to"), format!("{end:.3}")]);
    }
    a.extend([s("-i"), input.to_string_lossy().into_owned()]);
    a.extend(["-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero"].map(s));
    a.push(output.to_string_lossy().into_owned());
    a
}

/// concat 목록 파일 내용(작은따옴표 이스케이프)
pub fn concat_list(files: &[PathBuf]) -> String {
    files.iter().map(|f| format!("file '{}'\n", f.to_string_lossy().replace('\'', "'\\''"))).collect()
}

pub fn concat_args(list: &Path, output: &Path) -> Vec<String> {
    let mut a = ["-f", "concat", "-safe", "0", "-i"].map(s).to_vec();
    a.push(list.to_string_lossy().into_owned());
    a.extend(["-map", "0", "-c", "copy"].map(s));
    a.push(output.to_string_lossy().into_owned());
    a
}

/// 무손실로 이어붙일 수 있는지(코덱·크기·소리 형식이 같아야 함)
pub fn concat_problem(probes: &[(&Path, &Probe)]) -> Option<String> {
    let (first_path, first) = probes.first()?;
    let key = |p: &Probe| {
        (
            p.video().map(|v| (v.codec.clone(), v.width, v.height)),
            p.audio().map(|a| (a.codec.clone(), a.sample_rate, a.channels)),
        )
    };
    let k0 = key(first);
    for (path, p) in &probes[1..] {
        if key(p) != k0 {
            return Some(format!(
                "형식이 달라 무손실로 이어붙일 수 없습니다: {} ({}) ↔ {} ({}). 먼저 같은 형식으로 변환하세요.",
                file_name(first_path),
                first.summary(),
                file_name(path),
                p.summary()
            ));
        }
    }
    None
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 한 번의 ffmpeg 실행
#[derive(Debug, Clone)]
pub struct Job {
    pub label: String,
    pub args: Vec<String>,
    /// 결과 파일(실행 중에는 임시 이름에 쓰고 끝나면 바꿈)
    pub output: PathBuf,
    /// 진행률 계산용 길이(초)
    pub duration: f64,
    /// 끝나면 지울 임시 파일
    pub cleanup: Vec<PathBuf>,
}

/// 결과 파일의 임시 이름: 같은 폴더, 확장자 유지(ffmpeg가 확장자로 형식을 고름)
pub fn partial_path(output: &Path) -> PathBuf {
    let stem = output.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = output.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    output.with_file_name(format!("{stem}.작업중.{ext}"))
}

/// 실행. `on_progress`에 0..1 진행률. 취소되면 Err("취소").
pub fn run(ffmpeg: &Path, job: &Job, cancel: &AtomicBool, mut on_progress: impl FnMut(f32)) -> Result<()> {
    let part = partial_path(&job.output);
    let out_str = job.output.to_string_lossy().into_owned();
    let args: Vec<String> = job.args.iter().map(|a| if *a == out_str { part.to_string_lossy().into_owned() } else { a.clone() }).collect();
    let mut child = command(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-y", "-loglevel", "error", "-progress", "pipe:1", "-nostats"])
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("ffmpeg를 실행하지 못했습니다")?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut cancelled = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            cancelled = true;
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if let Some(v) = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms=")) {
                    if let Ok(us) = v.trim().parse::<f64>() {
                        if job.duration > 0.0 {
                            on_progress(((us / 1e6) / job.duration).clamp(0.0, 1.0) as f32);
                        }
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait()?;
    let err_text = err_thread.join().unwrap_or_default();
    for f in &job.cleanup {
        let _ = std::fs::remove_file(f);
    }
    if cancelled {
        let _ = std::fs::remove_file(&part);
        return Err(anyhow!("취소"));
    }
    if !status.success() {
        let _ = std::fs::remove_file(&part);
        let last: Vec<&str> = err_text.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = last[last.len().saturating_sub(3)..].join(" / ");
        bail!("변환 실패: {}", if tail.is_empty() { format!("{status}") } else { tail });
    }
    std::fs::rename(&part, &job.output).with_context(|| format!("결과 파일 이름 바꾸기 실패: {}", job.output.display()))?;
    on_progress(1.0);
    Ok(())
}

/// 미리보기용 한 장면(PNG 바이트)
pub fn frame_png(ffmpeg: &Path, input: &Path, at: f64, width: u32) -> Result<Vec<u8>> {
    let out = command(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-ss", &format!("{at:.3}"), "-i"])
        .arg(input)
        .args(["-frames:v", "1", "-vf", &format!("scale={width}:-2"), "-f", "image2pipe", "-c:v", "png", "-"])
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!("장면을 읽지 못했습니다");
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_time("1:02:03.5"), Some(3723.5));
        assert_eq!(parse_time("2:03"), Some(123.0));
        assert_eq!(parse_time("12.25"), Some(12.25));
        assert_eq!(parse_time("x"), None);
        assert_eq!(fmt_time(3723.5, true), "1:02:03.500");
        assert_eq!(fmt_time(65.0, false), "1:05");
    }

    #[test]
    fn probe_json() {
        let j = r#"{"streams":[{"codec_type":"video","codec_name":"h264","width":1920,"height":1080,"avg_frame_rate":"30000/1001"},
            {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2},
            {"codec_type":"video","codec_name":"mjpeg","width":300,"height":300,"disposition":{"attached_pic":1}}],
            "format":{"duration":"62.5","format_name":"mov,mp4"}}"#;
        let p = parse_probe_json(j).unwrap();
        assert_eq!(p.duration, 62.5);
        assert_eq!(p.video().unwrap().height, 1080);
        assert!((p.video().unwrap().fps - 29.97).abs() < 0.01);
        assert_eq!(p.audio().unwrap().sample_rate, 48000);
        assert_eq!(Preset::AudioCopy.ext(&p), "m4a");
        assert!(p.summary().contains("1920×1080 h264"));
    }

    #[test]
    fn args() {
        let p = parse_probe_json(r#"{"streams":[{"codec_type":"video","codec_name":"h264","width":1920,"height":1080}],"format":{"duration":"10"}}"#).unwrap();
        let o = ConvertOpts { max_height: 720, normalize: true, ..Default::default() };
        let a = convert_args(Path::new("in.mkv"), Path::new("out.mp4"), &p, &o);
        let j = a.join(" ");
        assert!(j.contains("-c:v libx264") && j.contains("-crf 23") && j.contains("scale=-2:720") && j.contains("loudnorm"));
        assert_eq!(a.last().unwrap(), "out.mp4");
        // 복사 방식에는 필터를 넣지 않는다
        let o = ConvertOpts { preset: Preset::MkvCopy, normalize: true, max_height: 720, ..Default::default() };
        let j = convert_args(Path::new("in.mp4"), Path::new("out.mkv"), &p, &o).join(" ");
        assert!(!j.contains("-af") && !j.contains("-vf") && j.contains("-c copy"));
        assert_eq!(concat_list(&[PathBuf::from("/a/it's.mp4")]), "file '/a/it'\\''s.mp4'\n");
        assert_eq!(partial_path(Path::new("/x/a.b.mp4")), PathBuf::from("/x/a.b.작업중.mp4"));
    }

    /// 실제 ffmpeg가 있으면 짧은 영상을 만들어 변환·자르기·이어붙이기를 끝까지 돌려 본다.
    #[test]
    fn real_ffmpeg_roundtrip() {
        let (Some(ff), Some(fp)) = (which("ffmpeg"), which("ffprobe")) else { return };
        let d = std::env::temp_dir().join(format!("ls-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("src.mp4");
        let ok = command(&ff)
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=25:duration=4", "-f", "lavfi", "-i", "sine=frequency=440:duration=4"])
            .args(["-c:v", "libx264", "-g", "25", "-c:a", "aac", "-shortest"])
            .arg(&src)
            .status()
            .unwrap()
            .success();
        if !ok {
            return;
        }
        let p = probe(&fp, &src).unwrap();
        assert!((p.duration - 4.0).abs() < 0.3, "{}", p.duration);
        let cancel = AtomicBool::new(false);

        let mp3 = d.join("a.mp3");
        let mut last = 0.0;
        let o = ConvertOpts { preset: Preset::Mp3, normalize: true, ..Default::default() };
        run(&ff, &Job { label: "mp3".into(), args: convert_args(&src, &mp3, &p, &o), output: mp3.clone(), duration: p.duration, cleanup: vec![] }, &cancel, |f| last = f).unwrap();
        assert_eq!(last, 1.0);
        assert!(probe(&fp, &mp3).unwrap().video().is_none());

        let cut = d.join("cut.mp4");
        run(&ff, &Job { label: "cut".into(), args: cut_args(&src, &cut, 1.0, 3.0), output: cut.clone(), duration: 2.0, cleanup: vec![] }, &cancel, |_| {}).unwrap();
        let cd = probe(&fp, &cut).unwrap().duration;
        assert!(cd > 1.5 && cd < 3.2, "{cd}");

        let list = d.join("list.txt");
        std::fs::write(&list, concat_list(&[src.clone(), cut.clone()])).unwrap();
        let joined = d.join("joined.mp4");
        run(&ff, &Job { label: "join".into(), args: concat_args(&list, &joined), output: joined.clone(), duration: 6.0, cleanup: vec![list.clone()] }, &cancel, |_| {}).unwrap();
        assert!(probe(&fp, &joined).unwrap().duration > 5.0);
        assert!(!list.exists());

        // 실패하면 임시 파일을 남기지 않는다
        let bad = d.join("bad.mp4");
        let e = run(&ff, &Job { label: "bad".into(), args: vec!["-i".into(), d.join("none.mp4").to_string_lossy().into(), bad.to_string_lossy().into()], output: bad.clone(), duration: 1.0, cleanup: vec![] }, &cancel, |_| {});
        assert!(e.is_err() && !partial_path(&bad).exists() && !bad.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn which(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
    }
}
