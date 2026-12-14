//! 워크스페이스 폴더 규칙과 파일 다루기.
//!
//! 모든 데이터는 사람이 읽을 수 있는 평문 파일이다(메모장·다른 편집기로도 열 수 있음).
//! - 문서: 폴더 아무 곳의 `.md`/`.txt` (특수 폴더 제외)
//! - `일기/YYYY/YYYY-MM-DD.md`
//! - `일정/YYYY-MM.md` (한 줄에 일정 하나), `일정/반복.md`
//! - `마인드맵/*.md` (제목 + 들여쓴 목록)
//! - `가계부/YYYY-MM.csv` (UTF-8 BOM, 엑셀로 열림)
//!
//! 달마다 파일을 나눠 두 기기에서 동시에 고쳐도 충돌 범위가 작다. 충돌이 나면 동기화가
//! `이름 (충돌 사본 기기 날짜).확장자`를 남기고, 여기서 줄 단위로 합칠 수 있다.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use suite_core::{fsutil, SuitePaths};

pub const DIARY: &str = "일기";
pub const EVENTS: &str = suite_core::schedule::EVENTS;
pub const MINDMAP: &str = "마인드맵";
pub const LEDGER: &str = "가계부";
pub const SPECIAL: &[&str] = &[DIARY, EVENTS, MINDMAP, LEDGER];

const CONFLICT_MARK: &str = " (충돌 사본 ";

pub fn is_hidden(p: &Path, root: &Path) -> bool {
    p.strip_prefix(root)
        .map(|r| r.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')))
        .unwrap_or(false)
}

/// 동기화가 남긴 충돌 사본인지.
pub fn is_conflict_copy(p: &Path) -> bool {
    p.file_stem().is_some_and(|s| s.to_string_lossy().contains(CONFLICT_MARK))
}

/// 충돌 사본의 원본 경로.
pub fn conflict_original(p: &Path) -> Option<PathBuf> {
    let stem = p.file_stem()?.to_string_lossy().into_owned();
    let i = stem.find(CONFLICT_MARK)?;
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    Some(p.with_file_name(format!("{}{ext}", &stem[..i])))
}

/// 폴더 안의 충돌 사본들(하위 폴더 포함).
pub fn conflict_copies(dir: &Path) -> Vec<PathBuf> {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && is_conflict_copy(e.path()))
        .map(|e| e.into_path())
        .collect()
}

/// 줄 단위 합치기: 원본 순서를 유지하고, 사본에만 있는 줄을 그 앞 줄 뒤에 끼워 넣는다.
/// (같은 줄은 한 번만) — 일정·가계부·할 일 목록처럼 "한 줄 = 한 항목"인 파일에 알맞다.
pub fn merge_lines(original: &str, copy: &str) -> String {
    let orig: Vec<&str> = original.lines().collect();
    let mut out: Vec<String> = orig.iter().map(|s| s.to_string()).collect();
    let mut seen: std::collections::HashSet<&str> = orig.iter().copied().collect();
    // 사본의 각 줄에 대해, 바로 앞(사본 기준) 줄이 결과의 어디에 있는지 찾아 그 뒤에 넣는다
    let mut anchor: Option<usize> = None;
    for line in copy.lines() {
        if seen.contains(line) {
            anchor = out.iter().rposition(|l| l == line);
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let at = anchor.map(|a| a + 1).unwrap_or(out.len());
        out.insert(at, line.to_string());
        anchor = Some(at);
        seen.insert(line);
    }
    let mut s = out.join("\n");
    if original.ends_with('\n') || original.is_empty() {
        s.push('\n');
    }
    s
}

/// 충돌 사본을 원본에 합치고 사본은 보관함으로 옮긴다. 합친 원본 경로를 돌려준다.
pub fn resolve_by_merge(copy: &Path) -> Result<PathBuf> {
    let orig = conflict_original(copy).context("충돌 사본 이름이 아닙니다")?;
    let a = read_text(&orig).unwrap_or_default();
    let b = read_text(copy)?;
    let merged = merge_lines(&a, &b);
    write_text(&orig, &merged)?;
    move_to_trash(copy)?;
    Ok(orig)
}

/// 충돌 사본을 버림(보관함으로).
pub fn discard(copy: &Path) -> Result<()> {
    move_to_trash(copy)
}

pub fn move_to_trash(p: &Path) -> Result<()> {
    let trash = SuitePaths::get().trash_dir().join("workspace");
    std::fs::create_dir_all(&trash)?;
    let dst = fsutil::unique_path(&trash.join(p.file_name().unwrap_or_default()));
    if std::fs::rename(p, &dst).is_err() {
        // 다른 드라이브면 복사 후 삭제
        if p.is_dir() {
            anyhow::bail!("폴더를 보관함으로 옮기지 못했습니다: {}", p.display());
        }
        std::fs::copy(p, &dst)?;
        std::fs::remove_file(p)?;
    }
    Ok(())
}

/// UTF-8(BOM 허용)/CP949 텍스트 읽기. 줄바꿈은 `\n`으로 맞춘다.
pub fn read_text(p: &Path) -> Result<String> {
    let bytes = std::fs::read(p).with_context(|| format!("읽기 실패: {}", p.display()))?;
    Ok(suite_core::textdoc::decode(&bytes).0)
}

/// UTF-8로 원자적 저장(임시 파일 → 바꾸기).
pub fn write_text(p: &Path, text: &str) -> Result<()> {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    fsutil::atomic_write(p, text.as_bytes())
}

/// 할 일 줄의 체크 상태를 뒤집는다(그 줄이 `raw` 그대로일 때만).
pub fn toggle_task_line(path: &Path, line_no: usize, raw: &str) -> Result<()> {
    let text = read_text(path)?;
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let Some(line) = lines.get_mut(line_no) else { anyhow::bail!("문서가 바뀌었습니다. 다시 시도하세요") };
    if line != raw {
        anyhow::bail!("문서가 바뀌었습니다. 다시 시도하세요");
    }
    *line = if line.contains("[ ]") { line.replacen("[ ]", "[x]", 1) } else { line.replacen("[x]", "[ ]", 1).replacen("[X]", "[ ]", 1) };
    let mut out = lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    write_text(path, &out)
}

/// 파일 수정 시각(변경 감지용).
pub fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// 이름으로 쓸 수 없는 글자를 고친다.
pub fn clean_name(name: &str) -> String {
    suite_core::settings::sanitize_name(name.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_names() {
        let p = Path::new("/w/일정/2026-12 (충돌 사본 PC-A 2026-12-12 101010).md");
        assert!(is_conflict_copy(p));
        assert_eq!(conflict_original(p).unwrap(), Path::new("/w/일정/2026-12.md"));
        assert!(!is_conflict_copy(Path::new("/w/a.md")));
    }

    #[test]
    fn merge_keeps_both_sides() {
        let a = "h\n1\n2\n4\n";
        let b = "h\n1\n2\n3\n4\n5\n";
        assert_eq!(merge_lines(a, b), "h\n1\n2\n3\n4\n5\n");
        // 서로 다른 곳에 추가
        let a = "h\nA\nB\n";
        let b = "h\nX\nA\nB\nY\n";
        assert_eq!(merge_lines(a, b), "h\nX\nA\nB\nY\n");
        // 같은 줄은 한 번만
        assert_eq!(merge_lines("a\nb\n", "a\nb\n"), "a\nb\n");
    }
}
