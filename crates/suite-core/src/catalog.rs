//! 스위트 14개 모듈의 정의. 허브가 설치·확장자 연결·안내에 사용한다.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area { Core, ViewArchive, Convert, Knowledge }

impl Area {
    pub fn label(self) -> &'static str {
        match self {
            Area::Core => "코어",
            Area::ViewArchive => "열람·압축",
            Area::Convert => "변환·가공",
            Area::Knowledge => "기록·지식",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPolicy { SettingsOnly, Presets, Workspace, None }

impl SyncPolicy {
    pub fn label(self) -> &'static str {
        match self {
            SyncPolicy::SettingsOnly => "설정만 동기화",
            SyncPolicy::Presets => "프리셋 동기화",
            SyncPolicy::Workspace => "열기·닫기·수동 동기화",
            SyncPolicy::None => "동기화 제외",
        }
    }
}

/// 탐색기 우클릭 메뉴 항목.
#[derive(Debug, Clone, Copy)]
pub struct ShellVerb {
    /// 레지스트리 키 이름(영문).
    pub key: &'static str,
    /// 메뉴 표시 이름.
    pub label: &'static str,
    /// 모듈에 넘길 인자(`%1` 앞에 붙음).
    pub args: &'static str,
    /// 이 확장자들에만 표시. 비어 있으면 모든 파일(*)과 폴더에, [`FOLDER_ONLY`]면 폴더와 폴더 안 빈 곳에만 표시.
    pub exts: &'static [&'static str],
}

/// [`ShellVerb::exts`]에 넣는 표시: 폴더를 우클릭했을 때와 폴더 안 빈 곳을 우클릭했을 때만 보인다.
pub const FOLDER_ONLY: &[&str] = &["<folder>"];

#[derive(Debug, Clone, Copy)]
pub struct ModuleDef {
    pub id: &'static str,
    pub exe: &'static str,
    pub name: &'static str,
    pub area: Area,
    /// 구축 단계(1·2·3차).
    pub phase: u8,
    /// 이 저장소에 구현되어 있는지.
    pub implemented: bool,
    pub replaces: &'static str,
    pub summary: &'static str,
    pub sync: SyncPolicy,
    /// 더블클릭 연결 확장자.
    pub open_exts: &'static [&'static str],
    pub verbs: &'static [ShellVerb],
}

pub const ARCHIVE_EXTS: &[&str] = &["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst"];
/// 만화책 묶음(이름만 다른 ZIP·RAR·7Z·TAR). 더블클릭하면 이미지 뷰어가 연다.
pub const COMIC_EXTS: &[&str] = &["cbz", "cbr", "cb7", "cbt"];
/// 압축 도구가 다루는 것 전부: [`ARCHIVE_EXTS`] + [`COMIC_EXTS`].
pub const PACK_EXTS: &[&str] = &["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "cbz", "cbr", "cb7", "cbt"];
pub const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "ico"];
/// 카메라 RAW(소니·캐논·니콘·후지·올림푸스·파나소닉·펜탁스·삼성·라이카·시그마·핫셀블라드·페이즈원 등과 DNG).
pub const RAW_EXTS: &[&str] = &[
    "arw", "srf", "sr2", "cr2", "cr3", "crw", "nef", "nrw", "dng", "raf", "orf", "rw2", "rwl", "pef", "srw", "x3f", "3fr", "fff", "iiq", "erf", "mef", "mos", "mrw", "kdc", "dcr",
];
/// 포토샵(PSD·PSB)과 일러스트레이터(AI).
pub const DESIGN_EXTS: &[&str] = &["psd", "psb", "ai"];
/// 이미지 뷰어가 그림으로 보여 주는 것 전부: [`IMAGE_EXTS`] + [`RAW_EXTS`] + [`DESIGN_EXTS`].
pub const VIEWABLE_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "ico", "arw", "srf", "sr2", "cr2", "cr3", "crw", "nef", "nrw", "dng", "raf", "orf", "rw2", "rwl", "pef", "srw", "x3f", "3fr", "fff",
    "iiq", "erf", "mef", "mos", "mrw", "kdc", "dcr", "psd", "psb", "ai",
];
/// 이미지 뷰어가 더블클릭으로 여는 것: [`VIEWABLE_EXTS`] + [`COMIC_EXTS`].
pub const VIEW_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "ico", "arw", "srf", "sr2", "cr2", "cr3", "crw", "nef", "nrw", "dng", "raf", "orf", "rw2", "rwl", "pef", "srw", "x3f", "3fr", "fff",
    "iiq", "erf", "mef", "mos", "mrw", "kdc", "dcr", "psd", "psb", "ai", "cbz", "cbr", "cb7", "cbt",
];

