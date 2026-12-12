//! 공용 작업 바구니 — 모듈 사이에서 "이 파일들 다음 작업에 쓸게"를 주고받는 JSON 목록.
//!
//! 형식(`<root>/basket.json`):
//! ```json
//! { "version": 1,
//!   "items": [ { "path": "C:\\pics\\a.jpg", "added_at": "2026-12-12T10:00:00+09:00", "source": "view" } ] }
//! ```
//! 쓰기는 `basket.lock` 파일로 짧게 잠근 뒤 원자적으로 교체한다.

use crate::{fsutil, SuitePaths};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BasketItem {
    pub path: PathBuf,
    pub added_at: String,
    /// 담은 모듈 id
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Basket {
    pub version: u32,
    pub items: Vec<BasketItem>,
}

impl Default for Basket {
    fn default() -> Self {
        Basket { version: 1, items: vec![] }
    }
}

/// 파일 기반 단기 잠금. Drop 시 해제.
pub struct FileLock(PathBuf);

impl FileLock {
    /// `timeout` 동안 재시도. 30초 넘은 잠금은 비정상 종료로 보고 가져온다.
    pub fn acquire(path: &Path, timeout: Duration) -> Result<FileLock> {
        let start = Instant::now();
        loop {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(_) => return Ok(FileLock(path.to_path_buf())),
                Err(_) => {
                    let stale = std::fs::metadata(path)
                        .and_then(|m| m.modified())
                        .map(|t| SystemTime::now().duration_since(t).unwrap_or_default() > Duration::from_secs(30))
                        .unwrap_or(false);
                    if stale {
                        let _ = std::fs::remove_file(path);
                        continue;
                    }
                    if start.elapsed() > timeout {
                        bail!("잠금 대기 시간 초과: {}", path.display());
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Basket {
    pub fn load() -> Basket {
        fsutil::read_json_or_default(&SuitePaths::get().basket_file())
    }

    /// 잠근 상태에서 읽고-수정하고-쓴다.
    pub fn update<R>(f: impl FnOnce(&mut Basket) -> R) -> Result<R> {
        let paths = SuitePaths::get();
        let _lock = FileLock::acquire(&paths.root.join("basket.lock"), Duration::from_secs(3))?;
        let mut b = Basket::load();
        let r = f(&mut b);
        fsutil::write_json(&paths.basket_file(), &b)?;
        Ok(r)
    }

    /// 파일을 담는다(이미 있는 경로는 건너뜀). 담긴 개수 반환.
    pub fn add(paths: &[PathBuf], source: &str) -> Result<usize> {
        let now = chrono::Local::now().to_rfc3339();
        Basket::update(|b| {
            let mut n = 0;
            for p in paths {
                let p = std::fs::canonicalize(p).map(strip_verbatim).unwrap_or_else(|_| p.clone());
                if !b.items.iter().any(|i| i.path == p) {
                    b.items.push(BasketItem { path: p, added_at: now.clone(), source: source.to_string() });
                    n += 1;
                }
            }
            n
        })
    }

    pub fn remove(paths: &[PathBuf]) -> Result<()> {
        Basket::update(|b| b.items.retain(|i| !paths.contains(&i.path)))
    }

    pub fn clear() -> Result<()> {
        Basket::update(|b| b.items.clear())
    }

    /// 존재하지 않는 파일 정리.
    pub fn prune_missing() -> Result<usize> {
        Basket::update(|b| {
            let before = b.items.len();
            b.items.retain(|i| i.path.exists());
            before - b.items.len()
        })
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.items.iter().map(|i| i.path.clone()).collect()
    }
}

/// Windows canonicalize가 붙이는 `\\?\` 접두사 제거.
pub fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p
    }
}
