//! 검색어 읽기.
//!
//! ```text
//! 보고서 2024          두 낱말이 모두 들어 있는 이름(순서 무관)
//! "최종 보고서"        빈칸까지 그대로
//! hwp|pdf             둘 중 하나(빈칸으로 띄운 `a | b`도 같다)
//! !임시                들어 있지 않은 것
//! *.hwp  보고서?.txt   * 아무 글자들, ? 한 글자 — 이름 전체가 맞아야 한다
//! 문서\  사진\여름      경로 구분자가 있으면 경로에서 찾는다(끝이 구분자면 그 폴더 안의 것 전부)
//! ㅎㄱ                 초성(한글, 학교 …)
//! ext:jpg;png  size:>10mb  size:1mb..2mb  date:today  date:2024-05  date:>2024
//! file:  folder:  trash:  path:글  name:글  case:Abc
//! ```
//!
//! 한글 이름도 쓸 수 있다: `확장자:` `크기:` `날짜:` `파일:` `폴더:` `휴지통:` `경로:` `이름:` `대소문자:`

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone};

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// 이름(또는 경로)에서 찾을 글. `case`·`path`가 None이면 창의 설정을 따른다.
    Text { text: String, case: Option<bool>, path: Option<bool> },
    /// 확장자(점 없이) 중 하나
    Ext(Vec<String>),
    /// 크기 범위(양 끝 포함)
    Size(u64, u64),
    /// 수정한 때의 범위(유닉스 초, 끝은 포함하지 않음)
    Date(i64, i64),
    File,
    Dir,
    Trash,
    Not(Box<Node>),
    All(Vec<Node>),
    Any(Vec<Node>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    /// 조건들(모두 맞아야 한다). 비어 있으면 전부.
    pub all: Vec<Node>,
    /// 읽지 못한 부분에 대한 안내
    pub warnings: Vec<String>,
}

enum Tok {
    Word { text: String, quoted: bool },
    Or,
}

fn tokens(q: &str) -> Vec<Tok> {
    let mut out = vec![];
    let mut cur: Option<(String, bool)> = None;
    let mut in_quote = false;
    for c in q.chars() {
        if c == '"' {
            in_quote = !in_quote;
            // 따옴표로 시작하는 낱말은 !나 ext: 같은 표시를 글자 그대로 본다
            cur.get_or_insert_with(|| (String::new(), true));
        } else if in_quote {
            cur.get_or_insert_with(|| (String::new(), true)).0.push(c);
        } else if c.is_whitespace() || c == '|' {
            if let Some((text, quoted)) = cur.take() {
                out.push(Tok::Word { text, quoted });
            }
            if c == '|' {
                out.push(Tok::Or);
            }
        } else {
            cur.get_or_insert_with(|| (String::new(), false)).0.push(c);
        }
    }
    if let Some((text, quoted)) = cur {
        out.push(Tok::Word { text, quoted });
    }
    out
}

/// `이름:나머지`에서 아는 이름이면 (종류, 나머지).
fn modifier(s: &str) -> Option<(&'static str, &str)> {
    let (head, rest) = s.split_once(':')?;
    let kind = match head.to_lowercase().as_str() {
        "ext" | "확장자" => "ext",
        "size" | "크기" => "size",
        "date" | "dm" | "날짜" => "date",
        "file" | "파일" => "file",
        "folder" | "dir" | "폴더" => "dir",
        "trash" | "deleted" | "휴지통" => "trash",
        "path" | "경로" => "path",
        "name" | "이름" => "name",
        "case" | "대소문자" => "case",
        "nocase" => "nocase",
        _ => return None,
    };
    Some((kind, rest))
}

/// "10k", "1.5MB", "3g" → 바이트와 그 단위의 크기.
fn size_value(s: &str) -> Option<(u64, u64)> {
    let s = s.trim().to_lowercase();
    let s = s.strip_suffix("ib").or_else(|| s.strip_suffix('b')).unwrap_or(&s);
    let (num, unit) = match s.chars().last()? {
        'k' => (&s[..s.len() - 1], 1u64 << 10),
        'm' => (&s[..s.len() - 1], 1 << 20),
        'g' => (&s[..s.len() - 1], 1 << 30),
        't' => (&s[..s.len() - 1], 1 << 40),
        _ => (s, 1),
    };
    let v: f64 = num.trim().parse().ok()?;
    (v >= 0.0 && v.is_finite()).then_some(((v * unit as f64) as u64, unit))
}

