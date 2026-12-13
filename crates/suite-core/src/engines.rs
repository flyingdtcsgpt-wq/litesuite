//! 공용 엔진 위치 관리. 엔진은 `<root>/engines/<id>/`에 한 번만 두고 여러 모듈이 같이 쓴다.

use crate::SuitePaths;
use std::path::PathBuf;

/// 엔진을 어디서 받는지
#[derive(Debug, Clone, Copy)]
pub enum Source {
    /// 자동 설치 없음(수동으로 넣거나 OS 패키지 사용)
    Manual,
    /// 고정 주소(.tgz/.zip/.7z)
    Url(&'static str),
    /// GitHub 최신 릴리스 첨부 파일 중 이름이 prefix로 시작하고 suffix로 끝나는 것
    GithubLatest { repo: &'static str, prefix: &'static str, suffix: &'static str },
}

#[derive(Debug, Clone, Copy)]
pub struct EngineDef {
    pub id: &'static str,
    pub name: &'static str,
    pub used_by: &'static str,
    /// 엔진 폴더 안에서 찾을 대표 파일 이름(플랫폼별).
    pub file: &'static str,
    pub source: Source,
    /// 압축 파일 안에서 꺼낼 파일 이름들(폴더 위치와 상관없이 이름으로 찾아 엔진 폴더 바로 아래에 둔다).
    pub members: &'static [&'static str],
    /// 사용자 안내용 출처·라이선스
    pub credit: &'static str,
}

#[cfg(windows)]
pub const PDFIUM: EngineDef = EngineDef {
    id: "pdfium", name: "PDFium (PDF 렌더링)", used_by: "PDF 도구 · 한글 뷰어(PNG 내보내기)",
    file: "pdfium.dll",
    source: Source::Url("https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-win-x64.tgz"),
    members: &["pdfium.dll"],
    credit: "github.com/bblanchon/pdfium-binaries (BSD/Apache-2.0)",
};
#[cfg(target_os = "macos")]
pub const PDFIUM: EngineDef = EngineDef {
    id: "pdfium", name: "PDFium (PDF 렌더링)", used_by: "PDF 도구 · 한글 뷰어(PNG 내보내기)",
    file: "libpdfium.dylib",
    source: Source::Url("https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-mac-arm64.tgz"),
    members: &["libpdfium.dylib"],
    credit: "github.com/bblanchon/pdfium-binaries (BSD/Apache-2.0)",
};
#[cfg(all(unix, not(target_os = "macos")))]
pub const PDFIUM: EngineDef = EngineDef {
    id: "pdfium", name: "PDFium (PDF 렌더링)", used_by: "PDF 도구 · 한글 뷰어(PNG 내보내기)",
    file: "libpdfium.so",
    source: Source::Url("https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-linux-x64.tgz"),
    members: &["libpdfium.so"],
    credit: "github.com/bblanchon/pdfium-binaries (BSD/Apache-2.0)",
};

#[cfg(windows)]
pub const FFMPEG: EngineDef = EngineDef {
    id: "ffmpeg", name: "FFmpeg (미디어 변환)", used_by: "미디어 변환",
    file: "ffmpeg.exe",
    source: Source::Url("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip"),
    members: &["ffmpeg.exe", "ffprobe.exe"],
    credit: "github.com/BtbN/FFmpeg-Builds (GPL)",
};
#[cfg(not(windows))]
pub const FFMPEG: EngineDef = EngineDef {
    id: "ffmpeg", name: "FFmpeg (미디어 변환)", used_by: "미디어 변환",
    file: "ffmpeg",
    source: Source::Manual,
    members: &["ffmpeg", "ffprobe"],
    credit: "OS 패키지(apt/brew install ffmpeg)를 쓰거나 실행 파일을 엔진 폴더에 넣으세요",
};

#[cfg(windows)]
pub const MPV: EngineDef = EngineDef {
    id: "mpv", name: "libmpv (영상 재생)", used_by: "미디어 플레이어",
    file: "libmpv-2.dll",
    source: Source::GithubLatest { repo: "shinchiro/mpv-winbuild-cmake", prefix: "mpv-dev-x86_64-20", suffix: ".7z" },
    members: &["libmpv-2.dll"],
    credit: "github.com/shinchiro/mpv-winbuild-cmake (GPL)",
};
#[cfg(target_os = "macos")]
pub const MPV: EngineDef = EngineDef {
    id: "mpv", name: "libmpv (영상 재생)", used_by: "미디어 플레이어",
    file: "libmpv.2.dylib",
    source: Source::Manual,
    members: &["libmpv.2.dylib"],
    credit: "brew install mpv 로 설치하면 자동으로 찾습니다",
};
#[cfg(all(unix, not(target_os = "macos")))]
pub const MPV: EngineDef = EngineDef {
    id: "mpv", name: "libmpv (영상 재생)", used_by: "미디어 플레이어",
    file: "libmpv.so.2",
    source: Source::Manual,
    members: &["libmpv.so.2"],
    credit: "apt install libmpv2 등 OS 패키지로 설치하면 자동으로 찾습니다",
};

/// OCR(Windows는 기본 Windows 글자 인식을 먼저 쓰므로 선택 사항)
pub const TESSERACT: EngineDef = EngineDef {
    id: "tesseract", name: "Tesseract (글자 인식)", used_by: "화면 캡처 OCR",
    file: if cfg!(windows) { "tesseract.exe" } else { "tesseract" },
    source: Source::Manual,
    members: &[],
    credit: if cfg!(windows) {
        "Windows는 기본 글자 인식을 쓰므로 없어도 됩니다. 쓰려면 UB-Mannheim Tesseract를 설치하세요"
    } else {
        "OS 패키지(apt install tesseract-ocr tesseract-ocr-kor / brew install tesseract tesseract-lang)로 설치"
    },
};

pub const ENGINES: &[EngineDef] = &[PDFIUM, FFMPEG, MPV, TESSERACT];

impl EngineDef {
    pub fn install_dir(&self) -> PathBuf {
        SuitePaths::get().engines_dir().join(self.id)
    }

