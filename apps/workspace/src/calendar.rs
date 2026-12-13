//! 달력: `일정/YYYY-MM.md`(한 줄에 일정 하나), `일정/반복.md`, 문서 속 날짜 있는 할 일, 일기.
//!
//! 일정 줄 형식: `- [ ] 2026-12-14 09:00-10:00 회의` (체크칸과 시간은 생략 가능)
//! 반복 줄 형식: `- 매년 12-25 크리스마스`, `- 매월 25 월급날`, `- 매주 월 09:00 주간 회의`
//! 제목 끝에 `#휴일`을 붙이면 그날을 휴일(빨간 날)로 표시한다.

use crate::{store, Action};
use chrono::{Datelike, Duration, NaiveDate, NaiveTime, Weekday};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use suite_ui::egui::{self, Color32, RichText};

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub date: NaiveDate,
    pub start: Option<NaiveTime>,
    pub end: Option<NaiveTime>,
    pub title: String,
    /// None: 일반 일정, Some(완료 여부): 할 일
    pub done: Option<bool>,
}

fn parse_time(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s, "%H:%M").ok()
}

/// `HH:MM` 또는 `HH:MM-HH:MM`(또는 `~`)
fn parse_time_range(tok: &str) -> Option<(NaiveTime, Option<NaiveTime>)> {
    if let Some((a, b)) = tok.split_once(['-', '~']) {
        Some((parse_time(a)?, Some(parse_time(b)?)))
    } else {
        Some((parse_time(tok)?, None))
    }
}

/// 목록 줄의 머리(`- `, `* `)와 체크칸을 떼어 낸다. (나머지, 체크 상태)
fn strip_bullet(line: &str) -> Option<(&str, Option<bool>)> {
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
            Rule::Weekly(w) => format!("매주 {}", crate::weekday_name(*w)),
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
                let last = crate::days_in_month(d.year(), d.month());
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

/// 줄 목록 그대로 보존하는 일정 파일.
pub struct LineFile {
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub mtime: Option<std::time::SystemTime>,
}

impl LineFile {
    pub fn load(path: PathBuf) -> LineFile {
        let lines = store::read_text(&path).map(|t| t.lines().map(String::from).collect()).unwrap_or_default();
        let mtime = store::mtime(&path);
        LineFile { path, lines, mtime }
    }
    pub fn save(&mut self, header: &str) -> anyhow::Result<()> {
        if self.lines.is_empty() {
            self.lines.push(header.to_string());
            self.lines.push(String::new());
        }
        let mut t = self.lines.join("\n");
        t.push('\n');
        store::write_text(&self.path, &t)?;
        self.mtime = store::mtime(&self.path);
        Ok(())
    }
    pub fn changed_on_disk(&self) -> bool {
        store::mtime(&self.path) != self.mtime
    }
}

/// 문서 속 날짜 있는 할 일.
#[derive(Debug, Clone)]
pub struct DocTask {
    pub date: NaiveDate,
    pub title: String,
    pub done: bool,
    pub path: PathBuf,
    pub line_no: usize,
    pub raw: String,
}

/// 할 일 줄(`- [ ] ...`)에서 처음 나오는 YYYY-MM-DD를 찾는다.
pub fn parse_doc_task(line: &str) -> Option<(NaiveDate, bool, String)> {
    let (rest, done) = strip_bullet(line)?;
    let done = done?;
    let bytes = rest.as_bytes();
    for i in 0..bytes.len().saturating_sub(9) {
        let w = &bytes[i..i + 10];
        let shape = w.iter().enumerate().all(|(k, b)| if k == 4 || k == 7 { *b == b'-' } else { b.is_ascii_digit() });
        if !shape {
            continue;
        }
        if let Ok(d) = NaiveDate::parse_from_str(&rest[i..i + 10], "%Y-%m-%d") {
            let title = format!("{}{}", &rest[..i], &rest[i + 10..])
                .replace("📅", "")
                .replace("@ ", "")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            return Some((d, done, title));
        }
    }
    None
}

/// 문서 속 할 일 색인. 수정 시각과 크기가 그대로인 파일은 다시 읽지 않으므로,
/// 문서가 수천 개여도 다시 훑는 비용은 폴더 목록을 읽는 정도다.
#[derive(Default)]
pub struct TaskIndex {
    files: HashMap<PathBuf, (Option<SystemTime>, u64, Vec<DocTask>)>,
}

impl TaskIndex {
    pub fn scan(&mut self, root: &Path) -> Vec<DocTask> {
        let mut seen = HashMap::with_capacity(self.files.len());
        let mut out = vec![];
        for e in walkdir::WalkDir::new(root).max_depth(6).into_iter().filter_map(|e| e.ok()) {
            let p = e.path();
            if !e.file_type().is_file() || store::is_hidden(p, root) || !matches!(suite_core::fsutil::ext_lower(p).as_str(), "md" | "txt") {
                continue;
            }
            let rel_top = p.strip_prefix(root).ok().and_then(|r| r.components().next()).map(|c| c.as_os_str().to_string_lossy().into_owned());
            if matches!(rel_top.as_deref(), Some(store::EVENTS) | Some(store::LEDGER) | Some(store::MINDMAP)) {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            if md.len() > 1 << 20 {
                continue;
            }
            let stamp = (md.modified().ok(), md.len());
            let tasks = match self.files.remove(p) {
                Some((m, len, tasks)) if (m, len) == stamp => tasks,
                _ => read_doc_tasks(p),
            };
            out.extend(tasks.iter().cloned());
            seen.insert(p.to_path_buf(), (stamp.0, stamp.1, tasks));
        }
        // 지워진 파일은 여기서 함께 빠진다
        self.files = seen;
        out
    }

    /// 우리가 직접 고친 파일은 시각·크기가 같아 보여도 다시 읽게 한다
    /// (체크 표시는 글자 수가 그대로이고, FAT 계열은 수정 시각이 2초 단위다).
    pub fn forget(&mut self, path: &Path) {
        self.files.remove(path);
    }
}

fn read_doc_tasks(p: &Path) -> Vec<DocTask> {
    let Ok(text) = store::read_text(p) else { return vec![] };
    if !text.contains("- [") {
        return vec![];
    }
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let (date, done, title) = parse_doc_task(line)?;
            Some(DocTask { date, title, done, path: p.to_path_buf(), line_no: i, raw: line.to_string() })
        })
        .collect()
}

