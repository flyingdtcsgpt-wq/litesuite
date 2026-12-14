//! 마이크로 녹음하고, 녹음한 것을 들려준다.
//!
//! 소리 장치는 cpal로 다룬다(Windows는 WASAPI, Linux는 ALSA). 장치가 주는 꼴(표본율·채널·표본 형식)이
//! 제각각이라, 녹음할 때는 모노로 섞어 16kHz로 낮춰 쓰고, 들려줄 때는 장치의 표본율로 높여 보낸다.
//! 긴 녹음도 통째로 메모리에 올리지 않고 파일에서 조금씩 읽어 가며 들려준다.

use crate::wav::{self, Resampler};
use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// 화면을 다시 그리게 깨우는 함수.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 장치가 쓰는 표본 형식마다 같은 일을 한다.
macro_rules! for_each_format {
    ($format:expr, $build:ident ( $($arg:expr),* )) => {
        match $format {
            SampleFormat::I8 => $build::<i8>($($arg),*),
            SampleFormat::I16 => $build::<i16>($($arg),*),
            SampleFormat::I24 => $build::<cpal::I24>($($arg),*),
            SampleFormat::I32 => $build::<i32>($($arg),*),
            SampleFormat::I64 => $build::<i64>($($arg),*),
            SampleFormat::U8 => $build::<u8>($($arg),*),
            SampleFormat::U16 => $build::<u16>($($arg),*),
            SampleFormat::U32 => $build::<u32>($($arg),*),
            SampleFormat::U64 => $build::<u64>($($arg),*),
            SampleFormat::F32 => $build::<f32>($($arg),*),
            SampleFormat::F64 => $build::<f64>($($arg),*),
            other => Err(anyhow!("소리 장치의 표본 형식({other})을 다루지 못합니다")),
        }
    };
}

// ───────────────────────── 녹음할 곳 ─────────────────────────

/// 녹음할 수 있는 곳 하나.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// 장치를 다시 찾을 때 쓰는 이름표(설정에 저장한다)
    pub id: String,
    /// 화면에 보여 줄 이름
    pub name: String,
    /// 마이크가 아니라 이 PC에서 나는 소리를 녹음한다(Windows의 스피커 장치)
    pub playback: bool,
}

/// 녹음할 수 있는 곳들: 마이크들, 그리고 Windows에서는 스피커에서 나는 소리.
pub fn sources() -> Vec<Source> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    let mut add = |device: &cpal::Device, playback: bool| {
        let (Ok(id), Ok(description)) = (device.id(), device.description()) else { return };
        let source = Source { id: id.to_string(), name: description.name().to_string(), playback };
        if !out.iter().any(|s: &Source| s.id == source.id) {
            out.push(source);
        }
    };
    if let Ok(devices) = host.input_devices() {
        for d in devices {
            add(&d, false);
        }
    }
    // 스피커로 나가는 소리를 그대로 받는 것은 Windows(WASAPI)만 된다
    if cfg!(windows) {
        if let Ok(devices) = host.output_devices() {
            for d in devices {
                if !d.supports_input() {
                    add(&d, true);
                }
            }
        }
    }
    out
}

/// 이름표로 장치를 찾는다. 이름표가 없거나 그 장치가 지금 없으면 기본 마이크.
fn input_device(id: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Some(device) = id.and_then(|id| id.parse().ok()).and_then(|id| host.device_by_id(&id)) {
        return Ok(device);
    }
    host.default_input_device().context("마이크를 찾지 못했습니다")
}

// ───────────────────────── 녹음 ─────────────────────────

struct Recording {
    /// 파일에 적은 표본 수(16kHz)
    frames: AtomicU64,
    /// 최근 소리 크기(0..1, f32 비트)
    level: AtomicU32,
    paused: AtomicBool,
    /// 장치나 파일에 문제가 생겼다
    failed: Mutex<Option<String>>,
}

/// 진행 중인 녹음. 버리면(`drop`) 그때까지 받은 것을 파일로 마무리한다.
pub struct Recorder {
    stream: Option<cpal::Stream>,
    state: Arc<Recording>,
    writer: Option<JoinHandle<Result<u64>>>,
    path: PathBuf,
    source: String,
}

