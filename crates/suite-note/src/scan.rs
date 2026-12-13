//! 메모 글을 줄 단위로 훑어, 편집기가 특별하게 다룰 것을 찾는다:
//! 그림·녹음 줄, 체크 상자, 제목, 목록 말머리, `[03:12]` 같은 시각 표시.
//!
//! 글은 언제나 보통 마크다운 텍스트 그대로다. 여기서는 읽기만 하고, 위치는 모두 바이트 단위다.

use std::ops::Range;

/// 메모 안에서 바로 보여 주는 그림 형식.
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];
/// 녹음 줄로 치는 소리 형식. 이 가운데 직접 재생하는 것은 wav뿐이다.
pub const AUDIO_EXTS: &[&str] = &["wav", "mp3", "m4a", "aac", "ogg", "opus", "flac", "wma"];

#[derive(Debug, Clone, PartialEq)]
pub enum Kind<'a> {
    Plain,
    /// `# 제목` (단계 1~6)
    Heading(u8),
    /// `> 인용`
    Quote,
    /// 코드 울타리(백틱 세 개) 줄과 그 안의 줄
    Code,
    /// `---`
    Rule,
    /// 줄 전체가 `![설명](그림 파일)`
    Image { alt: &'a str, target: &'a str },
    /// 줄 전체가 `[이름](소리 파일)`
    Audio { label: &'a str, target: &'a str },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line<'a> {
    /// 글 전체에서 이 줄이 시작하는 바이트 위치
    pub start: usize,
    /// 줄바꿈을 뺀 줄 내용
    pub text: &'a str,
    pub kind: Kind<'a>,
    /// 체크 상자 `[ ]`·`[x]`의 위치(글 전체 기준)와 체크 여부
    pub check: Option<(Range<usize>, bool)>,
}

impl Line<'_> {
    pub fn end(&self) -> usize {
        self.start + self.text.len()
    }

    pub fn is_embed(&self) -> bool {
        matches!(self.kind, Kind::Image { .. } | Kind::Audio { .. })
    }
}

/// 글을 줄로 나눠 종류를 붙인다.
pub fn lines(text: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut fence: Option<&str> = None;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = line.trim_start();
        let opens = ["```", "~~~"].into_iter().find(|f| trimmed.starts_with(f));
        let kind = match (fence, opens) {
            (Some(open), Some(f)) if f == open => {
                fence = None;
                Kind::Code
            }
            (Some(_), _) => Kind::Code,
            (None, Some(f)) => {
                fence = Some(f);
                Kind::Code
            }
            (None, None) => classify(line),
        };
        let check = if kind == Kind::Plain { check_box(line).map(|(r, done)| (r.start + start..r.end + start, done)) } else { None };
        out.push(Line { start, text: line, kind, check });
        start += raw.len() + 1;
    }
    out
}

fn classify(line: &str) -> Kind<'_> {
    let indent = line.len() - line.trim_start().len();
    let t = line.trim();
    if indent <= 3 {
        let hashes = t.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
            return Kind::Heading(hashes as u8);
        }
        if t.starts_with('>') {
            return Kind::Quote;
        }
        if t.len() >= 3 && ["-", "*", "_"].iter().any(|c| t.chars().all(|x| c.contains(x))) {
            return Kind::Rule;
        }
    }
    if let Some((label, target)) = whole_line_link(t.strip_prefix('!').unwrap_or(t)) {
        if is_local(target) {
            let ext = ext_of(target);
            if t.starts_with('!') && IMAGE_EXTS.contains(&ext.as_str()) {
                return Kind::Image { alt: label, target };
            }
            if !t.starts_with('!') && AUDIO_EXTS.contains(&ext.as_str()) {
                return Kind::Audio { label, target };
            }
        }
    }
    Kind::Plain
}

/// `[이름](주소)` 하나로만 된 글이면 (이름, 주소). 주소는 `<…>`로 감싸도 된다.
fn whole_line_link(t: &str) -> Option<(&str, &str)> {
    let rest = t.strip_prefix('[')?;
    let mid = rest.find("](")?;
    let label = &rest[..mid];
    let target = rest[mid + 2..].strip_suffix(')')?;
    if label.contains('[') || label.contains(']') {
        return None;
    }
    let target = match target.strip_prefix('<') {
        Some(inner) => inner.strip_suffix('>')?,
        None if target.contains([' ', '(', ')', '<', '>']) => return None,
        None => target,
    };
    (!target.is_empty()).then_some((label, target))
}

