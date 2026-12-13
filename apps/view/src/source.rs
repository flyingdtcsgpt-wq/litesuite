//! 볼 그림 하나가 어디에 있는지: 파일이거나, 압축 파일 속 항목.
//!
//! 압축 파일은 풀지 않고 연다. 안의 그림들을 폴더처럼 이름순으로 늘어놓고, 볼 때마다 그 항목만 꺼내 읽는다
//! (앞에서부터 풀어야 하는 솔리드 압축은 [`suite_archive::Reader`]가 풀던 자리를 기억한다).

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use suite_core::catalog::{is_image_entry, DESIGN_EXTS, PACK_EXTS, RAW_EXTS, VIEWABLE_EXTS};
use suite_core::fsutil;

/// 열어 둔 압축 파일 하나.
pub struct Pack {
    /// 프로그램 안에서 압축 파일을 구별하는 번호(같은 파일을 다시 열면 새 번호)
    pub id: u64,
    pub path: PathBuf,
    pub reader: suite_archive::Reader,
}

impl Pack {
    pub fn file_name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }
}

#[derive(Clone)]
pub enum Src {
    File(PathBuf),
    /// 압축 파일 속 항목(`index`는 압축 파일 목록에서의 자리)
    Entry { pack: Arc<Pack>, index: usize },
}

impl PartialEq for Src {
    fn eq(&self, other: &Src) -> bool {
        match (self, other) {
            (Src::File(a), Src::File(b)) => a == b,
            (Src::Entry { pack: a, index: i }, Src::Entry { pack: b, index: j }) => a.id == b.id && i == j,
            _ => false,
        }
    }
}
impl Eq for Src {}

impl Hash for Src {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Src::File(p) => p.hash(state),
            Src::Entry { pack, index } => (pack.id, index).hash(state),
        }
    }
}

impl Src {
    /// 압축 파일 속 전체 경로(`1권/003.jpg`). 파일이면 None.
    pub fn inner_path(&self) -> Option<&str> {
        match self {
            Src::File(_) => None,
            Src::Entry { pack, index } => pack.reader.entries().get(*index).map(|e| e.name.as_str()),
        }
    }

    /// 화면에 보일 이름(폴더 부분 제외).
    pub fn name(&self) -> String {
        match self {
            Src::File(p) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            Src::Entry { .. } => {
                let full = self.inner_path().unwrap_or_default();
                full.rsplit(['/', '\\']).next().unwrap_or(full).to_string()
            }
        }
    }

    /// 어디에 들어 있는지: 파일이면 폴더, 압축 속이면 `묶음.zip › 1권`.
    pub fn place(&self) -> String {
        match self {
            Src::File(p) => p.parent().map(|d| d.display().to_string()).unwrap_or_default(),
            Src::Entry { pack, .. } => {
                let full = self.inner_path().unwrap_or_default();
                match full.rsplit_once(['/', '\\']) {
                    Some((dir, _)) if !dir.is_empty() => format!("{} › {}", pack.file_name(), dir.replace('\\', "/")),
                    _ => pack.file_name(),
                }
            }
        }
    }

    pub fn file(&self) -> Option<&PathBuf> {
        match self {
            Src::File(p) => Some(p),
            Src::Entry { .. } => None,
        }
    }

    pub fn pack(&self) -> Option<&Arc<Pack>> {
        match self {
            Src::File(_) => None,
            Src::Entry { pack, .. } => Some(pack),
        }
    }

    /// 탐색기에서 보여 줄 실제 파일(압축 속이면 그 압축 파일).
    pub fn real_file(&self) -> &Path {
        match self {
            Src::File(p) => p,
            Src::Entry { pack, .. } => &pack.path,
        }
    }
}

/// 그림을 읽는 방법이 갈리는 종류(확장자로 본다).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// JPG·PNG 등 보통 그림
    Image,
    /// 카메라 RAW
    Raw,
    /// 포토샵(PSD·PSB)
    Psd,
    /// 일러스트레이터
    Ai,
}

