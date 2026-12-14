//! 일정 파일(워크스페이스 달력)의 줄 형식. 달력과 붙임쪽지의 "오늘 일정"이 같이 쓴다.
//!
//! - `일정/YYYY-MM.md`: 한 줄에 일정 하나 — `- [ ] 2026-12-14 09:00-10:00 회의` (체크칸과 시간은 생략 가능)
//! - `일정/반복.md`: `- 매년 12-25 크리스마스`, `- 매월 25 월급날`, `- 매주 월 09:00 주간 회의`, `- 매일 07:00 운동`
//!
//! 제목 끝에 `#휴일`을 붙이면 그날을 휴일(빨간 날)로 본다.

use chrono::{Datelike, NaiveDate, NaiveTime, Weekday};
use std::path::{Path, PathBuf};

/// 워크스페이스 안의 일정 폴더 이름.
pub const EVENTS: &str = "일정";

pub fn weekday_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "월",
        Weekday::Tue => "화",
        Weekday::Wed => "수",
        Weekday::Thu => "목",
        Weekday::Fri => "금",
        Weekday::Sat => "토",
        Weekday::Sun => "일",
    }
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1).and_then(|d| d.pred_opt()).map(|d| d.day()).unwrap_or(30)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub date: NaiveDate,
    pub start: Option<NaiveTime>,
    pub end: Option<NaiveTime>,
    pub title: String,
    /// None: 일반 일정, Some(완료 여부): 할 일
    pub done: Option<bool>,
}

pub fn parse_time(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s, "%H:%M").ok()
}

/// `HH:MM` 또는 `HH:MM-HH:MM`(또는 `~`)
pub fn parse_time_range(tok: &str) -> Option<(NaiveTime, Option<NaiveTime>)> {
    if let Some((a, b)) = tok.split_once(['-', '~']) {
        Some((parse_time(a)?, Some(parse_time(b)?)))
    } else {
        Some((parse_time(tok)?, None))
    }
}

/// 목록 줄의 머리(`- `, `* `)와 체크칸을 떼어 낸다. (나머지, 체크 상태)
pub fn strip_bullet(line: &str) -> Option<(&str, Option<bool>)> {
    let t = line.trim_start();
    let rest = t.strip_prefix("- ").or_else(|| t.strip_prefix("* "))?;
    if let Some(r) = rest.strip_prefix("[ ] ") {
        Some((r, Some(false)))
    } else if let Some(r) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
        Some((r, Some(true)))
    } else {
        Some((rest, None))
    }
}

