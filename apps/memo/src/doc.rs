//! 문서 하나의 읽기/쓰기: 인코딩(UTF-8/BOM/CP949)과 줄바꿈(CRLF) 보존, 외부 변경 감지.

use anyhow::{Context, Result};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding { Utf8, Utf8Bom, Cp949 }

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 BOM",
            Encoding::Cp949 => "CP949",
        }
    }
}

pub struct Doc {
    pub path: PathBuf,
    pub text: String,
    pub encoding: Encoding,
    pub crlf: bool,
    /// 마지막으로 읽거나 쓴 디스크 내용의 해시
    pub disk_hash: u64,
    /// 마지막으로 저장된 텍스트의 해시(편집 여부 판단)
    pub saved_hash: u64,
}

pub fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

fn hash_str(s: &str) -> u64 {
    hash_bytes(s.as_bytes())
}

pub fn decode(bytes: &[u8]) -> (String, Encoding, bool) {
    let (text, enc) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (String::from_utf8_lossy(rest).into_owned(), Encoding::Utf8Bom)
    } else {
        match std::str::from_utf8(bytes) {
            Ok(s) => (s.to_string(), Encoding::Utf8),
            Err(_) => (encoding_rs::EUC_KR.decode(bytes).0.into_owned(), Encoding::Cp949),
        }
    };
    let crlf = text.contains("\r\n");
    (if crlf { text.replace("\r\n", "\n") } else { text }, enc, crlf)
}

pub fn encode(text: &str, enc: Encoding, crlf: bool) -> Vec<u8> {
    let text = if crlf { text.replace('\n', "\r\n") } else { text.to_string() };
    match enc {
        Encoding::Utf8 => text.into_bytes(),
        Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
        Encoding::Cp949 => encoding_rs::EUC_KR.encode(&text).0.into_owned(),
    }
}

impl Doc {
    pub fn open(path: &Path) -> Result<Doc> {
        let bytes = if path.exists() { std::fs::read(path).with_context(|| format!("읽기 실패: {}", path.display()))? } else { vec![] };
        let (text, encoding, crlf) = decode(&bytes);
        let saved_hash = hash_str(&text);
        Ok(Doc { path: path.to_path_buf(), text, encoding, crlf, disk_hash: hash_bytes(&bytes), saved_hash })
    }

    pub fn dirty(&self) -> bool {
        hash_str(&self.text) != self.saved_hash
    }

    /// 디스크 내용이 마지막으로 읽거나 쓴 뒤 바뀌었는지(동기화·다른 프로그램).
    pub fn changed_on_disk(&self) -> bool {
        match std::fs::read(&self.path) {
            Ok(b) => hash_bytes(&b) != self.disk_hash,
            Err(_) => false,
        }
    }

    pub fn save(&mut self) -> Result<()> {
        let bytes = encode(&self.text, self.encoding, self.crlf);
        suite_core::fsutil::atomic_write(&self.path, &bytes)?;
        self.disk_hash = hash_bytes(&bytes);
        self.saved_hash = hash_str(&self.text);
        Ok(())
    }

    /// 내 편집본을 `이름 (내 사본).md`로 따로 저장하고 디스크 내용을 다시 읽는다.
    pub fn save_copy_and_reload(&mut self) -> Result<PathBuf> {
        let stem = self.path.file_stem().unwrap_or_default().to_string_lossy();
        let ext = self.path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let copy = suite_core::fsutil::unique_path(&self.path.with_file_name(format!("{stem} (내 사본){ext}")));
        suite_core::fsutil::atomic_write(&copy, &encode(&self.text, self.encoding, self.crlf))?;
        *self = Doc::open(&self.path)?;
        Ok(copy)
    }

    pub fn reload(&mut self) -> Result<()> {
        *self = Doc::open(&self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_encodings() {
        for (enc, crlf) in [(Encoding::Utf8, false), (Encoding::Utf8Bom, true), (Encoding::Cp949, true)] {
            let bytes = encode("가나다\n둘째 줄", enc, crlf);
            let (t, e, c) = decode(&bytes);
            assert_eq!((t.as_str(), e, c), ("가나다\n둘째 줄", enc, crlf));
        }
    }

    #[test]
    fn detects_external_change() {
        let p = std::env::temp_dir().join(format!("memo-{}.md", std::process::id()));
        std::fs::write(&p, "a").unwrap();
        let mut d = Doc::open(&p).unwrap();
        assert!(!d.changed_on_disk());
        std::fs::write(&p, "b").unwrap();
        assert!(d.changed_on_disk());
        d.text = "mine".into();
        let copy = d.save_copy_and_reload().unwrap();
        assert_eq!(d.text, "b");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "mine");
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&copy);
    }
}