impl Kind {
    pub fn of_ext(ext: &str) -> Kind {
        let ext = ext.to_ascii_lowercase();
        match ext.as_str() {
            "ai" => Kind::Ai,
            e if DESIGN_EXTS.contains(&e) => Kind::Psd,
            e if RAW_EXTS.contains(&e) => Kind::Raw,
            _ => Kind::Image,
        }
    }
}

impl Src {
    /// 소문자 확장자.
    pub fn ext(&self) -> String {
        let name = self.name();
        name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
    }

    pub fn kind(&self) -> Kind {
        Kind::of_ext(&self.ext())
    }
}

/// 이미지 뷰어가 그림으로 보여 주는 파일인가(RAW·PSD·AI 포함).
pub fn is_image(p: &Path) -> bool {
    VIEWABLE_EXTS.contains(&fsutil::ext_lower(p).as_str())
}

/// 확장자로 본 압축 파일(만화책 묶음 포함).
pub fn is_archive_name(p: &Path) -> bool {
    PACK_EXTS.contains(&fsutil::ext_lower(p).as_str())
}

/// 뷰어가 열 수 있는 압축 파일인가. 확장자가 낯설면 내용 앞머리로 판단한다.
pub fn is_archive(p: &Path) -> bool {
    p.is_file() && !is_image(p) && (is_archive_name(p) || suite_archive::detect(p).is_some())
}

/// 압축 속 경로를 폴더 단위로 나눠 자연 정렬("2권" < "10권", "p2" < "p10").
fn path_cmp(a: &str, b: &str) -> Ordering {
    let mut x = a.split(['/', '\\']).filter(|s| !s.is_empty());
    let mut y = b.split(['/', '\\']).filter(|s| !s.is_empty());
    loop {
        match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(p), Some(q)) => match fsutil::natural_cmp(p, q) {
                Ordering::Equal => {}
                other => return other,
            },
        }
    }
}

/// 압축 파일을 열어 그 안의 그림들을 보는 순서로 돌려준다. 그림이 없어도 연 것으로 본다(빈 목록).
pub fn open_pack(path: &Path, password: Option<&str>) -> anyhow::Result<(Arc<Pack>, Vec<Src>)> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let reader = suite_archive::Reader::open(path, password)?;
    let entries = reader.entries();
    let mut images: Vec<usize> = (0..entries.len()).filter(|&i| !entries[i].is_dir && is_image_entry(&entries[i].name)).collect();
    images.sort_by(|&a, &b| path_cmp(&entries[a].name, &entries[b].name).then(a.cmp(&b)));
    // 앞에서부터 풀어야 하는 압축이면, 지나가는 길에 만나는 그림들을 간직해 두게 한다
    reader.keep(images.iter().copied());
    let pack = Arc::new(Pack { id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed), path: path.to_path_buf(), reader });
    let list = images.into_iter().map(|index| Src::Entry { pack: pack.clone(), index }).collect();
    Ok((pack, list))
}

/// 같은 폴더의 압축 파일들(자연 정렬). 이전·다음 압축 파일로 넘어갈 때 쓴다.
pub fn sibling_archives(path: &Path) -> Vec<PathBuf> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fsutil::list_files_with_ext(dir, PACK_EXTS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_filtered_and_ordered_like_a_folder() {
        assert!(is_image_entry("1권/003.JPG") && is_image_entry("표지.png"));
        assert!(!is_image_entry("__MACOSX/1권/._003.jpg") && !is_image_entry("1권/._003.jpg"));
        assert!(!is_image_entry("읽어보세요.txt") && !is_image_entry("") && !is_image_entry("/"));

        let mut names = vec!["10권/p1.jpg", "2권/p10.jpg", "2권/p2.jpg", "표지.jpg", "2권/부록/a.jpg", "1.jpg"];
        names.sort_by(|a, b| path_cmp(a, b));
        assert_eq!(names, ["1.jpg", "2권/p2.jpg", "2권/p10.jpg", "2권/부록/a.jpg", "10권/p1.jpg", "표지.jpg"]);
        assert_eq!(path_cmp("a\\b.jpg", "a/b.jpg"), Ordering::Equal);
    }
}