/// 압축 속 이름이 이미지 뷰어로 볼 수 있는 그림인가(확장자로 본다. RAW·PSD·AI 포함).
/// 맥이 넣는 숨은 짝 파일(`__MACOSX/`, `._이름`)은 그림 확장자여도 아니다.
pub fn is_image_entry(name: &str) -> bool {
    let mut parts = name.split(['/', '\\']).filter(|s| !s.is_empty());
    let Some(last) = parts.next_back() else { return false };
    if last.starts_with("._") || parts.any(|dir| dir == "__MACOSX") {
        return false;
    }
    last.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && VIEWABLE_EXTS.iter().any(|x| x.eq_ignore_ascii_case(ext)))
}

pub const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "avi", "mov", "wmv", "webm", "flv", "m4v", "ts", "mts", "m2ts", "mpg", "mpeg", "3gp", "ogv"];
pub const AUDIO_EXTS: &[&str] = &["mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "ac3", "mka", "aiff"];
pub const MEDIA_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "webm", "flv", "m4v", "ts", "mts", "m2ts", "mpg", "mpeg", "3gp", "ogv", "mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "ac3", "mka", "aiff",
];

pub const MODULES: &[ModuleDef] = &[
    ModuleDef {
        id: "hub", exe: "lite-hub", name: "얇은 허브", area: Area::Core, phase: 1, implemented: true,
        replaces: "-",
        summary: "모듈 설치·제거·업데이트, 확장자 연결, 공용 엔진 관리, 작업 바구니, 동기화",
        sync: SyncPolicy::SettingsOnly, open_exts: &[], verbs: &[],
    },
    ModuleDef {
        id: "zip", exe: "lite-zip", name: "압축 도구", area: Area::ViewArchive, phase: 1, implemented: true,
        replaces: "반디집",
        summary: "ZIP/7Z/TAR 압축·해제(여러 코어), RAR·BZ2·XZ·ZST 해제, 압축 내 미리보기, 암호 압축, 우클릭 메뉴",
        sync: SyncPolicy::Presets, open_exts: ARCHIVE_EXTS,
        verbs: &[
            ShellVerb { key: "LiteSuite.ZipCompress", label: "LiteSuite: ZIP으로 압축", args: "--collect compress", exts: &[] },
            ShellVerb { key: "LiteSuite.ZipExtractHere", label: "LiteSuite: 여기에 풀기", args: "--collect extract-here", exts: PACK_EXTS },
            ShellVerb { key: "LiteSuite.ZipExtractAuto", label: "LiteSuite: 알아서 풀기(폴더 생성)", args: "--collect extract-auto", exts: PACK_EXTS },
        ],
    },
    ModuleDef {
        id: "view", exe: "lite-view", name: "이미지 뷰어", area: Area::ViewArchive, phase: 1, implemented: true,
        replaces: "반디뷰",
        summary: "빠른 열람, 카메라 RAW(소니·캐논·니콘 등)·PSD·AI 보기, 압축 파일·만화책 묶음(ZIP·7Z·RAR·CBZ…) 속 그림을 풀지 않고 보기, EXIF, 회전·자르기, 최적화/PDF/바구니로 보내기",
        sync: SyncPolicy::SettingsOnly, open_exts: VIEW_EXTS,
        verbs: &[ShellVerb { key: "LiteSuite.ViewArchive", label: "LiteSuite: 압축 속 그림 보기", args: "", exts: PACK_EXTS }],
    },
    ModuleDef {
        id: "pdf", exe: "lite-pdf", name: "PDF 뷰어·툴킷", area: Area::ViewArchive, phase: 1, implemented: true,
        replaces: "PDF 뷰어·편집기",
        summary: "열람(PDFium), 병합·분할·순서 변경·회전·삭제, 이미지→PDF, 이미지 추출, 형광펜·펜·도형·글자 주석, 손글씨 서명",
        sync: SyncPolicy::SettingsOnly, open_exts: &["pdf"],
        verbs: &[
            ShellVerb { key: "LiteSuite.PdfFromImages", label: "LiteSuite: 이미지를 PDF로 묶기", args: "--collect img2pdf", exts: IMAGE_EXTS },
            ShellVerb { key: "LiteSuite.PdfMerge", label: "LiteSuite: PDF 병합", args: "--collect merge", exts: &["pdf"] },
        ],
    },
    ModuleDef {
        id: "hwp", exe: "lite-hwp", name: "한글(HWP/HWPX) 뷰어", area: Area::ViewArchive, phase: 2, implemented: true,
        replaces: "한컴 뷰어",
        summary: "HWP·HWPX 보기, 찾기, 텍스트 복사, PDF·PNG·TXT로 내보내기 (편집 없음)",
        sync: SyncPolicy::None, open_exts: &["hwp", "hwpx"], verbs: &[],
    },
    ModuleDef {
        id: "player", exe: "lite-player", name: "미디어 플레이어", area: Area::ViewArchive, phase: 2, implemented: true,
        replaces: "곰플레이어",
        summary: "영상·음악 재생, 재생 목록, 자막 불러오기·싱크, 구간 반복, 배속, 장면 저장, 이어 보기 (libmpv 엔진)",
        sync: SyncPolicy::SettingsOnly, open_exts: MEDIA_EXTS,
        verbs: &[ShellVerb { key: "LiteSuite.Player", label: "LiteSuite: 플레이어로 재생", args: "--collect gui", exts: MEDIA_EXTS }],
    },
    ModuleDef {
        id: "find", exe: "lite-find", name: "파일 검색", area: Area::ViewArchive, phase: 3, implemented: true,
        replaces: "Everything",
        summary: "PC의 모든 파일·폴더를 이름으로 바로 찾기(치는 대로 결과), 초성·와일드카드·크기·날짜 조건, 휴지통에 있는 것도 찾아 되살리기",
        sync: SyncPolicy::SettingsOnly, open_exts: &[],
        verbs: &[ShellVerb { key: "LiteSuite.FindHere", label: "LiteSuite: 이 폴더에서 찾기", args: "", exts: FOLDER_ONLY }],
    },
    ModuleDef {
        id: "imgopt", exe: "lite-imgopt", name: "이미지 변환·최적화", area: Area::Convert, phase: 1, implemented: true,
        replaces: "이미지 변환기",
        summary: "WebP/JPG/PNG 일괄 변환, 리사이즈, 용량 압축, 워터마크, 메타데이터 제거",
        sync: SyncPolicy::Presets, open_exts: &[],
        verbs: &[ShellVerb { key: "LiteSuite.ImgOpt", label: "LiteSuite: 이미지 최적화", args: "--collect gui", exts: IMAGE_EXTS }],
    },
    ModuleDef {
        id: "media", exe: "lite-media", name: "미디어 변환·빠른 컷편집", area: Area::Convert, phase: 2, implemented: true,
        replaces: "샤나인코더 등",
        summary: "포맷·용량 변환, 무손실 자르기·이어붙이기, 음량 평준화·잡음 제거, 오디오 추출, GIF (FFmpeg 엔진)",
        sync: SyncPolicy::Presets, open_exts: &[],
        verbs: &[ShellVerb { key: "LiteSuite.Media", label: "LiteSuite: 미디어 변환", args: "--collect gui", exts: MEDIA_EXTS }],
    },
    ModuleDef {
        id: "capture", exe: "lite-capture", name: "화면 캡처·OCR", area: Area::Convert, phase: 3, implemented: true,
        replaces: "알캡처",
        summary: "영역·창·전체·스크롤 캡처, 펜·도형·화살표·글자·번호·모자이크·자르기, 클립보드·저장, 화면 글자 읽기(OCR)",
        sync: SyncPolicy::SettingsOnly, open_exts: &[],
        verbs: &[ShellVerb { key: "LiteSuite.Annotate", label: "LiteSuite: 표시·모자이크 넣기", args: "", exts: IMAGE_EXTS }],
    },
    ModuleDef {
        id: "dedup", exe: "lite-dedup", name: "중복 파일·일괄 정리기", area: Area::Convert, phase: 3, implemented: true,
        replaces: "중복 파일 찾기 도구",
        summary: "내용이 같은 파일·비슷한 이미지 찾아 휴지통으로, 일괄 이름 바꾸기(번호·날짜·찍은 날·정규식, 되돌리기)",
        sync: SyncPolicy::Presets, open_exts: &[],
        verbs: &[
            ShellVerb { key: "LiteSuite.Dedup", label: "LiteSuite: 중복 파일 찾기", args: "--collect dups", exts: &[] },
            ShellVerb { key: "LiteSuite.Rename", label: "LiteSuite: 이름 일괄 바꾸기", args: "--collect rename", exts: &[] },
        ],
    },
    ModuleDef {
        id: "memo", exe: "lite-memo", name: "초경량 메모장", area: Area::Knowledge, phase: 1, implemented: true,
        replaces: "메모장",
        summary: "바로 뜨는 평문·마크다운 메모 — 그림·스케치·할 일·계산, 스크래치패드, 워크스페이스 폴더 공유",
        sync: SyncPolicy::Workspace, open_exts: &["md", "txt"], verbs: &[],
    },
    ModuleDef {
        id: "sticky", exe: "lite-sticky", name: "붙임쪽지", area: Area::Knowledge, phase: 3, implemented: true,
        replaces: "스티커 메모",
        summary: "바탕화면에 붙여 두는 색 쪽지 — 맨 위·맨 아래 고정, 할 일·계산·그림, 오늘 일정 쪽지, 메모장과 같은 폴더",
        sync: SyncPolicy::Workspace, open_exts: &[], verbs: &[],
    },
    ModuleDef {
        id: "workspace", exe: "lite-workspace", name: "통합 로컬 워크스페이스", area: Area::Knowledge, phase: 2, implemented: true,
        replaces: "노션·다이어리·투두·마인드맵·가계부",
        summary: "문서(위키 링크·할 일)·달력(일정·반복·일기)·마인드맵·가계부 — 메모장과 같은 폴더, 평문 파일",
        sync: SyncPolicy::Workspace, open_exts: &[], verbs: &[],
    },
];