pub fn toggle_doc_task(t: &DocTask) -> anyhow::Result<()> {
    store::toggle_task_line(&t.path, t.line_no, &t.raw)
}

pub fn diary_path(root: &Path, d: NaiveDate) -> PathBuf {
    root.join(store::DIARY).join(format!("{:04}", d.year())).join(format!("{}.md", d.format("%Y-%m-%d")))
}

pub fn month_file(root: &Path, year: i32, month: u32) -> PathBuf {
    root.join(store::EVENTS).join(format!("{year:04}-{month:02}.md"))
}

fn recur_file(root: &Path) -> PathBuf {
    root.join(store::EVENTS).join("반복.md")
}

/// 고정 양력 공휴일(음력 공휴일은 `일정/반복.md`나 일정에 `#휴일`로 추가).
fn fixed_holiday(d: NaiveDate) -> Option<&'static str> {
    Some(match (d.month(), d.day()) {
        (1, 1) => "신정",
        (3, 1) => "삼일절",
        (5, 5) => "어린이날",
        (6, 6) => "현충일",
        (8, 15) => "광복절",
        (10, 3) => "개천절",
        (10, 9) => "한글날",
        (12, 25) => "성탄절",
        _ => return None,
    })
}

/// 오늘부터 14일간의 일정(완료 안 된 것).
fn upcoming(root: &Path, recur: &LineFile) -> Vec<(NaiveDate, Vec<String>)> {
    let today = chrono::Local::now().date_naive();
    let mut months: std::collections::HashMap<(i32, u32), Vec<Event>> = Default::default();
    let recurs: Vec<Recur> = recur.lines.iter().filter_map(|l| Recur::parse(l)).collect();
    let mut out = vec![];
    for i in 0..14 {
        let day = today + Duration::days(i);
        let evs = months
            .entry((day.year(), day.month()))
            .or_insert_with(|| LineFile::load(month_file(root, day.year(), day.month())).lines.iter().filter_map(|l| Event::parse(l)).collect());
        let mut list: Vec<Event> = evs.iter().filter(|e| e.date == day && e.done != Some(true)).cloned().collect();
        list.extend(recurs.iter().filter(|r| r.occurs_on(day)).map(|r| r.as_event(day)));
        list.sort_by_key(|e| e.start);
        if !list.is_empty() {
            out.push((day, list.iter().map(|e| format!("{} {}", e.time_label(), e.title).trim().to_string()).collect()));
        }
    }
    out
}