    pub fn can_download(&self) -> bool {
        !matches!(self.source, Source::Manual)
    }

    /// 엔진 파일 위치: 엔진 폴더 → 실행 폴더 → (ffmpeg) PATH → (mpv) 시스템 라이브러리 폴더.
    pub fn locate(&self) -> Option<PathBuf> {
        self.locate_file(self.file)
    }

    /// 같은 엔진의 다른 파일(예: ffprobe). 대표 파일이 있는 폴더를 먼저 본다.
    pub fn locate_file(&self, file: &str) -> Option<PathBuf> {
        let paths = SuitePaths::get();
        let mut candidates = vec![self.install_dir().join(file), paths.exe_dir.join(file)];
        if self.id == "ffmpeg" || self.id == "tesseract" {
            if let Some(path) = std::env::var_os("PATH") {
                candidates.extend(std::env::split_paths(&path).map(|d| d.join(file)));
            }
        }
        if self.id == "tesseract" {
            for d in [r"C:\Program Files\Tesseract-OCR", r"C:\Program Files (x86)\Tesseract-OCR", "/opt/homebrew/bin", "/usr/local/bin"] {
                candidates.push(PathBuf::from(d).join(file));
            }
        }
        if self.id == "mpv" && cfg!(unix) {
            for d in ["/usr/lib/x86_64-linux-gnu", "/usr/lib64", "/usr/lib", "/usr/local/lib", "/opt/homebrew/lib", "/usr/lib/aarch64-linux-gnu"] {
                candidates.push(PathBuf::from(d).join(file));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }
}

/// ffmpeg 실행 파일
pub fn ffmpeg() -> Option<PathBuf> {
    FFMPEG.locate()
}

/// ffprobe 실행 파일(ffmpeg와 같은 곳)
pub fn ffprobe() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" };
    if let Some(dir) = ffmpeg().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    FFMPEG.locate_file(name)
}