fn size_range(v: &str) -> Option<(u64, u64)> {
    if let Some((a, b)) = v.split_once("..") {
        let lo = if a.is_empty() { 0 } else { size_value(a)?.0 };
        let hi = if b.is_empty() { u64::MAX } else { size_value(b)?.0 };
        return (lo <= hi).then_some((lo, hi));
    }
    if v.eq_ignore_ascii_case("empty") || v == "빈" {
        return Some((0, 0));
    }
    for (op, f) in [(">=", 0u8), ("<=", 1), (">", 2), ("<", 3), ("=", 4)] {
        if let Some(rest) = v.strip_prefix(op) {
            let (x, _) = size_value(rest)?;
            return Some(match f {
                0 => (x, u64::MAX),
                1 => (0, x),
                2 => (x.saturating_add(1), u64::MAX),
                3 => (0, x.checked_sub(1)?),
                _ => (x, x),
            });
        }
    }
    // 단위 없이 쓰면 그 값, 단위가 있으면 그 단위 한 칸 폭(10mb → 10MB 이상 11MB 미만)
    let (x, unit) = size_value(v)?;
    Some((x, x.saturating_add(unit - 1)))
}

fn day_start(d: NaiveDate) -> Option<i64> {
    Local.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).earliest().map(|t| t.timestamp())
}

/// 날짜 표현 하나 → [시작, 끝) (유닉스 초).
fn date_span(v: &str, now: DateTime<Local>) -> Option<(i64, i64)> {
    let today = now.date_naive();
    let span = |a: NaiveDate, b: NaiveDate| Some((day_start(a)?, day_start(b)?));
    match v.to_lowercase().as_str() {
        "today" | "오늘" => return span(today, today + Duration::days(1)),
        "yesterday" | "어제" => return span(today - Duration::days(1), today),
        "week" | "thisweek" | "이번주" => {
            let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
            return span(monday, monday + Duration::days(7));
        }
        "month" | "thismonth" | "이번달" => return date_span(&format!("{}-{}", today.year(), today.month()), now),
        "year" | "thisyear" | "올해" => return date_span(&today.year().to_string(), now),
        _ => {}
    }
    let parts: Vec<i64> = v.split(['-', '/', '.']).filter(|p| !p.is_empty()).map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let ymd = |y: i64, m: i64, d: i64| NaiveDate::from_ymd_opt(i32::try_from(y).ok()?, u32::try_from(m).ok()?, u32::try_from(d).ok()?);
    match parts[..] {
        [y] if (1970..=9999).contains(&y) => span(ymd(y, 1, 1)?, ymd(y + 1, 1, 1)?),
        [y, m] => span(ymd(y, m, 1)?, if m == 12 { ymd(y + 1, 1, 1)? } else { ymd(y, m + 1, 1)? }),
        [y, m, d] => {
            let day = ymd(y, m, d)?;
            span(day, day + Duration::days(1))
        }
        _ => None,
    }
}

fn date_range(v: &str, now: DateTime<Local>) -> Option<(i64, i64)> {
    if let Some((a, b)) = v.split_once("..") {
        let lo = if a.is_empty() { i64::MIN } else { date_span(a, now)?.0 };
        let hi = if b.is_empty() { i64::MAX } else { date_span(b, now)?.1 };
        return (lo < hi).then_some((lo, hi));
    }
    for (op, f) in [(">=", 0u8), ("<=", 1), (">", 2), ("<", 3), ("=", 4)] {
        if let Some(rest) = v.strip_prefix(op) {
            let (a, b) = date_span(rest, now)?;
            return Some(match f {
                0 => (a, i64::MAX),
                1 => (i64::MIN, b),
                2 => (b, i64::MAX),
                3 => (i64::MIN, a),
                _ => (a, b),
            });
        }
    }
    date_span(v, now)
}