// ---------- 화면 ----------

#[derive(Default)]
struct AddForm {
    title: String,
    time: String,
    task: bool,
    repeat: usize,
    editing: Option<(PathBuf, usize)>,
}

const REPEATS: &[&str] = &["반복 안 함", "매주", "매월", "매년"];

pub struct CalendarView {
    root: PathBuf,
    year: i32,
    month: u32,
    selected: NaiveDate,
    file: LineFile,
    recur: LineFile,
    /// 앞뒤 달 일정(달력 칸 앞뒤로 보이는 날짜용)
    neighbors: Vec<Event>,
    tasks: Vec<DocTask>,
    task_index: TaskIndex,
    tasks_scanned: Option<std::time::Instant>,
    form: AddForm,
    msg: Option<String>,
    conflicts: Vec<PathBuf>,
    /// 오늘부터 14일간 (날짜, 일정 문구) — 완료되지 않은 것만
    upcoming: Vec<(NaiveDate, Vec<String>)>,
}

impl CalendarView {
    pub fn new(root: &Path) -> CalendarView {
        let today = chrono::Local::now().date_naive();
        let mut v = CalendarView {
            root: root.to_path_buf(),
            year: today.year(),
            month: today.month(),
            selected: today,
            file: LineFile::load(month_file(root, today.year(), today.month())),
            recur: LineFile::load(recur_file(root)),
            neighbors: vec![],
            tasks: vec![],
            task_index: TaskIndex::default(),
            tasks_scanned: None,
            form: AddForm::default(),
            msg: None,
            conflicts: vec![],
            upcoming: vec![],
        };
        v.load_month(today.year(), today.month());
        v
    }

    pub fn set_root(&mut self, root: &Path) {
        *self = CalendarView::new(root);
    }

    fn load_month(&mut self, year: i32, month: u32) {
        self.year = year;
        self.month = month;
        self.file = LineFile::load(month_file(&self.root, year, month));
        self.recur = LineFile::load(recur_file(&self.root));
        let (py, pm) = if month == 1 { (year - 1, 12) } else { (year, month - 1) };
        let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
        self.neighbors = [(py, pm), (ny, nm)]
            .iter()
            .flat_map(|(y, m)| LineFile::load(month_file(&self.root, *y, *m)).lines)
            .filter_map(|l| Event::parse(&l))
            .collect();
        self.conflicts = store::conflict_copies(&self.root.join(store::EVENTS));
        self.upcoming = upcoming(&self.root, &self.recur);
    }

    pub fn reload(&mut self) {
        self.load_month(self.year, self.month);
        self.tasks_scanned = None;
    }

    pub fn poll_disk(&mut self) {
        if self.file.changed_on_disk() || self.recur.changed_on_disk() {
            self.load_month(self.year, self.month);
        }
        if self.tasks_scanned.is_none_or(|t| t.elapsed().as_secs() > 10) {
            self.tasks = self.task_index.scan(&self.root);
            self.tasks_scanned = Some(std::time::Instant::now());
        }
    }

    fn shift(&mut self, delta: i32) {
        let total = self.year * 12 + self.month as i32 - 1 + delta;
        self.load_month(total.div_euclid(12), (total.rem_euclid(12) + 1) as u32);
    }