impl Recorder {
    /// `path`에 녹음을 시작한다. `source`는 [`sources`]가 준 이름표(없으면 기본 마이크).
    pub fn start(path: &Path, source: Option<&str>, wake: Wake) -> Result<Recorder> {
        let device = input_device(source)?;
        // 스피커 장치를 고르면 그리로 나가는 소리를 받는다
        let config = if device.supports_input() { device.default_input_config() } else { device.default_output_config() }.map_err(explain)?;
        let name = device.description().map(|d| d.name().to_string()).unwrap_or_default();
        let (rate, channels) = (config.sample_rate(), config.channels() as usize);
        let state = Arc::new(Recording { frames: AtomicU64::new(0), level: AtomicU32::new(0), paused: AtomicBool::new(false), failed: Mutex::new(None) });
        let file = wav::Writer::create(path, wav::RATE)?;
        let (tx, rx) = mpsc::channel::<Vec<f32>>();

        let on_error = {
            let (state, wake) = (state.clone(), wake.clone());
            move |e: cpal::Error| {
                // 잠깐 밀린 것(xrun)은 녹음이 이어지므로 넘긴다
                if !matches!(e.kind(), cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied) {
                    *lock(&state.failed) = Some(explain(e).to_string());
                    wake();
                }
            }
        };
        let mut stream = Err(anyhow!("마이크를 열지 못했습니다"));
        for wanted in candidates(&config) {
            stream = for_each_format!(config.sample_format(), capture(&device, wanted, channels, tx.clone(), on_error.clone()));
            if stream.is_ok() {
                break;
            }
        }
        drop(tx);
        let stream = stream.inspect_err(|_| {
            let _ = std::fs::remove_file(path);
        })?;

        let writer = {
            let state = state.clone();
            std::thread::Builder::new().name("녹음 쓰기".into()).spawn(move || write_recording(file, rx, rate, &state, &wake))?
        };
        stream.play().map_err(explain)?;
        Ok(Recorder { stream: Some(stream), state, writer: Some(writer), path: path.to_path_buf(), source: name })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 녹음하고 있는 장치의 이름.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// 지금까지 녹음한 길이(초). 잠깐 멈춘 동안은 늘지 않는다.
    pub fn secs(&self) -> f64 {
        self.state.frames.load(Ordering::Relaxed) as f64 / wav::RATE as f64
    }

    /// 최근 소리 크기(0..1).
    pub fn level(&self) -> f32 {
        f32::from_bits(self.state.level.load(Ordering::Relaxed))
    }

    pub fn paused(&self) -> bool {
        self.state.paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.state.paused.store(paused, Ordering::Relaxed);
        if paused {
            self.state.level.store(0f32.to_bits(), Ordering::Relaxed);
        }
    }

    /// 녹음 중에 생긴 문제(장치가 빠졌다, 디스크가 찼다). 있으면 녹음을 끝내야 한다.
    pub fn problem(&self) -> Option<String> {
        lock(&self.state.failed).clone()
    }

    /// 녹음을 끝내고 길이(초)를 돌려준다.
    pub fn stop(mut self) -> Result<f64> {
        self.finish()
    }

    fn finish(&mut self) -> Result<f64> {
        // 장치를 닫으면 보내는 쪽이 사라져, 쓰는 스레드가 남은 것을 적고 끝난다
        drop(self.stream.take());
        let Some(writer) = self.writer.take() else { return Ok(self.secs()) };
        let frames = writer.join().map_err(|_| anyhow!("녹음을 쓰던 스레드가 죽었습니다"))??;
        Ok(frames as f64 / wav::RATE as f64)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// 장치에서 받은 소리를 모노로 섞어 쓰는 스레드로 보낸다.
fn capture<T>(device: &cpal::Device, config: cpal::StreamConfig, channels: usize, tx: mpsc::Sender<Vec<f32>>, on_error: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = channels.max(1);
    device
        .build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mono = data.chunks_exact(channels).map(|frame| frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32).collect();
                let _ = tx.send(mono);
            },
            on_error,
            None,
        )
        .map_err(explain)
}

/// 받은 소리를 16kHz로 낮춰 파일에 적는다. 보내는 쪽(장치)이 닫히면 마무리하고 끝난다.
fn write_recording(mut file: wav::Writer, rx: mpsc::Receiver<Vec<f32>>, rate: u32, state: &Recording, wake: &Wake) -> Result<u64> {
    let mut resampler = Resampler::new(rate, wav::RATE);
    let (mut low, mut pcm) = (Vec::new(), Vec::new());
    let mut synced = 0u64;
    let mut run = |file: &mut wav::Writer, chunk: Option<&[f32]>| -> Result<()> {
        low.clear();
        match chunk {
            Some(chunk) => resampler.push(chunk, &mut low),
            None => resampler.finish(&mut low),
        }
        pcm.clear();
        pcm.extend(low.iter().map(|s| wav::to_i16(*s)));
        let peak = low.iter().fold(0f32, |m, s| m.max(s.abs())).min(1.0);
        // 크기 표시는 오를 때는 바로, 내릴 때는 천천히
        let shown = f32::from_bits(state.level.load(Ordering::Relaxed));
        state.level.store(peak.max(shown * 0.85).to_bits(), Ordering::Relaxed);
        file.write(&pcm)?;
        state.frames.store(file.frames(), Ordering::Relaxed);
        // 1초마다 파일을 온전한 꼴로 맞춰 둔다
        if file.frames() - synced >= wav::RATE as u64 {
            file.sync()?;
            synced = file.frames();
        }
        Ok(())
    };
    let result = (|| {
        while let Ok(chunk) = rx.recv() {
            if state.paused.load(Ordering::Relaxed) {
                continue;
            }
            run(&mut file, Some(&chunk))?;
        }
        run(&mut file, None)
    })();
    if let Err(e) = &result {
        *lock(&state.failed) = Some(format!("녹음을 파일에 쓰지 못했습니다: {e:#}"));
        wake();
    }
    // 쓰다가 문제가 생겼어도 그때까지 받은 것은 온전한 파일로 남긴다
    let frames = file.finish();
    result.and(frames)
}

/// 장치를 열어 볼 설정들. ALSA는 장치가 고른 완충 크기가 클 때가 있어(소리 서버를 거치면 1초가 넘는다)
/// 재생은 누르고 한참 뒤에 소리가 나고 녹음은 앞부분이 빠진다. 그래서 작은 완충을 먼저 청하고, 안 되면 장치에 맡긴다.
/// Windows(WASAPI)는 장치에 맡기는 쪽이 알맞다.
fn candidates(config: &cpal::SupportedStreamConfig) -> Vec<cpal::StreamConfig> {
    const SMALL: cpal::FrameCount = 1024;
    let base: cpal::StreamConfig = (*config).into();
    let fits = matches!(config.buffer_size(), cpal::SupportedBufferSize::Range { min, max } if (*min..=*max).contains(&SMALL));
    let mut out = vec![];
    if cfg!(not(windows)) && fits {
        out.push(cpal::StreamConfig { buffer_size: cpal::BufferSize::Fixed(SMALL), ..base });
    }
    out.push(cpal::StreamConfig { buffer_size: cpal::BufferSize::Default, ..base });
    out
}

/// 소리 장치의 오류를 사람이 읽을 말로.
fn explain(e: cpal::Error) -> anyhow::Error {
    use cpal::ErrorKind as K;
    let why = match e.kind() {
        K::PermissionDenied => "마이크를 쓸 권한이 없습니다. Windows 설정 → 개인 정보 및 보안 → 마이크에서 '데스크톱 앱이 마이크에 액세스하도록 허용'을 켜세요",
        K::DeviceNotAvailable => "소리 장치를 쓸 수 없습니다(빠졌거나 꺼져 있습니다)",
        K::DeviceBusy => "소리 장치를 다른 프로그램이 쓰고 있습니다",
        K::UnsupportedConfig | K::UnsupportedOperation => "소리 장치가 이 방식을 받지 않습니다",
        _ => "소리 장치에 문제가 있습니다",
    };
    anyhow!("{why} ({e})")
}

// ───────────────────────── 들려주기 ─────────────────────────

struct Playing {
    /// 장치로 나갈 표본들(장치 표본율, 모노)
    queue: Mutex<VecDeque<f32>>,
    playing: AtomicBool,
    /// 지금 나가고 있는 자리(장치 표본율로 센 표본 수)
    cursor: AtomicU64,
    /// 파일 끝까지 다 넣었다
    drained: AtomicBool,
    /// 끝까지 다 들려줬다
    finished: AtomicBool,
    /// 옮겨 갈 자리(초). 읽는 스레드가 가져간다
    seek: Mutex<Option<f64>>,
    quit: AtomicBool,
    failed: Mutex<Option<String>>,
}

/// 녹음 파일 하나를 들려주는 중. 버리면 멈춘다.
pub struct Player {
    stream: cpal::Stream,
    state: Arc<Playing>,
    reader: Option<JoinHandle<()>>,
    path: PathBuf,
    secs: f64,
    rate: u32,
}

impl Player {
    /// 파일을 열고 `from`초부터 들려줄 채비를 한다([`Player::play`]를 불러야 소리가 난다).
    pub fn open(path: &Path, from: f64, wake: Wake) -> Result<Player> {
        let file = wav::Reader::open(path)?;
        let secs = file.spec().secs();
        let device = cpal::default_host().default_output_device().context("소리를 낼 장치(스피커)를 찾지 못했습니다")?;
        let config = device.default_output_config().map_err(explain)?;
        let (rate, channels) = (config.sample_rate(), config.channels() as usize);
        let from = from.clamp(0.0, secs);
        let state = Arc::new(Playing {
            queue: Mutex::new(VecDeque::new()),
            playing: AtomicBool::new(false),
            cursor: AtomicU64::new((from * rate as f64) as u64),
            drained: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            seek: Mutex::new(Some(from)),
            quit: AtomicBool::new(false),
            failed: Mutex::new(None),
        });
        let on_error = {
            let (state, wake) = (state.clone(), wake.clone());
            move |e: cpal::Error| {
                if !matches!(e.kind(), cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied) {
                    *lock(&state.failed) = Some(explain(e).to_string());
                    wake();
                }
            }
        };
        let mut stream = Err(anyhow!("소리 장치를 열지 못했습니다"));
        for wanted in candidates(&config) {
            stream = for_each_format!(config.sample_format(), render(&device, wanted, channels, state.clone(), wake.clone(), on_error.clone()));
            if stream.is_ok() {
                break;
            }
        }
        let stream = stream?;
        let reader = {
            let state = state.clone();
            std::thread::Builder::new().name("녹음 읽기".into()).spawn(move || feed(file, rate, &state, &wake))?
        };
        Ok(Player { stream, state, reader: Some(reader), path: path.to_path_buf(), secs, rate })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 녹음 전체 길이(초).
    pub fn secs(&self) -> f64 {
        self.secs
    }

    /// 지금 들려주는 자리(초).
    pub fn position(&self) -> f64 {
        (self.state.cursor.load(Ordering::Relaxed) as f64 / self.rate as f64).min(self.secs)
    }

    pub fn playing(&self) -> bool {
        self.state.playing.load(Ordering::Relaxed)
    }

    /// 끝까지 다 들려줬는가.
    pub fn finished(&self) -> bool {
        self.state.finished.load(Ordering::Relaxed)
    }

    pub fn problem(&self) -> Option<String> {
        lock(&self.state.failed).clone()
    }

    pub fn play(&self) {
        if self.finished() {
            self.seek(0.0);
        }
        self.state.playing.store(true, Ordering::Relaxed);
        if let Err(e) = self.stream.play() {
            *lock(&self.state.failed) = Some(explain(e).to_string());
        }
    }

    pub fn pause(&self) {
        self.state.playing.store(false, Ordering::Relaxed);
        // 장치를 쉬게 한다. 쉬게 하지 못하는 장치는 조용한 소리를 내보내며 기다린다
        let _ = self.stream.pause();
    }

    /// `secs`초 자리로 옮긴다.
    pub fn seek(&self, secs: f64) {
        let secs = secs.clamp(0.0, self.secs);
        *lock(&self.state.seek) = Some(secs);
        // 읽는 스레드가 옮기기 전에도 화면에는 새 자리가 보이게 한다
        self.state.cursor.store((secs * self.rate as f64) as u64, Ordering::Relaxed);
        self.state.finished.store(false, Ordering::Relaxed);
        if let Some(reader) = &self.reader {
            reader.thread().unpark();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.state.quit.store(true, Ordering::Relaxed);
        self.state.playing.store(false, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            reader.thread().unpark();
            let _ = reader.join();
        }
    }
}

/// 줄 서 있는 표본을 장치로 내보낸다(모든 채널에 같은 소리).
fn render<T>(device: &cpal::Device, config: cpal::StreamConfig, channels: usize, state: Arc<Playing>, wake: Wake, on_error: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = channels.max(1);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                // 받은 자리는 조용한 소리로 채워져 온다
                if !state.playing.load(Ordering::Relaxed) {
                    return;
                }
                // 읽는 스레드가 잠깐 쥐고 있으면 이번 한 번은 조용히 넘어간다(기다리면 소리가 끊긴다)
                let Ok(mut queue) = state.queue.try_lock() else { return };
                let mut sent = 0u64;
                for frame in data.chunks_exact_mut(channels) {
                    let Some(s) = queue.pop_front() else { break };
                    frame.fill(T::from_sample(s));
                    sent += 1;
                }
                state.cursor.fetch_add(sent, Ordering::Relaxed);
                if queue.is_empty() && state.drained.load(Ordering::Relaxed) && lock(&state.seek).is_none() {
                    state.playing.store(false, Ordering::Relaxed);
                    state.finished.store(true, Ordering::Relaxed);
                    wake();
                }
            },
            on_error,
            None,
        )
        .map_err(explain)
}

/// 파일에서 조금씩 읽어 장치 표본율로 바꿔 줄을 세운다. 자리를 옮기라는 말이 오면 줄을 비우고 거기서부터 다시 읽는다.
fn feed(mut file: wav::Reader, rate: u32, state: &Playing, wake: &Wake) {
    let spec = file.spec();
    let mut resampler = Resampler::new(spec.rate, rate);
    let mut at = 0u64;
    let mut out = Vec::new();
    // 한 번에 읽는 양(0.2초)과 줄 세워 두는 양(0.5초)
    let (block, ahead) = ((spec.rate / 5).max(1) as usize, (rate / 2) as usize);
    while !state.quit.load(Ordering::Relaxed) {
        if let Some(secs) = lock(&state.seek).take() {
            at = ((secs * spec.rate as f64) as u64).min(spec.frames);
            resampler = Resampler::new(spec.rate, rate);
            let mut queue = lock(&state.queue);
            queue.clear();
            state.cursor.store((at as f64 / spec.rate as f64 * rate as f64) as u64, Ordering::Relaxed);
            state.drained.store(false, Ordering::Relaxed);
        }
        if state.drained.load(Ordering::Relaxed) || lock(&state.queue).len() >= ahead {
            std::thread::park_timeout(Duration::from_millis(20));
            continue;
        }
        out.clear();
        match file.read(at, block) {
            Ok(samples) if !samples.is_empty() => {
                at += samples.len() as u64;
                resampler.push(&samples, &mut out);
                lock(&state.queue).extend(out.iter().copied());
            }
            Ok(_) => {
                resampler.finish(&mut out);
                lock(&state.queue).extend(out.iter().copied());
                state.drained.store(true, Ordering::Relaxed);
            }
            Err(e) => {
                *lock(&state.failed) = Some(format!("녹음 파일을 읽지 못했습니다: {e:#}"));
                state.playing.store(false, Ordering::Relaxed);
                wake();
                return;
            }
        }
    }
}
