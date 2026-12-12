//! 공용 엔진 위치 관리. 엔진은 `<root>/engines/<id>/`에 한 번만 두고 여러 모듈이 같이 쓴다.

use crate::SuitePaths;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy)]
pub struct EngineDef {
    pub id: &'static str,
    pub name: &'static str,
    pub used_by: &'static str,
    /// 엔진 폴더 안에서 찾을 파일 이름(플랫폼별).
    pub file: &'static str,
    /// 자동 내려받기 주소(tgz). 없으면 수동 설치 안내.
    pub download: Option<&'static str>,
    /// tgz 안에서 꺼낼 파일 경로.
    pub archive_member: &'static str,
}

#[cfg(windows)]
pub const PDFIUM: EngineDef = EngineDef {
    id: "pdfium", name: "PDFium (PDF 렌더링)", used_by: "PDF 뷰어",
    file: "pdfium.dll",
    download: Some("https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-win-x64.tgz"),
    archive_member: "bin/pdfium.dll",
};
#[cfg(target_os = "macos")]
pub const PDFIUM: EngineDef = EngineDef {
    id: "pdfium", name: "PDFium (PDF 렌더링)", used_by: "PDF 뷰어",
    file: "libpdfium.dylib",
    download: Some("https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-mac-arm64.tgz"),
    archive_member: "lib/libpdfium.dylib",
};
#[cfg(all(unix, not(target_os = "macos")))]
pub const PDFIUM: EngineDef = EngineDef {
    id: "pdfium", name: "PDFium (PDF 렌더링)", used_by: "PDF 뷰어",
    file: "libpdfium.so",
    download: Some("https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-linux-x64.tgz"),
    archive_member: "lib/libpdfium.so",
};

pub const FFMPEG: EngineDef = EngineDef {
    id: "ffmpeg", name: "FFmpeg (미디어 변환)", used_by: "미디어 플레이어·변환 (2차)",
    file: if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" },
    download: None,
    archive_member: "",
};

pub const ENGINES: &[EngineDef] = &[PDFIUM, FFMPEG];

impl EngineDef {
    pub fn install_dir(&self) -> PathBuf {
        SuitePaths::get().engines_dir().join(self.id)
    }

    /// 엔진 파일 위치: 엔진 폴더 → 실행 폴더 → (ffmpeg만) PATH.
    pub fn locate(&self) -> Option<PathBuf> {
        let paths = SuitePaths::get();
        let mut candidates = vec![self.install_dir().join(self.file), paths.exe_dir.join(self.file)];
        if self.id == "ffmpeg" {
            if let Some(path) = std::env::var_os("PATH") {
                candidates.extend(std::env::split_paths(&path).map(|d| d.join(self.file)));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }
}