/// 이 PC의 파일을 가리키는 주소인가(웹 주소·위키 링크가 아닌가).
pub fn is_local(target: &str) -> bool {
    !(target.contains("://") || target.starts_with('#') || ["data:", "mailto:", "wiki:"].iter().any(|p| target.starts_with(p)))
}

fn ext_of(target: &str) -> String {
    let name = target.rsplit(['/', '\\']).next().unwrap_or(target);
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// 줄 앞머리 `- [ ] `의 대괄호 위치(줄 기준)와 체크 여부.
fn check_box(line: &str) -> Option<(Range<usize>, bool)> {
    let prefix = list_marker(line)?;
    let rest = &line[prefix..];
    let done = match rest.get(..3)? {
        "[ ]" => false,
        "[x]" | "[X]" => true,
        _ => return None,
    };
    matches!(rest.as_bytes().get(3), None | Some(b' ')).then_some((prefix..prefix + 3, done))
}

/// 목록 말머리(`- `, `* `, `+ `, `1. `, `1) `)가 끝나는 위치. 목록 줄이 아니면 None.
fn list_marker(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent..];
    let marker = match rest.as_bytes().first()? {
        b'-' | b'*' | b'+' => 1,
        b'0'..=b'9' => {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            // 네 자리부터는 번호가 아니라 연도("2026. 12. 13")로 본다
            if digits > 3 || !matches!(rest.as_bytes().get(digits), Some(b'.' | b')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    (rest.as_bytes().get(marker) == Some(&b' ')).then_some(indent + marker + 1)
}

/// Enter를 눌렀을 때 다음 줄에 이어 붙일 목록 말머리.
#[derive(Debug, Clone, PartialEq)]
pub struct Continue {
    /// 다음 줄 앞에 넣을 글(`- [ ] `, `2. ` 등)
    pub prefix: String,
    /// 이 줄이 말머리뿐인 빈 항목이면 true: 이어 가지 않고 말머리를 지워 목록을 끝낸다
    pub empty: bool,
    /// 이 줄에서 말머리가 차지하는 길이(바이트)
    pub len: usize,
}

pub fn continuation(line: &str) -> Option<Continue> {
    let marker_end = list_marker(line)?;
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let marker = &line[indent..marker_end];
    let next = match marker.trim_end().strip_suffix(['.', ')']) {
        Some(n) => format!("{}{} ", n.parse::<u64>().ok()? + 1, &marker.trim_end()[n.len()..]),
        None => marker.to_string(),
    };
    let (boxed, body) = match check_box(line) {
        Some((r, _)) => (true, line[r.end..].trim()),
        None => (false, line[marker_end..].trim()),
    };
    let len = if boxed { (marker_end + 4).min(line.len()) } else { marker_end };
    Some(Continue { prefix: format!("{}{next}{}", &line[..indent], if boxed { "[ ] " } else { "" }), empty: body.is_empty(), len })
}

/// 줄 안의 `[3:12]`·`[01:02:03]` 같은 시각 표시: (줄 기준 위치, 초).
pub fn timestamps(line: &str) -> Vec<(Range<usize>, u32)> {
    let b = line.as_bytes();
    let mut out = vec![];
    let mut at = 0;
    while let Some(open) = line[at..].find('[').map(|i| i + at) {
        at = open + 1;
        let Some(close) = line[at..].find(']').map(|i| i + at) else { break };
        let inner = &line[at..close];
        // 마크다운 링크의 이름 자리(`[1:23](…)`)는 시각 표시가 아니다
        if close - at > 8 || b.get(close + 1) == Some(&b'(') {
            continue;
        }
        let parts: Vec<&str> = inner.split(':').collect();
        let ok = matches!(parts.len(), 2 | 3)
            && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|c| c.is_ascii_digit()))
            && parts[1..].iter().all(|p| p.len() == 2 && p.parse::<u32>().is_ok_and(|v| v < 60));
        if ok {
            let secs = parts.iter().fold(0u32, |acc, p| acc * 60 + p.parse::<u32>().unwrap_or(0));
            out.push((open..close + 1, secs));
            at = close + 1;
        }
    }
    out
}

/// 줄 안의 웹 주소들(줄 기준 위치). 공백이나 `<`·`>`, 짝 없는 닫는 괄호에서 끝나고, 문장 끝에 붙은 마침표·쉼표는 뺀다.
pub fn urls(line: &str) -> Vec<Range<usize>> {
    let mut out = vec![];
    let mut at = 0;
    while let Some(start) = ["https://", "http://"].iter().filter_map(|p| line[at..].find(p)).min().map(|i| i + at) {
        let rest = &line[start..];
        let scheme = if rest.starts_with("https://") { 8 } else { 7 };
        // 괄호는 주소 안에서 짝이 맞는 동안만 주소다: `(https://a.com/x)를`은 `)` 앞에서 끝난다
        let (mut round, mut square) = (0i32, 0i32);
        let mut end = rest.len();
        for (i, c) in rest.char_indices() {
            match c {
                '(' => round += 1,
                '[' => square += 1,
                ')' => round -= 1,
                ']' => square -= 1,
                _ => {}
            }
            if c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`') || round < 0 || square < 0 {
                end = i;
                break;
            }
        }
        let end = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*', '_', '~']).len();
        if end > scheme {
            out.push(start..start + end);
        }
        at = start + end.max(scheme);
    }
    out
}

/// 초를 `3:07`·`1:02:03` 꼴로.
pub fn clock(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 체크 상자를 뒤집는다(`[ ]` ↔ `[x]`). `at`은 [`Line::check`]가 알려 준 대괄호 위치.
pub fn toggle_check(text: &mut String, at: Range<usize>) {
    let done = match text.get(at.clone()) {
        Some("[ ]") => false,
        Some("[x]" | "[X]") => true,
        _ => return,
    };
    text.replace_range(at, if done { "[ ]" } else { "[x]" });
}

/// 글에 나오는 링크·그림 주소 가운데 이 PC의 파일을 가리키는 것들.
pub fn local_targets(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(i) = rest.find("](") {
        rest = &rest[i + 2..];
        let end = match rest.strip_prefix('<') {
            Some(inner) => inner.find('>').map(|e| (1, e + 1)),
            None => rest.find([')', ' ', '\n']).map(|e| (0, e)),
        };
        let Some((from, to)) = end else { break };
        let target = &rest[from..to];
        if !target.is_empty() && is_local(target) {
            out.push(target);
        }
        rest = &rest[to..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_addresses_are_found_without_the_punctuation_around_them() {
        let found = |line: &str| urls(line).into_iter().map(|r| line[r].to_string()).collect::<Vec<_>>();
        assert_eq!(found("출처: <https://example.com/a?b=1&c=2>"), ["https://example.com/a?b=1&c=2"]);
        assert_eq!(found("여기(https://example.com/x)를 보고, http://a.kr/b. 끝"), ["https://example.com/x", "http://a.kr/b"]);
        assert_eq!(found("https://ko.wikipedia.org/wiki/한글_(문자) 참고"), ["https://ko.wikipedia.org/wiki/한글_(문자)"]);
        assert_eq!(found("[이름](https://example.com/p)"), ["https://example.com/p"]);
        assert!(found("https:// 만 있거나 주소가 없는 줄").is_empty());
        assert_eq!(found("붙어 있는 https://a.com/1 https://b.com/2"), ["https://a.com/1", "https://b.com/2"]);
    }

    #[test]
    fn picture_and_recording_lines_are_recognised_only_when_alone_on_the_line() {
        let text = "첫 줄\n![그림](첨부/그림-20261213-101500.png)\n출처: <https://example.com/a>\n[🎙 녹음 3분](첨부/녹음-1.wav)\n글 속 ![그림](a.png) 은 그대로\n![웹](https://example.com/a.png)\n![공백](<첨부/내 사진.jpg>)\n[문서](계획.md)";
        let l = lines(text);
        assert_eq!(l[1].kind, Kind::Image { alt: "그림", target: "첨부/그림-20261213-101500.png" });
        assert_eq!(l[3].kind, Kind::Audio { label: "🎙 녹음 3분", target: "첨부/녹음-1.wav" });
        assert_eq!(l[4].kind, Kind::Plain);
        assert_eq!(l[5].kind, Kind::Plain, "웹 그림은 내려받지 않는다");
        assert_eq!(l[6].kind, Kind::Image { alt: "공백", target: "첨부/내 사진.jpg" });
        assert_eq!(l[7].kind, Kind::Plain);
        // 줄 위치는 글 전체 기준
        assert_eq!(&text[l[1].start..l[1].end()], "![그림](첨부/그림-20261213-101500.png)");
        assert_eq!(local_targets(text), ["첨부/그림-20261213-101500.png", "첨부/녹음-1.wav", "a.png", "첨부/내 사진.jpg", "계획.md"]);
    }

    #[test]
    fn check_boxes_headings_and_code_are_found() {
        let text = "# 제목\n- [ ] 우유\n  * [x] 달걀\n3. [X] 번호\n- [] 아님\n- [ ]붙음\n```\n- [ ] 코드 안\n# 제목 아님\n```\n> 인용\n---\n####### 일곱 개\n#붙음";
        let l = lines(text);
        assert_eq!(l[0].kind, Kind::Heading(1));
        let boxes: Vec<_> = l.iter().map(|x| x.check.clone().map(|(r, done)| (&text[r], done))).collect();
        assert_eq!(boxes[1], Some(("[ ]", false)));
        assert_eq!(boxes[2], Some(("[x]", true)));
        assert_eq!(boxes[3], Some(("[X]", true)));
        assert!(boxes[4].is_none() && boxes[5].is_none() && boxes[7].is_none());
        assert!(l[6..=9].iter().all(|x| x.kind == Kind::Code));
        assert_eq!((&l[10].kind, &l[11].kind, &l[12].kind, &l[13].kind), (&Kind::Quote, &Kind::Rule, &Kind::Plain, &Kind::Plain));

        let mut s = text.to_string();
        toggle_check(&mut s, l[1].check.clone().unwrap().0);
        toggle_check(&mut s, l[2].check.clone().unwrap().0);
        assert!(s.contains("- [x] 우유\n  * [ ] 달걀"));
        // 엉뚱한 자리는 건드리지 않는다
        let before = s.clone();
        toggle_check(&mut s, 0..3);
        assert_eq!(s, before);
    }

    #[test]
    fn lists_continue_on_the_next_line() {
        let c = |s: &str| continuation(s).map(|c| (c.prefix, c.empty, c.len));
        assert_eq!(c("- 사과"), Some(("- ".into(), false, 2)));
        assert_eq!(c("  - [x] 끝낸 일"), Some(("  - [ ] ".into(), false, 8)));
        assert_eq!(c("9. 아홉"), Some(("10. ".into(), false, 3)));
        assert_eq!(c("2) 둘"), Some(("3) ".into(), false, 3)));
        // 빈 항목에서 Enter: 목록을 끝낸다
        assert_eq!(c("- [ ] "), Some(("- [ ] ".into(), true, 6)));
        assert_eq!(c("- [ ]"), Some(("- [ ] ".into(), true, 5)));
        assert_eq!(c("* "), Some(("* ".into(), true, 2)));
        assert_eq!(c("그냥 글"), None);
        assert_eq!(c("-붙은 글"), None);
        assert_eq!(c("2026. 12. 13"), None, "날짜는 번호 목록이 아니다");
    }

    #[test]
    fn time_marks_are_read() {
        let t = timestamps("[0:05] 시작 [12:34] 중간 [1:02:03] 끝 [99] [1:2] [1:75] [a:bc] [3:10](링크)");
        let secs: Vec<u32> = t.iter().map(|(_, s)| *s).collect();
        assert_eq!(secs, [5, 754, 3723]);
        assert_eq!(&"[0:05] 시작"[t[0].0.clone()], "[0:05]");
        assert_eq!((clock(5), clock(754), clock(3723)), ("0:05".into(), "12:34".into(), "1:02:03".into()));
    }
}
