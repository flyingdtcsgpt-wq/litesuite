//! 일괄 이름 바꾸기: 틀(템플릿) → 찾아 바꾸기 → 대소문자 순서로 새 이름을 만들고,
//! 문제(빈 이름, 쓸 수 없는 글자, 겹침, 이미 있는 파일)를 미리 보여 준 뒤 두 단계로 바꾼다.
//! 바꾼 기록은 `local/dedup/rename-history.json`에 남겨 되돌릴 수 있다.
//!
//! 틀에 쓰는 낱말:
//!   {name} 원래 이름(확장자 빼고)   {n} 번호(시작·간격·자릿수 설정, {n:3}처럼 자릿수 지정 가능)
//!   {date} 수정한 날  {time} 수정한 시각   {taken} 찍은 날(EXIF, 없으면 수정한 날)  {taken_time}
//!   {date:%Y%m%d}처럼 형식을 줄 수 있다(chrono 형식).   {parent} 들어 있는 폴더 이름   {ext} 원래 확장자

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, NaiveDateTime};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Case {
    Keep,
    Lower,
    Upper,
    Title,
}

impl Case {
    pub const ALL: [Case; 4] = [Case::Keep, Case::Lower, Case::Upper, Case::Title];
    pub fn label(self) -> &'static str {
        match self {
            Case::Keep => "그대로",
            Case::Lower => "소문자",
            Case::Upper => "대문자",
            Case::Title => "단어 첫 글자만 대문자",
        }
    }
    fn apply(self, s: &str) -> String {
        match self {
            Case::Keep => s.to_string(),
            Case::Lower => s.to_lowercase(),
            Case::Upper => s.to_uppercase(),
            Case::Title => {
                let mut out = String::with_capacity(s.len());
                let mut start = true;
                for c in s.chars() {
                    if c.is_alphanumeric() {
                        if start {
                            out.extend(c.to_uppercase());
                        } else {
                            out.extend(c.to_lowercase());
                        }
                        start = false;
                    } else {
                        out.push(c);
                        start = true;
                    }
                }
                out
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub template: String,
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub ignore_case: bool,
    pub case: Case,
    pub ext_case: Case,
    /// 확장자를 바꾸려면(비어 있으면 그대로)
    pub new_ext: String,
    pub start: i64,
    pub step: i64,
    /// 0이면 파일 수에 맞춰 자동
    pub pad: usize,
    /// 공백 여러 개를 하나로, 앞뒤 공백 없애기
    pub tidy_spaces: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            template: "{name}".into(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            ignore_case: false,
            case: Case::Keep,
            ext_case: Case::Keep,
            new_ext: String::new(),
            start: 1,
            step: 1,
            pad: 0,
            tidy_spaces: true,
        }
    }
}

/// 파일마다 미리 읽어 두는 정보(EXIF는 느리므로 한 번만)
#[derive(Clone, Debug)]
pub struct Meta {
    pub path: PathBuf,
    pub modified: Option<NaiveDateTime>,
    pub taken: Option<NaiveDateTime>,
}

impl Meta {
    pub fn read(path: &Path) -> Meta {
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok().map(|t| DateTime::<Local>::from(t).naive_local());
        let taken = if suite_core::catalog::IMAGE_EXTS.contains(&suite_core::fsutil::ext_lower(path).as_str()) { exif_taken(path) } else { None };
        Meta { path: path.to_path_buf(), modified, taken }
    }
}

fn exif_taken(path: &Path) -> Option<NaiveDateTime> {
    use exif::{In, Tag, Value};
    let f = std::fs::File::open(path).ok()?;
    let ex = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f)).ok()?;
    for tag in [Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::DateTime] {
        if let Some(field) = ex.get_field(tag, In::PRIMARY) {
            if let Value::Ascii(v) = &field.value {
                if let Some(s) = v.first().and_then(|b| std::str::from_utf8(b).ok()) {
                    if let Ok(t) = NaiveDateTime::parse_from_str(s.trim(), "%Y:%m:%d %H:%M:%S") {
                        return Some(t);
                    }
                }
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    pub from: PathBuf,
    pub to: PathBuf,
    pub problem: Option<String>,
}

impl Planned {
    pub fn changed(&self) -> bool {
        self.from != self.to
    }
    pub fn ok(&self) -> bool {
        self.problem.is_none() && self.changed()
    }
}

/// 틀 안의 `{낱말}` / `{낱말:인자}`를 바꾼다. 모르는 낱말은 그대로 둔다.
fn expand(template: &str, mut f: impl FnMut(&str, Option<&str>) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                let inner = &after[..close];
                let (key, arg) = match inner.split_once(':') {
                    Some((k, a)) => (k, Some(a)),
                    None => (inner, None),
                };
                match f(key.trim(), arg) {
                    Some(v) => out.push_str(&v),
                    None => {
                        out.push('{');
                        out.push_str(inner);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn fmt_date(t: Option<NaiveDateTime>, fmt: &str) -> String {
    use std::fmt::Write;
    let Some(t) = t else { return String::new() };
    let mut s = String::new();
    // 잘못된 형식이면 기본 형식으로
    if write!(s, "{}", t.format(fmt)).is_err() {
        s = t.format("%Y-%m-%d").to_string();
    }
    s
}

/// Windows에서 쓸 수 없는 이름인지(모든 OS에서 같은 규칙을 쓴다: 다른 PC로 옮겨도 안전하게)
pub fn name_problem(name: &str) -> Option<String> {
    if name.trim().is_empty() || name == "." || name == ".." {
        return Some("이름이 비었습니다".into());
    }
    if let Some(c) = name.chars().find(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (*c as u32) < 32) {
        return Some(format!("쓸 수 없는 글자: {}", if (c as u32) < 32 { "제어 문자".to_string() } else { c.to_string() }));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("이름 끝에 점이나 공백을 둘 수 없습니다".into());
    }
    let stem = name.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return Some(format!("Windows 예약 이름: {stem}"));
    }
    if name.len() > 255 {
        return Some("이름이 너무 깁니다".into());
    }
    None
}

/// 정규식 확인(설정 화면에서 오류 표시용)
pub fn compile(rules: &Rules) -> Result<Option<regex::Regex>> {
    if rules.find.is_empty() {
        return Ok(None);
    }
    let pat = if rules.regex { rules.find.clone() } else { regex::escape(&rules.find) };
    let re = regex::RegexBuilder::new(&pat).case_insensitive(rules.ignore_case).build().context("찾을 말(정규식)이 올바르지 않습니다")?;
    Ok(Some(re))
}

/// 새 이름 계획. `files` 순서대로 번호를 매긴다.
pub fn plan(files: &[Meta], rules: &Rules) -> Result<Vec<Planned>> {
    let re = compile(rules)?;
    let pad = if rules.pad > 0 {
        rules.pad
    } else {
        let last = rules.start + rules.step * (files.len() as i64 - 1).max(0);
        last.abs().max(rules.start.abs()).to_string().len()
    };
    let mut out: Vec<Planned> = files
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let p = &m.path;
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let ext = p.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let parent = p.parent().and_then(|d| d.file_name()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let n = rules.start + rules.step * i as i64;
            let mut name = expand(&rules.template, |key, arg| {
                Some(match key {
                    "name" => stem.clone(),
                    "ext" => ext.clone(),
                    "parent" => parent.clone(),
                    "n" => {
                        let w = arg.and_then(|a| a.parse::<usize>().ok()).unwrap_or(pad);
                        if n < 0 {
                            format!("-{:0w$}", -n, w = w)
                        } else {
                            format!("{:0w$}", n, w = w)
                        }
                    }
                    "date" => fmt_date(m.modified, arg.unwrap_or("%Y-%m-%d")),
                    "time" => fmt_date(m.modified, arg.unwrap_or("%H%M%S")),
                    "taken" => fmt_date(m.taken.or(m.modified), arg.unwrap_or("%Y-%m-%d")),
                    "taken_time" => fmt_date(m.taken.or(m.modified), arg.unwrap_or("%H%M%S")),
                    _ => return None,
                })
            });
            if let Some(re) = &re {
                name = re.replace_all(&name, rules.replace.as_str()).into_owned();
            }
            name = rules.case.apply(&name);
            if rules.tidy_spaces {
                name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            }
            let new_ext = if rules.new_ext.trim().is_empty() { ext.clone() } else { rules.new_ext.trim().trim_start_matches('.').to_string() };
            let new_ext = rules.ext_case.apply(&new_ext);
            let file_name = if new_ext.is_empty() { name } else { format!("{name}.{new_ext}") };
            let to = p.with_file_name(&file_name);
            Planned { from: p.clone(), to, problem: name_problem(&file_name) }
        })
        .collect();
    check_conflicts(&mut out);
    Ok(out)
}

/// 대소문자 구분 없이 비교(Windows·macOS 기본 파일 시스템 기준으로 안전하게)
fn fold(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

fn check_conflicts(plan: &mut [Planned]) {
    let sources: HashSet<String> = plan.iter().map(|p| fold(&p.from)).collect();
    let mut count: HashMap<String, usize> = HashMap::new();
    for p in plan.iter() {
        *count.entry(fold(&p.to)).or_default() += 1;
    }
    for p in plan.iter_mut() {
        if p.problem.is_some() || !p.changed() {
            continue;
        }
        let key = fold(&p.to);
        if count[&key] > 1 {
            p.problem = Some("다른 파일과 새 이름이 겹칩니다".into());
        } else if key != fold(&p.from) && !sources.contains(&key) && p.to.exists() {
            p.problem = Some("같은 이름의 파일이 이미 있습니다".into());
        }
    }
    // 바뀌지 않는 파일의 자리를 다른 파일이 차지하려 하면 문제
    let staying: HashSet<String> = plan.iter().filter(|p| !p.ok()).map(|p| fold(&p.from)).collect();
    for p in plan.iter_mut() {
        if p.ok() && fold(&p.to) != fold(&p.from) && staying.contains(&fold(&p.to)) {
            p.problem = Some("바뀌지 않는 파일과 이름이 겹칩니다".into());
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HistoryEntry {
    pub when: String,
    /// (바꾼 뒤, 바꾸기 전)
    pub moves: Vec<(PathBuf, PathBuf)>,
}

fn history_path() -> PathBuf {
    suite_core::paths::SuitePaths::get().local_dir().join("dedup").join("rename-history.json")
}

pub fn history() -> Vec<HistoryEntry> {
    suite_core::fsutil::read_json_or_default(&history_path())
}

fn push_history(moves: Vec<(PathBuf, PathBuf)>) {
    let mut h = history();
    h.push(HistoryEntry { when: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(), moves });
    let keep = h.len().saturating_sub(20);
    h.drain(..keep);
    let path = history_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = suite_core::fsutil::write_json(&path, &h);
}

/// (원래, 새) 쌍들을 두 단계로 옮긴다: 모두 임시 이름으로 → 새 이름으로. 바꿔치기(a↔b)도 된다.
/// 중간에 실패하면 이미 옮긴 것을 되돌린다. 성공한 (새, 원래) 목록을 돌려준다.
fn two_phase(moves: &[(PathBuf, PathBuf)]) -> Result<Vec<(PathBuf, PathBuf)>> {
    let tag = format!("{:x}", std::process::id() ^ (chrono::Utc::now().timestamp_subsec_nanos()));
    let mut temps: Vec<(PathBuf, PathBuf, PathBuf)> = vec![]; // (원래, 임시, 새)
    for (i, (from, to)) in moves.iter().enumerate() {
        let tmp = from.with_file_name(format!(".lsren-{tag}-{i}"));
        if let Err(e) = std::fs::rename(from, &tmp) {
            for (f, t, _) in temps.iter().rev() {
                let _ = std::fs::rename(t, f);
            }
            bail!("{}: {e}", from.display());
        }
        temps.push((from.clone(), tmp, to.clone()));
    }
    let mut done: Vec<usize> = vec![];
    for (i, (_, tmp, to)) in temps.iter().enumerate() {
        let err = if to.exists() { Some("같은 이름의 파일이 생겼습니다".to_string()) } else { std::fs::rename(tmp, to).err().map(|e| e.to_string()) };
        if let Some(e) = err {
            for &j in done.iter().rev() {
                let _ = std::fs::rename(&temps[j].2, &temps[j].1);
            }
            for (f, t, _) in temps.iter().rev() {
                let _ = std::fs::rename(t, f);
            }
            bail!("{}: {e}", to.display());
        }
        done.push(i);
    }
    Ok(temps.into_iter().map(|(f, _, t)| (t, f)).collect())
}

/// 문제 없는 항목만 바꾸고 기록을 남긴다. 바꾼 개수.
pub fn apply(plan: &[Planned]) -> Result<usize> {
    let moves: Vec<(PathBuf, PathBuf)> = plan.iter().filter(|p| p.ok()).map(|p| (p.from.clone(), p.to.clone())).collect();
    if moves.is_empty() {
        return Ok(0);
    }
    let done = two_phase(&moves)?;
    let n = done.len();
    push_history(done);
    Ok(n)
}

/// 마지막 바꾸기를 되돌린다. 되돌린 개수.
pub fn undo_last() -> Result<usize> {
    let mut h = history();
    let Some(last) = h.pop() else { bail!("되돌릴 기록이 없습니다") };
    // 그 뒤에 지워지거나 옮겨진 파일은 건너뛰고, 원래 이름 자리에 다른 파일이 생겼으면 멈춘다
    let moves: Vec<(PathBuf, PathBuf)> = last.moves.iter().filter(|(now, _)| now.exists()).cloned().collect();
    let now_set: HashSet<String> = moves.iter().map(|(n, _)| fold(n)).collect();
    if let Some((_, orig)) = moves.iter().find(|(_, orig)| orig.exists() && !now_set.contains(&fold(orig))) {
        bail!("원래 이름 자리에 다른 파일이 있습니다: {}", orig.display());
    }
    let n = if moves.is_empty() { 0 } else { two_phase(&moves)?.len() };
    let path = history_path();
    let _ = suite_core::fsutil::write_json(&path, &h);
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn meta(p: &str) -> Meta {
        Meta { path: PathBuf::from(p), modified: NaiveDate::from_ymd_opt(2024, 3, 5).unwrap().and_hms_opt(9, 8, 7), taken: None }
    }

    #[test]
    fn templates() {
        let files = vec![meta("/x/photo one.JPG"), meta("/x/b.txt")];
        let r = Rules { template: "{date}_{n} {name}".into(), ..Default::default() };
        let p = plan(&files, &r).unwrap();
        assert_eq!(p[0].to, PathBuf::from("/x/2024-03-05_1 photo one.JPG"));
        assert_eq!(p[1].to, PathBuf::from("/x/2024-03-05_2 b.txt"));
        let r = Rules { template: "여행-{n:3}".into(), start: 9, ext_case: Case::Lower, ..Default::default() };
        let p = plan(&files, &r).unwrap();
        assert_eq!(p[0].to, PathBuf::from("/x/여행-009.jpg"));
        let r = Rules { template: "{taken:%Y%m%d}-{parent}-{unknown}".into(), ..Default::default() };
        assert_eq!(plan(&files, &r).unwrap()[1].to, PathBuf::from("/x/20240305-x-{unknown}.txt"));
        // 자동 자릿수: 1..=12 → 2자리
        let many: Vec<Meta> = (0..12).map(|i| meta(&format!("/y/f{i}.png"))).collect();
        let p = plan(&many, &Rules { template: "{n}".into(), ..Default::default() }).unwrap();
        assert_eq!(p[0].to, PathBuf::from("/y/01.png"));
    }

    #[test]
    fn find_replace_case() {
        let files = vec![meta("/x/IMG_0001 (copy).jpg")];
        let r = Rules { find: " (copy)".into(), ..Default::default() };
        assert_eq!(plan(&files, &r).unwrap()[0].to, PathBuf::from("/x/IMG_0001.jpg"));
        let r = Rules { find: r"img_(\d+).*".into(), replace: "사진$1".into(), regex: true, ignore_case: true, ..Default::default() };
        assert_eq!(plan(&files, &r).unwrap()[0].to, PathBuf::from("/x/사진0001.jpg"));
        let r = Rules { find: "(".into(), regex: true, ..Default::default() };
        assert!(plan(&files, &r).is_err());
        let r = Rules { case: Case::Title, find: "_".into(), replace: " ".into(), ..Default::default() };
        assert_eq!(plan(&files, &r).unwrap()[0].to, PathBuf::from("/x/Img 0001 (Copy).jpg"));
        let r = Rules { new_ext: ".JPEG".into(), ext_case: Case::Lower, ..Default::default() };
        assert_eq!(plan(&files, &r).unwrap()[0].to, PathBuf::from("/x/IMG_0001 (copy).jpeg"));
    }

    #[test]
    fn problems() {
        assert!(name_problem("a:b.txt").is_some());
        assert!(name_problem("con.txt").is_some());
        assert!(name_problem("abc.").is_some());
        assert!(name_problem("보통 이름.txt").is_none());
        let files = vec![meta("/x/a.txt"), meta("/x/b.txt")];
        let p = plan(&files, &Rules { template: "same".into(), ..Default::default() }).unwrap();
        assert!(p.iter().all(|x| x.problem.as_deref() == Some("다른 파일과 새 이름이 겹칩니다")));
    }

    #[test]
    fn apply_swap_and_undo() {
        let d = std::env::temp_dir().join(format!("lite-dedup-ren-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        crate::test_home();
        std::fs::write(d.join("a.txt"), "A").unwrap();
        std::fs::write(d.join("b.txt"), "B").unwrap();
        std::fs::write(d.join("keep.txt"), "K").unwrap();
        // 서로 바꾸기
        let plan = vec![
            Planned { from: d.join("a.txt"), to: d.join("b.txt"), problem: None },
            Planned { from: d.join("b.txt"), to: d.join("a.txt"), problem: None },
        ];
        assert_eq!(apply(&plan).unwrap(), 2);
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "B");
        assert_eq!(std::fs::read_to_string(d.join("b.txt")).unwrap(), "A");
        // 실제 계획: 이미 있는 파일과 겹치면 막는다
        let metas = vec![Meta::read(&d.join("a.txt"))];
        let p = super::plan(&metas, &Rules { template: "keep".into(), ..Default::default() }).unwrap();
        assert_eq!(p[0].problem.as_deref(), Some("같은 이름의 파일이 이미 있습니다"));
        // 번호 붙이기 후 되돌리기
        let metas = vec![Meta::read(&d.join("a.txt")), Meta::read(&d.join("b.txt"))];
        let p = super::plan(&metas, &Rules { template: "문서 {n}".into(), ..Default::default() }).unwrap();
        assert_eq!(apply(&p).unwrap(), 2);
        assert_eq!(std::fs::read_to_string(d.join("문서 1.txt")).unwrap(), "B");
        assert_eq!(undo_last().unwrap(), 2);
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "B");
        assert_eq!(undo_last().unwrap(), 2); // 바꿔치기도 되돌림
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "A");
        assert!(undo_last().is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".lsren")).collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