    /// 그날의 일정(이번 달 파일 + 이웃 달 + 반복).
    fn events_on(&self, d: NaiveDate) -> Vec<(Event, Option<usize>, bool)> {
        let mut v: Vec<(Event, Option<usize>, bool)> = vec![];
        if d.year() == self.year && d.month() == self.month {
            for (i, l) in self.file.lines.iter().enumerate() {
                if let Some(e) = Event::parse(l) {
                    if e.date == d {
                        v.push((e, Some(i), false));
                    }
                }
            }
        } else {
            v.extend(self.neighbors.iter().filter(|e| e.date == d).map(|e| (e.clone(), None, false)));
        }
        for (i, l) in self.recur.lines.iter().enumerate() {
            if let Some(r) = Recur::parse(l) {
                if r.occurs_on(d) {
                    v.push((r.as_event(d), Some(i), true));
                }
            }
        }
        v.sort_by_key(|(e, _, _)| e.start);
        v
    }

    fn is_red(&self, d: NaiveDate, events: &[(Event, Option<usize>, bool)]) -> bool {
        d.weekday() == Weekday::Sun || fixed_holiday(d).is_some() || events.iter().any(|(e, _, _)| e.is_holiday())
    }

    fn save_form(&mut self) {
        let title = self.form.title.trim().to_string();
        if title.is_empty() {
            self.msg = Some("제목을 입력하세요".into());
            return;
        }
        let (start, end) = match self.form.time.trim() {
            "" => (None, None),
            t => match parse_time_range(t) {
                Some((s, e)) => (Some(s), e),
                None => {
                    self.msg = Some("시간은 09:00 또는 09:00-10:30 형식으로".into());
                    return;
                }
            },
        };
        // 고치는 중이면 원래 줄을 지운다
        if let Some((path, idx)) = self.form.editing.take() {
            let mut f = LineFile::load(path);
            if idx < f.lines.len() {
                f.lines.remove(idx);
                let _ = f.save("");
            }
        }
        let d = self.selected;
        let r = if self.form.repeat == 0 {
            let ev = Event { date: d, start, end, title, done: self.form.task.then_some(false) };
            let mut f = LineFile::load(month_file(&self.root, d.year(), d.month()));
            f.lines.push(ev.to_line());
            f.save(&format!("# {}년 {}월 일정", d.year(), d.month()))
        } else {
            let rule = match self.form.repeat {
                1 => Rule::Weekly(d.weekday()),
                2 => Rule::Monthly(d.day()),
                _ => Rule::Yearly(d.month(), d.day()),
            };
            let rc = Recur { rule, start, end, title };
            let mut f = LineFile::load(recur_file(&self.root));
            f.lines.push(rc.to_line());
            f.save("# 반복 일정")
        };
        self.msg = Some(match r {
            Ok(()) => "저장했습니다".into(),
            Err(e) => format!("저장 실패: {e:#}"),
        });
        self.form = AddForm::default();
        self.load_month(self.year, self.month);
    }

    fn delete_line(&mut self, path: PathBuf, idx: usize) {
        let mut f = LineFile::load(path);
        if idx < f.lines.len() {
            f.lines.remove(idx);
            if let Err(e) = f.save("") {
                self.msg = Some(format!("저장 실패: {e:#}"));
            }
        }
        self.load_month(self.year, self.month);
    }