fn term(word: &str, quoted: bool, warnings: &mut Vec<String>, now: DateTime<Local>) -> Option<Node> {
    let mut s = word;
    let mut neg = false;
    let (mut case, mut path) = (None, None);
    let mut extra: Vec<Node> = vec![];
    let mut done: Option<Node> = None;
    if !quoted {
        if s.len() > 1 && s.starts_with('!') {
            neg = true;
            s = &s[1..];
        }
        while let Some((kind, rest)) = modifier(s) {
            let bad = |warnings: &mut Vec<String>, what: &str| warnings.push(format!("{what} 값을 읽지 못했습니다: {rest}"));
            match kind {
                "ext" => {
                    let list: Vec<String> = rest.split([';', ',']).map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_string()).filter(|e| !e.is_empty()).collect();
                    if list.is_empty() {
                        return None;
                    }
                    done = Some(Node::Ext(list));
                }
                "size" => match size_range(rest) {
                    Some((a, b)) => done = Some(Node::Size(a, b)),
                    None => {
                        bad(warnings, "크기");
                        return None;
                    }
                },
                "date" => match date_range(rest, now) {
                    Some((a, b)) => done = Some(Node::Date(a, b)),
                    None => {
                        bad(warnings, "날짜");
                        return None;
                    }
                },
                "file" => extra.push(Node::File),
                "dir" => extra.push(Node::Dir),
                "trash" => extra.push(Node::Trash),
                "path" => path = Some(true),
                "name" => path = Some(false),
                "case" => case = Some(true),
                _ => case = Some(false),
            }
            s = rest;
            if done.is_some() {
                break;
            }
        }
    }
    let mut parts = extra;
    match done {
        Some(n) => parts.push(n),
        None if !s.is_empty() => parts.push(Node::Text { text: s.to_string(), case, path }),
        None => {}
    }
    let node = match parts.len() {
        0 => return None,
        1 => parts.pop().unwrap(),
        _ => Node::All(parts),
    };
    Some(if neg { Node::Not(Box::new(node)) } else { node })
}