pub fn find(id: &str) -> Option<&'static ModuleDef> {
    MODULES.iter().find(|m| m.id == id)
}

impl ModuleDef {
    /// 플랫폼 확장자가 붙은 실행 파일 이름.
    pub fn exe_file(&self) -> String {
        format!("{}{}", self.exe, std::env::consts::EXE_SUFFIX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_extension_lists_stay_in_step() {
        let join = |a: &[&'static str], b: &[&'static str]| a.iter().chain(b).copied().collect::<Vec<_>>();
        assert_eq!(PACK_EXTS, join(ARCHIVE_EXTS, COMIC_EXTS));
        assert_eq!(VIEWABLE_EXTS, join(&join(IMAGE_EXTS, RAW_EXTS), DESIGN_EXTS));
        assert_eq!(VIEW_EXTS, join(VIEWABLE_EXTS, COMIC_EXTS));
        assert_eq!(MEDIA_EXTS, join(VIDEO_EXTS, AUDIO_EXTS));
    }

    #[test]
    fn pictures_inside_archives() {
        assert!(is_image_entry("1권/003.JPG") && is_image_entry("표지.png") && is_image_entry("a\\b\\c.webp"));
        assert!(is_image_entry("여행/DSC0001.ARW") && is_image_entry("시안.psd") && is_image_entry("로고.ai"));
        assert!(!is_image_entry("__MACOSX/1권/._003.jpg") && !is_image_entry("1권/._003.jpg"));
        assert!(!is_image_entry("읽어보세요.txt") && !is_image_entry("") && !is_image_entry("/") && !is_image_entry("jpg") && !is_image_entry("1권/.jpg"));
    }

    #[test]
    fn ids_and_menu_keys_are_unique() {
        let mut ids: Vec<&str> = MODULES.iter().map(|m| m.id).collect();
        let mut keys: Vec<&str> = MODULES.iter().flat_map(|m| m.verbs.iter().map(|v| v.key)).collect();
        let (n_ids, n_keys) = (ids.len(), keys.len());
        ids.sort();
        ids.dedup();
        keys.sort();
        keys.dedup();
        assert_eq!((ids.len(), keys.len()), (n_ids, n_keys));
    }
}