    fn toggle_event(&mut self, idx: usize) {
        if let Some(l) = self.file.lines.get(idx).cloned() {
            if let Some(mut e) = Event::parse(&l) {
                e.done = e.done.map(|d| !d);
                self.file.lines[idx] = e.to_line();
                let _ = self.file.save("");
            }
        }
        self.load_month(self.year, self.month);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, week_starts_monday: bool) -> Option<Action> {
        let mut action = None;
        if !self.conflicts.is_empty() {
            crate::conflict_banner(ui, &mut self.conflicts, &mut self.msg);
            if self.conflicts.is_empty() {
                self.reload();
            }
        }
        let today = chrono::Local::now().date_naive();
        ui.horizontal(|ui| {
            if ui.button("◀").clicked() {
                self.shift(-1);
            }
            ui.heading(format!("{}년 {}월", self.year, self.month));
            if ui.button("▶").clicked() {
                self.shift(1);
            }
            if ui.button("오늘").clicked() {
                self.load_month(today.year(), today.month());
                self.selected = today;
            }
            ui.separator();
            if ui.button("반복 일정 파일 열기").clicked() {
                let p = recur_file(&self.root);
                if !p.exists() {
                    let _ = store::write_text(&p, "# 반복 일정\n\n- 매년 12-25 성탄절\n");
                }
                action = Some(Action::OpenDoc(p));
            }
            if let Some(m) = &self.msg {
                ui.weak(m);
            }
        });
        ui.separator();

        egui::Panel::right("cal_day").default_size(320.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                if let Some(a) = self.day_panel(ui) {
                    action = Some(a);
                }
            });
        });

        // 달력 칸
        let first = NaiveDate::from_ymd_opt(self.year, self.month, 1).unwrap();
        let offset = if week_starts_monday { first.weekday().num_days_from_monday() } else { first.weekday().num_days_from_sunday() };
        let start = first - Duration::days(offset as i64);
        let names: Vec<&str> = if week_starts_monday { vec!["월", "화", "수", "목", "금", "토", "일"] } else { vec!["일", "월", "화", "수", "목", "금", "토"] };
        let avail = ui.available_size();
        let cw = (avail.x / 7.0).max(60.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        let ch = ((avail.y - 22.0) / 6.0).floor().max(56.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (i, n) in names.iter().enumerate() {
                let red = (week_starts_monday && i == 6) || (!week_starts_monday && i == 0);
                let blue = (week_starts_monday && i == 5) || (!week_starts_monday && i == 6);
                let c = if red { Color32::from_rgb(230, 90, 90) } else if blue { Color32::from_rgb(100, 150, 240) } else { ui.visuals().text_color() };
                ui.add_sized([cw, 20.0], egui::Label::new(RichText::new(*n).color(c).strong()));
            }
        });
        let diary_days: std::collections::HashSet<NaiveDate> = (0..42)
            .map(|i| start + Duration::days(i))
            .filter(|d| diary_path(&self.root, *d).exists())
            .collect();
        let mut clicked = None;
        let mut dbl = None;
        for week in 0..6 {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for wd in 0..7 {
                    let d = start + Duration::days(week * 7 + wd);
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(cw, ch), egui::Sense::click());
                    let p = ui.painter_at(rect);
                    let in_month = d.month() == self.month;
                    let vis = ui.visuals();
                    let bg = if d == self.selected {
                        vis.selection.bg_fill.gamma_multiply(0.5)
                    } else if resp.hovered() {
                        vis.faint_bg_color.gamma_multiply(2.0)
                    } else {
                        Color32::TRANSPARENT
                    };
                    p.rect_filled(rect.shrink(1.0), 4.0, bg);
                    p.rect_stroke(rect.shrink(0.5), 0.0, egui::Stroke::new(0.5, vis.widgets.noninteractive.bg_stroke.color), egui::StrokeKind::Inside);
                    let evs = self.events_on(d);
                    let mut color = if self.is_red(d, &evs) {
                        Color32::from_rgb(230, 90, 90)
                    } else if d.weekday() == Weekday::Sat {
                        Color32::from_rgb(100, 150, 240)
                    } else {
                        vis.text_color()
                    };
                    if !in_month {
                        color = color.gamma_multiply(0.4);
                    }
                    let num_pos = rect.min + egui::vec2(6.0, 4.0);
                    if d == today {
                        p.circle_filled(num_pos + egui::vec2(7.0, 8.0), 11.0, Color32::from_rgb(70, 130, 220));
                        color = Color32::WHITE;
                    }
                    p.text(num_pos, egui::Align2::LEFT_TOP, d.day().to_string(), egui::FontId::proportional(14.0), color);
                    if let Some(h) = fixed_holiday(d) {
                        p.text(rect.right_top() + egui::vec2(-4.0, 5.0), egui::Align2::RIGHT_TOP, h, egui::FontId::proportional(10.0), Color32::from_rgb(230, 90, 90).gamma_multiply(if in_month { 1.0 } else { 0.4 }));
                    }
                    if diary_days.contains(&d) {
                        p.text(rect.min + egui::vec2(28.0, 5.0), egui::Align2::LEFT_TOP, "✎", egui::FontId::proportional(11.0), Color32::from_rgb(160, 130, 220));
                    }
                    // 항목들
                    let tasks: Vec<&DocTask> = self.tasks.iter().filter(|t| t.date == d).collect();
                    let mut y = rect.min.y + 24.0;
                    let line_h = 15.0;
                    let max_lines = ((rect.max.y - y - 2.0) / line_h).floor().max(0.0) as usize;
                    let items: Vec<(String, Color32, bool)> = evs
                        .iter()
                        .map(|(e, _, rec)| {
                            let title = e.display_title();
                            let t = match e.start { Some(st) => format!("{} {title}", st.format("%H:%M")), None => title };
                            let c = if *rec { Color32::from_rgb(150, 120, 210) } else if e.done.is_some() { Color32::from_rgb(90, 170, 120) } else { Color32::from_rgb(70, 130, 220) };
                            (t, c, e.done == Some(true))
                        })
                        .chain(tasks.iter().map(|t| (t.title.clone(), Color32::from_rgb(200, 150, 60), t.done)))
                        .collect();
                    for (i, (text, c, done)) in items.iter().enumerate() {
                        if i >= max_lines {
                            break;
                        }
                        if i + 1 == max_lines && items.len() > max_lines {
                            p.text(egui::pos2(rect.min.x + 6.0, y), egui::Align2::LEFT_TOP, format!("+{}개 더", items.len() - i), egui::FontId::proportional(11.0), vis.weak_text_color());
                            break;
                        }
                        let bar = egui::Rect::from_min_size(egui::pos2(rect.min.x + 4.0, y + 1.0), egui::vec2(3.0, line_h - 3.0));
                        p.rect_filled(bar, 1.0, c.gamma_multiply(if in_month { 1.0 } else { 0.4 }));
                        let mut tc = vis.text_color().gamma_multiply(if in_month { 0.9 } else { 0.4 });
                        if *done {
                            tc = tc.gamma_multiply(0.5);
                        }
                        let galley = p.layout_no_wrap(text.clone(), egui::FontId::proportional(11.5), tc);
                        let clip = egui::Rect::from_min_max(egui::pos2(rect.min.x + 10.0, y), egui::pos2(rect.max.x - 3.0, y + line_h));
                        p.with_clip_rect(clip).galley(egui::pos2(rect.min.x + 10.0, y), galley, tc);
                        y += line_h;
                    }
                    if resp.clicked() {
                        clicked = Some(d);
                    }
                    if resp.double_clicked() {
                        dbl = Some(d);
                    }
                }
            });
        }
        if let Some(d) = clicked {
            self.selected = d;
            if d.month() != self.month || d.year() != self.year {
                self.load_month(d.year(), d.month());
            }
        }
        if let Some(d) = dbl {
            self.selected = d;
            self.form = AddForm::default();
            self.form.title.clear();
            ui.memory_mut(|m| m.request_focus(egui::Id::unique("cal_title")));
        }

        // 휠로 달 넘기기
        if ui.ui_contains_pointer() {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            if dy.abs() > 30.0 {
                self.shift(if dy > 0.0 { -1 } else { 1 });
            }
        }
        action
    }

    fn day_panel(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        let d = self.selected;
        ui.heading(format!("{}월 {}일 ({})", d.month(), d.day(), crate::weekday_ko(d)));
        if let Some(h) = fixed_holiday(d) {
            ui.colored_label(Color32::from_rgb(230, 90, 90), h);
        }
        let dp = diary_path(&self.root, d);
        ui.horizontal(|ui| {
            let label = if dp.exists() { "✎ 일기 보기" } else { "✎ 일기 쓰기" };
            if ui.button(label).clicked() {
                if !dp.exists() {
                    let _ = store::write_text(&dp, &format!("# {} ({})\n\n", d.format("%Y-%m-%d"), crate::weekday_ko(d)));
                }
                action = Some(Action::OpenDoc(dp.clone()));
            }
        });
        ui.separator();

        let evs = self.events_on(d);
        let mut toggle = None;
        let mut delete: Option<(PathBuf, usize)> = None;
        let mut edit: Option<(Event, PathBuf, usize, bool)> = None;
        if evs.is_empty() {
            ui.weak("일정 없음");
        }
        for (e, idx, rec) in &evs {
            ui.horizontal(|ui| {
                if let (Some(done), Some(i), false) = (e.done, idx, rec) {
                    let mut v = done;
                    if ui.checkbox(&mut v, "").changed() {
                        toggle = Some(*i);
                    }
                }
                if !e.time_label().is_empty() {
                    ui.monospace(e.time_label());
                }
                let mut t = RichText::new(&e.title);
                if e.done == Some(true) {
                    t = t.strikethrough().weak();
                }
                ui.label(t);
                if *rec {
                    ui.weak("(반복)");
                }
                if let Some(i) = idx {
                    let path = if *rec { recur_file(&self.root) } else { month_file(&self.root, d.year(), d.month()) };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("🗑").on_hover_text("지우기").clicked() {
                            delete = Some((path.clone(), *i));
                        }
                        if ui.small_button("✏").on_hover_text("고치기").clicked() {
                            edit = Some((e.clone(), path, *i, *rec));
                        }
                    });
                }
            });
        }
        let tasks: Vec<DocTask> = self.tasks.iter().filter(|t| t.date == d).cloned().collect();
        if !tasks.is_empty() {
            ui.add_space(4.0);
            ui.weak("문서 속 할 일");
            for t in tasks {
                ui.horizontal(|ui| {
                    let mut v = t.done;
                    if ui.checkbox(&mut v, "").changed() {
                        match toggle_doc_task(&t) {
                            Ok(()) => {
                                self.task_index.forget(&t.path);
                                self.tasks_scanned = None;
                            }
                            Err(e) => self.msg = Some(format!("{e:#}")),
                        }
                    }
                    ui.label(&t.title);
                    let doc = t.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    if ui.small_button(format!("📄 {doc}")).clicked() {
                        action = Some(Action::OpenDoc(t.path.clone()));
                    }
                });
            }
        }
        if let Some(i) = toggle {
            self.toggle_event(i);
        }
        if let Some((p, i)) = delete {
            self.delete_line(p, i);
        }
        if let Some((e, p, i, rec)) = edit {
            self.form = AddForm {
                title: e.title.clone(),
                time: e.time_label(),
                task: e.done.is_some(),
                repeat: if rec {
                    match Recur::parse(&LineFile::load(p.clone()).lines.get(i).cloned().unwrap_or_default()).map(|r| r.rule) {
                        Some(Rule::Weekly(_)) => 1,
                        Some(Rule::Monthly(_)) => 2,
                        _ => 3,
                    }
                } else {
                    0
                },
                editing: Some((p, i)),
            };
        }

        ui.separator();
        ui.strong(if self.form.editing.is_some() { "일정 고치기" } else { "일정 추가" });
        let r = ui.add(egui::TextEdit::singleline(&mut self.form.title).id(egui::Id::unique("cal_title")).hint_text("제목 (끝에 #휴일 → 빨간 날)").desired_width(f32::INFINITY));
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.form.time).hint_text("시간 09:00-10:00").desired_width(110.0));
            ui.checkbox(&mut self.form.task, "할 일");
        });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("cal_repeat").selected_text(REPEATS[self.form.repeat]).show_ui(ui, |ui| {
                for (i, r) in REPEATS.iter().enumerate() {
                    ui.selectable_value(&mut self.form.repeat, i, *r);
                }
            });
            if ui.button("저장").clicked() || enter {
                self.save_form();
            }
            if self.form.editing.is_some() && ui.button("취소").clicked() {
                self.form = AddForm::default();
            }
        });

        ui.separator();
        ui.strong("다가오는 2주");
        let mut jump = None;
        if self.upcoming.is_empty() && !self.tasks.iter().any(|t| !t.done && t.date >= chrono::Local::now().date_naive()) {
            ui.weak("예정된 일정이 없습니다");
        }
        let today = chrono::Local::now().date_naive();
        let mut merged: std::collections::BTreeMap<NaiveDate, Vec<String>> = self.upcoming.iter().cloned().collect();
        for t in self.tasks.iter().filter(|t| !t.done && t.date >= today && t.date < today + Duration::days(14)) {
            merged.entry(t.date).or_default().push(format!("☐ {}", t.title));
        }
        if !merged.is_empty() {
            for (day, items) in &merged {
                ui.horizontal_wrapped(|ui| {
                    let n = (*day - today).num_days();
                    let label = match n { 0 => "오늘".to_string(), 1 => "내일".to_string(), _ => format!("{}/{}({})", day.month(), day.day(), crate::weekday_ko(*day)) };
                    if ui.link(RichText::new(label).strong()).clicked() {
                        jump = Some(*day);
                    }
                    ui.label(items.join(" · "));
                });
            }
        }
        if let Some(d) = jump {
            self.selected = d;
            if d.month() != self.month || d.year() != self.year {
                self.load_month(d.year(), d.month());
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_lines() {
        let e = Event::parse("- [ ] 2026-12-14 09:00-10:30 팀 회의").unwrap();
        assert_eq!(e.date, NaiveDate::from_ymd_opt(2026, 12, 14).unwrap());
        assert_eq!(e.time_label(), "09:00-10:30");
        assert_eq!(e.title, "팀 회의");
        assert_eq!(e.done, Some(false));
        assert_eq!(e.to_line(), "- [ ] 2026-12-14 09:00-10:30 팀 회의");
        let e = Event::parse("- 2026-12-25 성탄절 #휴일").unwrap();
        assert!(e.is_holiday() && e.start.is_none() && e.done.is_none());
        assert!(Event::parse("# 2026년 12월 일정").is_none());
        assert!(Event::parse("- 장보기").is_none());
    }

    #[test]
    fn recurring() {
        let r = Recur::parse("- 매주 월 09:00 주간 회의").unwrap();
        assert_eq!(r.rule, Rule::Weekly(Weekday::Mon));
        assert!(r.occurs_on(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()));
        assert_eq!(r.to_line(), "- 매주 월 09:00 주간 회의");
        let r = Recur::parse("- 매월 31 카드값").unwrap();
        assert!(r.occurs_on(NaiveDate::from_ymd_opt(2027, 2, 28).unwrap()));
        let r = Recur::parse("- 매년 12-25 성탄절").unwrap();
        assert_eq!(r.rule, Rule::Yearly(12, 25));
        assert_eq!(r.title, "성탄절");
    }

    #[test]
    fn doc_tasks() {
        let (d, done, t) = parse_doc_task("  - [ ] 보고서 제출 📅 2026-12-20").unwrap();
        assert_eq!(d, NaiveDate::from_ymd_opt(2026, 12, 20).unwrap());
        assert!(!done);
        assert_eq!(t, "보고서 제출");
        assert!(parse_doc_task("- 날짜 2026-12-20 있는 일반 줄").is_none());
        assert!(parse_doc_task("- [x] 끝 2026-01-02").unwrap().1);
    }

    #[test]
    fn task_index_rereads_only_changed_files() {
        let dir = std::env::temp_dir().join(format!("ws-tasks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("문서")).unwrap();
        let (a, b) = (dir.join("문서/가.md"), dir.join("문서/나.md"));
        std::fs::write(&a, "- [ ] 보고서 2026-12-20\n").unwrap();
        std::fs::write(&b, "할 일 없음\n").unwrap();

        let mut idx = TaskIndex::default();
        let t = idx.scan(&dir);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].title.as_str(), t[0].done), ("보고서", false));
        assert_eq!(idx.files.len(), 2, "할 일이 없는 파일도 기억해야 다시 읽지 않는다");

        // 시각·크기가 그대로면 디스크 내용이 달라도 다시 읽지 않는다 = 캐시를 쓴다는 증거
        let stamp = std::fs::metadata(&a).unwrap().modified().unwrap();
        std::fs::write(&a, "- [x] 보고서 2026-12-20\n").unwrap();
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(stamp).unwrap();
        assert!(!idx.scan(&dir)[0].done);
        // 우리가 고친 파일은 잊게 하면 다시 읽는다
        idx.forget(&a);
        assert!(idx.scan(&dir)[0].done);

        // 크기가 달라지면 다시 읽고, 지운 파일은 빠진다
        std::fs::write(&b, "- [ ] 회의록 정리 2026-12-21\n- [ ] 장보기 2026-12-22\n").unwrap();
        assert_eq!(idx.scan(&dir).len(), 3);
        std::fs::remove_file(&a).unwrap();
        let t = idx.scan(&dir);
        assert_eq!(t.len(), 2);
        assert_eq!(idx.files.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
