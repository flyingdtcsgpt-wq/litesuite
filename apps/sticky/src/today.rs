//! "오늘 일정" 쪽지: 워크스페이스 달력의 오늘 일정(`일정/YYYY-MM.md`, `일정/반복.md`)을 보여 준다.
//!
//! 할 일로 적은 일정은 여기서 체크할 수 있고, 아래 칸에 `14:00 치과`처럼 적어 오늘 일정을 더할 수 있다.
//! 달력과 같은 파일을 읽고 쓰므로 한쪽에서 고치면 다른 쪽에도 보인다.

use chrono::{Datelike, Local, NaiveDate};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};
use suite_core::schedule::{self, Event};
use suite_ui::egui::{self, Color32, RichText};

pub struct Today {
    root: PathBuf,
    day: NaiveDate,
    events: Vec<(Event, bool)>,
    /// 읽었을 때 두 파일의 수정 시각
    stamp: (Option<SystemTime>, Option<SystemTime>),
    checked: Instant,
    input: String,
    pub(crate) problem: Option<String>,
    /// 다른 날에 넣었을 때 알려 주는 말
    notice: Option<String>,
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl Today {
    pub fn new(root: PathBuf) -> Today {
        let mut t = Today { root, day: Local::now().date_naive(), events: vec![], stamp: (None, None), checked: Instant::now(), input: String::new(), problem: None, notice: None };
        t.reload();
        t
    }

    fn files(&self) -> (PathBuf, PathBuf) {
        (schedule::month_file(&self.root, self.day.year(), self.day.month()), schedule::recur_file(&self.root))
    }

    fn reload(&mut self) {
        let (month, recur) = self.files();
        self.stamp = (mtime(&month), mtime(&recur));
        self.events = schedule::day_events(&self.root, self.day);
        self.checked = Instant::now();
    }

    /// 날이 바뀌었거나 파일이 바뀌었으면 다시 읽는다. 몇 초에 한 번만 살핀다.
    pub fn refresh(&mut self) {
        if self.checked.elapsed().as_secs() < 3 {
            return;
        }
        self.checked = Instant::now();
        let today = Local::now().date_naive();
        let (month, recur) = self.files();
        if today != self.day || (mtime(&month), mtime(&recur)) != self.stamp {
            self.day = today;
            self.reload();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, ink: Color32, open_calendar: &mut bool) {
        let weekday = schedule::weekday_name(self.day.weekday());
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("오늘 · {}월 {}일 ({weekday})", self.day.month(), self.day.day())).strong().color(ink).size(15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("📅").color(ink)).frame(false)).on_hover_text("달력 열기 (워크스페이스)").clicked() {
                    *open_calendar = true;
                }
            });
        });
        ui.add_space(2.0);
        let mut toggle = None;
        if self.events.is_empty() {
            ui.label(RichText::new("오늘 일정이 없습니다").color(ink.gamma_multiply(0.55)));
        }
        for (i, (e, repeat)) in self.events.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if let Some(mut done) = e.done {
                    if ui.checkbox(&mut done, "").changed() {
                        toggle = Some(i);
                    }
                }
                // 시간 없는 할 일은 체크 상자만으로 충분하다
                let time = e.time_label();
                if !time.is_empty() || e.done.is_none() {
                    ui.label(RichText::new(if time.is_empty() { "종일".to_string() } else { time }).monospace().color(ink.gamma_multiply(0.7)));
                }
                let mut title = RichText::new(e.display_title()).color(if e.is_holiday() { Color32::from_rgb(200, 40, 40) } else { ink });
                if e.done == Some(true) {
                    title = title.strikethrough().color(ink.gamma_multiply(0.5));
                }
                ui.label(title);
                if *repeat {
                    ui.label(RichText::new("↻").color(ink.gamma_multiply(0.5))).on_hover_text("반복 일정");
                }
            });
        }
        if let Some(i) = toggle {
            if let Err(e) = self.toggle(i) {
                self.problem = Some(format!("{e:#}"));
            }
        }
        ui.add_space(6.0);
        // 목록 길이가 바뀌어도 같은 칸으로 남도록 이름을 붙인다(Enter 뒤에 이어서 적을 수 있게)
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .id(ui.make_persistent_id("today-add"))
                .hint_text("＋ 14:00 치과 · [ ] 할 일 · 내일 …")
                .desired_width(f32::INFINITY)
                .text_color(ink),
        )
        .on_hover_text("Enter로 오늘 일정에 넣습니다.\n14:00 치과 · 09:00-10:00 회의 · 회식(종일)\n[ ] 로 시작하면 체크하는 할 일\n내일 · 모레 · 12/24 로 시작하면 그날에");
        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.input.trim().is_empty() {
            match self.add(&self.input.clone()) {
                Ok(()) => {
                    self.input.clear();
                    field.request_focus();
                }
                Err(e) => self.problem = Some(format!("{e:#}")),
            }
        }
        if let Some(p) = &self.problem {
            ui.label(RichText::new(p).small().color(Color32::from_rgb(200, 40, 40)));
        } else if let Some(n) = &self.notice {
            ui.label(RichText::new(n).small().color(ink.gamma_multiply(0.6)));
        }
    }

    /// 할 일로 적은 일정의 체크를 바꿔 그 달 파일에 쓴다.
    fn toggle(&mut self, i: usize) -> anyhow::Result<()> {
        let (event, repeat) = &self.events[i];
        if *repeat {
            return Ok(());
        }
        let path = self.files().0;
        let text = read(&path);
        let mut flipped = event.clone();
        flipped.done = event.done.map(|d| !d);
        let mut hit = false;
        let lines: Vec<String> = text
            .lines()
            .map(|l| {
                if !hit && Event::parse(l).as_ref() == Some(event) {
                    hit = true;
                    flipped.to_line()
                } else {
                    l.to_string()
                }
            })
            .collect();
        anyhow::ensure!(hit, "달력 파일에서 그 일정을 찾지 못했습니다(다른 곳에서 바뀌었을 수 있습니다)");
        write(&path, &lines)?;
        self.reload();
        Ok(())
    }

    /// `14:00 치과`, `09:00-10:00 회의`, `회식`(종일)을 오늘 일정으로 더한다.
    /// `내일`·`모레`·`12/24`로 시작하면 그날 달력에 넣는다.
    fn add(&mut self, input: &str) -> anyhow::Result<()> {
        let (day, line) = add_line(self.day, input).ok_or_else(|| anyhow::anyhow!("일정으로 읽을 수 없습니다 — 예: 14:00 치과"))?;
        let path = schedule::month_file(&self.root, day.year(), day.month());
        let text = read(&path);
        let mut lines: Vec<String> = text.lines().map(String::from).collect();
        if lines.is_empty() {
            lines.push(format!("# {}년 {}월 일정", day.year(), day.month()));
            lines.push(String::new());
        }
        lines.push(line);
        write(&path, &lines)?;
        self.problem = None;
        self.notice = (day != self.day).then(|| format!("{}월 {}일 ({})에 넣었습니다", day.month(), day.day(), schedule::weekday_name(day.weekday())));
        self.reload();
        Ok(())
    }
}