/// 검색어를 조건들로 바꾼다. `now`는 `date:today` 같은 표현의 기준이다.
pub fn parse(q: &str, now: DateTime<Local>) -> Parsed {
    let mut warnings = vec![];
    let mut all: Vec<Node> = vec![];
    // `|` 양옆의 낱말은 한 묶음(둘 중 하나)
    let mut group: Vec<Node> = vec![];
    let mut join = false;
    let flush = |group: &mut Vec<Node>, all: &mut Vec<Node>| match group.len() {
        0 => {}
        1 => all.push(group.pop().unwrap()),
        _ => all.push(Node::Any(std::mem::take(group))),
    };
    for t in tokens(q) {
        match t {
            Tok::Or => join = !group.is_empty(),
            Tok::Word { text, quoted } => {
                let Some(node) = term(&text, quoted, &mut warnings, now) else { continue };
                if !join {
                    flush(&mut group, &mut all);
                }
                group.push(node);
                join = false;
            }
        }
    }
    flush(&mut group, &mut all);
    Parsed { all, warnings }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Local> {
        // 2024-05-15(수) 10:30
        Local.with_ymd_and_hms(2024, 5, 15, 10, 30, 0).unwrap()
    }

    fn p(q: &str) -> Vec<Node> {
        let r = parse(q, now());
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        r.all
    }

    fn text(s: &str) -> Node {
        Node::Text { text: s.into(), case: None, path: None }
    }

    fn day(y: i32, m: u32, d: u32) -> i64 {
        Local.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap().timestamp()
    }

    #[test]
    fn words_quotes_alternatives_and_negation() {
        assert_eq!(p(""), []);
        assert_eq!(p("   "), []);
        assert_eq!(p("보고서 2024"), [text("보고서"), text("2024")]);
        assert_eq!(p("\"최종 보고서\" hwp"), [text("최종 보고서"), text("hwp")]);
        assert_eq!(p("a\"b c\"d"), [text("ab cd")]);
        assert_eq!(p("hwp|pdf"), [Node::Any(vec![text("hwp"), text("pdf")])]);
        assert_eq!(p("보고서 hwp | pdf | docx 최종"), [text("보고서"), Node::Any(vec![text("hwp"), text("pdf"), text("docx")]), text("최종")]);
        assert_eq!(p("| a || b |"), [Node::Any(vec![text("a"), text("b")])]);
        assert_eq!(p("!임시 a"), [Node::Not(Box::new(text("임시"))), text("a")]);
        assert_eq!(p("!"), [text("!")]);
        // 따옴표로 시작하면 표시도 글자 그대로
        assert_eq!(p("\"!a\" \"ext:jpg\" \"a|b\""), [text("!a"), text("ext:jpg"), text("a|b")]);
        assert_eq!(p("C:\\Users D:"), [text("C:\\Users"), text("D:")], "드라이브 글자는 표시가 아니다");
    }

    #[test]
    fn filters() {
        assert_eq!(p("ext:jpg;PNG,.gif 확장자:*.hwp"), [Node::Ext(vec!["jpg".into(), "PNG".into(), "gif".into()]), Node::Ext(vec!["hwp".into()])]);
        assert_eq!(p("ext:"), []);
        assert_eq!(p("size:>10mb"), [Node::Size((10 << 20) + 1, u64::MAX)]);
        assert_eq!(p("size:>=1k 크기:<1g"), [Node::Size(1024, u64::MAX), Node::Size(0, (1 << 30) - 1)]);
        assert_eq!(p("size:1mb..2mb size:..5k size:3g.."), [Node::Size(1 << 20, 2 << 20), Node::Size(0, 5120), Node::Size(3 << 30, u64::MAX)]);
        assert_eq!(p("size:10mb size:=100 size:1.5KiB size:empty"), [Node::Size(10 << 20, (11 << 20) - 1), Node::Size(100, 100), Node::Size(1536, 1536 + 1023), Node::Size(0, 0)]);
        assert_eq!(p("file: folder:사진 휴지통:보고서 trash:"), [Node::File, Node::All(vec![Node::Dir, text("사진")]), Node::All(vec![Node::Trash, text("보고서")]), Node::Trash]);
        assert_eq!(p("path:a name:b\\c case:Abc 대소문자:경로:X"), [
            Node::Text { text: "a".into(), case: None, path: Some(true) },
            Node::Text { text: "b\\c".into(), case: None, path: Some(false) },
            Node::Text { text: "Abc".into(), case: Some(true), path: None },
            Node::Text { text: "X".into(), case: Some(true), path: Some(true) },
        ]);
        assert_eq!(p("!ext:tmp !folder:"), [Node::Not(Box::new(Node::Ext(vec!["tmp".into()]))), Node::Not(Box::new(Node::Dir))]);
        assert_eq!(p("file:ext:jpg|folder:"), [Node::Any(vec![Node::All(vec![Node::File, Node::Ext(vec!["jpg".into()])]), Node::Dir])]);
        let bad = parse("size:큰것 date:2024-13 a", now());
        assert_eq!(bad.all, [text("a")]);
        assert_eq!(bad.warnings.len(), 2);
    }

    #[test]
    fn dates() {
        assert_eq!(p("date:today"), [Node::Date(day(2024, 5, 15), day(2024, 5, 16))]);
        assert_eq!(p("날짜:어제"), [Node::Date(day(2024, 5, 14), day(2024, 5, 15))]);
        assert_eq!(p("dm:week"), [Node::Date(day(2024, 5, 13), day(2024, 5, 20))]);
        assert_eq!(p("date:month date:올해"), [Node::Date(day(2024, 5, 1), day(2024, 6, 1)), Node::Date(day(2024, 1, 1), day(2025, 1, 1))]);
        assert_eq!(p("date:2023 date:2023-12 date:2024/2/29"), [Node::Date(day(2023, 1, 1), day(2024, 1, 1)), Node::Date(day(2023, 12, 1), day(2024, 1, 1)), Node::Date(day(2024, 2, 29), day(2024, 3, 1))]);
        assert_eq!(p("date:>2023 date:>=2023-06 date:<2024.05.01 date:<=어제"), [
            Node::Date(day(2024, 1, 1), i64::MAX),
            Node::Date(day(2023, 6, 1), i64::MAX),
            Node::Date(i64::MIN, day(2024, 5, 1)),
            Node::Date(i64::MIN, day(2024, 5, 15)),
        ]);
        assert_eq!(p("date:2023-01..2023-03 date:2024.."), [Node::Date(day(2023, 1, 1), day(2023, 4, 1)), Node::Date(day(2024, 1, 1), i64::MAX)]);
        assert_eq!(parse("date:2023-02-30", now()).warnings.len(), 1);
    }
}
