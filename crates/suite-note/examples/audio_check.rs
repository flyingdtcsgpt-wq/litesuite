//! 소리 장치 점검용 작은 프로그램: 녹음할 곳 보기, 몇 초 녹음하기, 녹음 들어 보기.
//!
//!   cargo run -p suite-note --features audio --example audio_check -- sources
//!   cargo run -p suite-note --features audio --example audio_check -- record 시험.wav 5 [장치 이름표]
//!   cargo run -p suite-note --features audio --example audio_check -- play 시험.wav [시작 초]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use suite_note::audio::{self, Player, Recorder};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let wake: audio::Wake = Arc::new(|| {});
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["sources"] => {
            for s in audio::sources() {
                println!("{}\t{}{}", s.id, s.name, if s.playback { "\t(이 PC에서 나는 소리)" } else { "" });
            }
        }
        ["record", file, secs, rest @ ..] => {
            let secs: f64 = secs.parse()?;
            let opening = std::time::Instant::now();
            let recorder = Recorder::start(Path::new(file), rest.first().copied(), wake)?;
            println!("녹음 시작: {} (장치를 여는 데 {:.0}ms)", recorder.source(), opening.elapsed().as_secs_f64() * 1000.0);
            let started = std::time::Instant::now();
            while started.elapsed().as_secs_f64() < secs {
                std::thread::sleep(Duration::from_millis(200));
                println!("  {:.1}초  크기 {:.3}", recorder.secs(), recorder.level());
                if let Some(problem) = recorder.problem() {
                    println!("문제: {problem}");
                    break;
                }
            }
            println!("끝: {:.2}초", recorder.stop()?);
        }
        ["play", file, rest @ ..] => {
            let from: f64 = rest.first().map(|s| s.parse()).transpose()?.unwrap_or(0.0);
            let opening = std::time::Instant::now();
            let player = Player::open(Path::new(file), from, wake)?;
            println!("길이 {:.2}초, {from}초부터 (장치를 여는 데 {:.0}ms)", player.secs(), opening.elapsed().as_secs_f64() * 1000.0);
            player.play();
            while !player.finished() {
                std::thread::sleep(Duration::from_millis(200));
                println!("  {:.2}초", player.position());
                if let Some(problem) = player.problem() {
                    println!("문제: {problem}");
                    break;
                }
            }
        }
        _ => eprintln!("쓰는 법: audio_check sources | record 파일.wav 초 [장치] | play 파일.wav [시작 초]"),
    }
    Ok(())
}