/// 칸에 적은 것을 (그날, 일정 줄)로. `[ ]`로 시작하면 할 일(체크 상자)로 적고,
/// `내일`·`모레`·`12/24`·`12월 24일`로 시작하면 그날로 한다.
fn add_line(today: NaiveDate, input: &str) -> Option<(NaiveDate, String)> {
    let mut words: Vec<&str> = input.split_whitespace().collect();
    let mut todo = false;
    let mut day = today;
    loop {
        match words.first().copied() {
            Some("[ ]" | "[]") => todo = true,
            Some("[") if words.get(1) == Some(&"]") => {
                todo = true;
                words.remove(0);
            }
            Some("오늘") => day = today,
            Some("내일") => day = today.succ_opt()?,
            Some("모레") => day = today.succ_opt()?.succ_opt()?,
            Some(w) => match day_of(today, w, words.get(1).copied()) {
                Some((d, used)) => {
                    day = d;
                    words.drain(..used - 1);
                }
                None => break,
            },
            None => return None,
        }
        words.remove(0);
    }
    let rest = words.join(" ");
    let line = format!("- {}{} {rest}", if todo { "[ ] " } else { "" }, day.format("%Y-%m-%d"));
    Event::parse(&line).filter(|e| !e.title.is_empty()).map(|e| (day, e.to_line()))
}