impl Event {
    pub fn parse(line: &str) -> Option<Event> {
        let (rest, done) = strip_bullet(line)?;
        let (date_tok, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        let date = NaiveDate::parse_from_str(date_tok, "%Y-%m-%d").ok()?;
        let rest = rest.trim_start();
        let (first, after) = rest.split_once(' ').unwrap_or((rest, ""));
        let (start, end, title) = match parse_time_range(first) {
            Some((s, e)) => (Some(s), e, after.trim()),
            None => (None, None, rest.trim()),
        };
        Some(Event { date, start, end, title: title.to_string(), done })
    }

    pub fn to_line(&self) -> String {
        let mut s = String::from("- ");
        match self.done {
            Some(true) => s.push_str("[x] "),
            Some(false) => s.push_str("[ ] "),
            None => {}
        }
        s.push_str(&self.date.format("%Y-%m-%d").to_string());
        if let Some(st) = self.start {
            s.push(' ');
            s.push_str(&st.format("%H:%M").to_string());
            if let Some(en) = self.end {
                s.push('-');
                s.push_str(&en.format("%H:%M").to_string());
            }
        }
        s.push(' ');
        s.push_str(&self.title);
        s
    }

    pub fn time_label(&self) -> String {
        match (self.start, self.end) {
            (Some(s), Some(e)) => format!("{}-{}", s.format("%H:%M"), e.format("%H:%M")),
            (Some(s), None) => s.format("%H:%M").to_string(),
            _ => String::new(),
        }
    }

    /// 표시용 제목(`#휴일` 표시는 뗀다).
    pub fn display_title(&self) -> String {
        self.title.trim_end().trim_end_matches("#휴일").trim_end().to_string()
    }

    pub fn is_holiday(&self) -> bool {
        self.title.trim_end().ends_with("#휴일")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Rule { Yearly(u32, u32), Monthly(u32), Weekly(Weekday), Daily }

#[derive(Debug, Clone, PartialEq)]
pub struct Recur {
    pub rule: Rule,
    pub start: Option<NaiveTime>,
    pub end: Option<NaiveTime>,
    pub title: String,
}

pub fn weekday_from_ko(s: &str) -> Option<Weekday> {
    Some(match s.trim_end_matches("요일") {
        "월" => Weekday::Mon,
        "화" => Weekday::Tue,
        "수" => Weekday::Wed,
        "목" => Weekday::Thu,
        "금" => Weekday::Fri,
        "토" => Weekday::Sat,
        "일" => Weekday::Sun,
        _ => return None,
    })
}

impl Recur {
    pub fn parse(line: &str) -> Option<Recur> {
        let (rest, _) = strip_bullet(line)?;
        let mut parts = rest.splitn(2, ' ');
        let kind = parts.next()?;
        let rest = parts.next().unwrap_or("").trim_start();
        let (rule, rest) = match kind {
            "매일" => (Rule::Daily, rest),
            _ => {
                let (spec, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                let rule = match kind {
                    "매년" => {
                        let (m, d) = spec.split_once('-')?;
                        Rule::Yearly(m.parse().ok()?, d.parse().ok()?)
                    }
                    "매월" => Rule::Monthly(spec.trim_end_matches('일').parse().ok()?),
                    "매주" => Rule::Weekly(weekday_from_ko(spec)?),
                    _ => return None,
                };
                (rule, rest)
            }
        };
        let rest = rest.trim_start();
        let (first, after) = rest.split_once(' ').unwrap_or((rest, ""));
        let (start, end, title) = match parse_time_range(first) {
            Some((s, e)) => (Some(s), e, after.trim()),
            None => (None, None, rest.trim()),
        };
        Some(Recur { rule, start, end, title: title.to_string() })
    }

    pub fn to_line(&self) -> String {
        let spec = match &self.rule {
            Rule::Yearly(m, d) => format!("매년 {m:02}-{d:02}"),
            Rule::Monthly(d) => format!("매월 {d}"),
            Rule::Weekly(w) => format!("매주 {}", weekday_name(*w)),
            Rule::Daily => "매일".into(),
        };
        let mut s = format!("- {spec}");
        if let Some(st) = self.start {
            s.push_str(&format!(" {}", st.format("%H:%M")));
            if let Some(en) = self.end {
                s.push_str(&format!("-{}", en.format("%H:%M")));
            }
        }
        s.push(' ');
        s.push_str(&self.title);
        s
    }

    pub fn occurs_on(&self, d: NaiveDate) -> bool {
        match self.rule {
            Rule::Yearly(m, day) => d.month() == m && d.day() == day,
            Rule::Monthly(day) => {
                // 31일 반복은 그 달의 마지막 날에
                let last = days_in_month(d.year(), d.month());
                d.day() == day.min(last)
            }
            Rule::Weekly(w) => d.weekday() == w,
            Rule::Daily => true,
        }
    }

    pub fn as_event(&self, d: NaiveDate) -> Event {
        Event { date: d, start: self.start, end: self.end, title: self.title.clone(), done: None }
    }
}

pub fn month_file(root: &Path, year: i32, month: u32) -> PathBuf {
    root.join(EVENTS).join(format!("{year:04}-{month:02}.md"))
}

pub fn recur_file(root: &Path) -> PathBuf {
    root.join(EVENTS).join("반복.md")
}

/// 그날의 일정: 그 달 파일의 일정과 반복 일정. 시간 있는 것을 시간 순으로 앞에, 종일 일정은 뒤에 둔다.
/// 반환하는 쌍의 둘째는 그 일정이 반복 일정인가.
pub fn day_events(root: &Path, day: NaiveDate) -> Vec<(Event, bool)> {
    let read = |p: PathBuf| std::fs::read(p).map(|b| crate::textdoc::decode(&b).0).unwrap_or_default();
    let mut out: Vec<(Event, bool)> = read(month_file(root, day.year(), day.month())).lines().filter_map(Event::parse).filter(|e| e.date == day).map(|e| (e, false)).collect();
    out.extend(read(recur_file(root)).lines().filter_map(Recur::parse).filter(|r| r.occurs_on(day)).map(|r| (r.as_event(day), true)));
    out.sort_by_key(|(e, _)| (e.start.is_none(), e.start));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_gathers_its_events_and_repeats() {
        let root = std::env::temp_dir().join(format!("suite-core-schedule-{}", std::process::id()));
        std::fs::create_dir_all(root.join(EVENTS)).unwrap();
        std::fs::write(month_file(&root, 2026, 12), "# 2026-12\n\n- [ ] 2026-12-14 15:00 치과\n- 2026-12-14 회식\n- 2026-12-15 다음 날\n- 2026-12-14 09:00-10:00 회의\n").unwrap();
        std::fs::write(recur_file(&root), "- 매주 월 08:30 주간 보고\n- 매월 31 카드값\n- 매년 12-25 크리스마스 #휴일\n").unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let got: Vec<String> = day_events(&root, day).iter().map(|(e, r)| format!("{}{} {}", if *r { "↻" } else { "" }, e.time_label(), e.title)).collect();
        assert_eq!(got, ["↻08:30 주간 보고", "09:00-10:00 회의", "15:00 치과", " 회식"]);
        // 31일 반복은 짧은 달의 마지막 날에
        let feb = NaiveDate::from_ymd_opt(2027, 2, 28).unwrap();
        assert!(day_events(&root, feb).iter().any(|(e, _)| e.title == "카드값"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
