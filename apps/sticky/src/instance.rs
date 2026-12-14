//! 한 번만 뜨기: 이미 떠 있으면 할 일(새 쪽지, 보이기)을 그쪽에 넘기고 끝낸다.
//!
//! 떠 있는 쪽은 이 PC 안에서만 받는 TCP 자리(127.0.0.1)를 열고, 그 번호를 `local/sticky.port`에 적어 둔다.
//! 받는 말은 `show`·`new`·`today` 한 낱말뿐이다(다른 것은 버린다).

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

pub const WORDS: &[&str] = &["show", "new", "today"];

fn port_file() -> PathBuf {
    suite_core::SuitePaths::get().local_dir().join("sticky.port")
}

/// 떠 있는 붙임쪽지에 말을 넘긴다. 받았으면 true.
pub fn forward(word: &str) -> bool {
    let Some(port) = std::fs::read_to_string(port_file()).ok().and_then(|s| s.trim().parse::<u16>().ok()) else { return false };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    if writeln!(stream, "{word}").is_err() {
        return false;
    }
    // 받았다는 답("ok")을 기다린다: 다른 프로그램이 그 번호를 쓰고 있을 수도 있다
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).is_ok() && answer.trim() == "ok"
}

/// 말을 받을 자리를 연다.
pub fn listen() -> Option<TcpListener> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    suite_core::fsutil::atomic_write(&port_file(), port.to_string().as_bytes()).ok()?;
    Some(listener)
}

/// 받은 말을 `tx`로 보낸다. 받을 때마다 `wake`를 부른다(창을 깨운다).
pub fn serve(listener: TcpListener, tx: Sender<String>, wake: impl Fn() + Send + 'static) {
    std::thread::Builder::new()
        .name("붙임쪽지 받기".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let word = line.trim();
                if WORDS.contains(&word) {
                    let _ = (&stream).write_all(b"ok\n");
                    if tx.send(word.to_string()).is_err() {
                        break;
                    }
                    wake();
                }
            }
        })
        .ok();
}

/// 끝낼 때 번호 파일을 지운다(다음에 뜨는 것이 헛걸음하지 않게).
pub fn forget() {
    let _ = std::fs::remove_file(port_file());
}