/// `12/24`(한 낱말) 또는 `12월 24일`(두 낱말)을 날짜로. 지난 날이면 내년으로 본다. 쓴 낱말 수도 돌려준다.
fn day_of(today: NaiveDate, w: &str, next: Option<&str>) -> Option<(NaiveDate, usize)> {
    let (m, d, used) = if let Some((m, d)) = w.split_once('/') {
        (m.parse().ok()?, d.parse().ok()?, 1)
    } else {
        let m = w.strip_suffix('월')?.parse().ok()?;
        let d = next?.strip_suffix('일')?.parse().ok()?;
        (m, d, 2)
    };
    let this_year = NaiveDate::from_ymd_opt(today.year(), m, d)?;
    let date = if this_year < today { NaiveDate::from_ymd_opt(today.year() + 1, m, d)? } else { this_year };
    Some((date, used))
}

fn read(path: &Path) -> String {
    std::fs::read(path).map(|b| suite_core::textdoc::decode(&b).0).unwrap_or_default()
}

fn write(path: &Path, lines: &[String]) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = lines.join("\n");
    text.push('\n');
    suite_core::fsutil::atomic_write(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_lines_become_schedule_lines() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let line = |s: &str| add_line(day, s).map(|(_, l)| l);
        assert_eq!(line("14:00  치과").as_deref(), Some("- 2026-12-14 14:00 치과"));
        assert_eq!(line("09:00-10:00 회의").as_deref(), Some("- 2026-12-14 09:00-10:00 회의"));
        assert_eq!(line("회식").as_deref(), Some("- 2026-12-14 회식"));
        assert_eq!(line("14:00").as_deref(), None, "제목 없는 일정은 받지 않는다");
        assert_eq!(line("[ ] 10:00 보고서").as_deref(), Some("- [ ] 2026-12-14 10:00 보고서"));
        assert_eq!(line("내일 10:00 은행").as_deref(), Some("- 2026-12-15 10:00 은행"));
        assert_eq!(line("[ ] 모레 택배 받기").as_deref(), Some("- [ ] 2026-12-16 택배 받기"));
        assert_eq!(line("내일 [ ] 숙제").as_deref(), Some("- [ ] 2026-12-15 숙제"));
        assert_eq!(line("12/24 19:00 성탄 저녁").as_deref(), Some("- 2026-12-24 19:00 성탄 저녁"));
        assert_eq!(line("1월 3일 신년회").as_deref(), Some("- 2027-01-03 신년회"), "지난 날짜는 내년");
        assert_eq!(line("12월 회의").as_deref(), Some("- 2026-12-14 12월 회의"), "날짜가 아니면 제목");
        assert_eq!(line("1/2/3 계획").as_deref(), Some("- 2026-12-14 1/2/3 계획"));
        assert_eq!(line("내일").as_deref(), None);
    }

    #[test]
    fn todos_are_checked_in_the_calendar_file() {
        let root = std::env::temp_dir().join(format!("lite-sticky-today-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut t = Today::new(root.clone());
        let day = t.day;
        t.add("10:00 보고서 내기").unwrap();
        let month = schedule::month_file(&root, day.year(), day.month());
        let text = read(&month);
        assert!(text.starts_with(&format!("# {}년 {}월 일정\n\n", day.year(), day.month())), "{text}");
        std::fs::write(&month, format!("{text}- [ ] {} 운동\n", day.format("%Y-%m-%d"))).unwrap();
        t.reload();
        let i = t.events.iter().position(|(e, _)| e.title == "운동").unwrap();
        t.toggle(i).unwrap();
        assert!(read(&month).contains(&format!("- [x] {} 운동", day.format("%Y-%m-%d"))));
        t.add("[ ] 숙제").unwrap();
        assert!(t.events.iter().any(|(e, _)| e.title == "숙제" && e.done == Some(false)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
