//! 가계부: `가계부/YYYY-MM.csv` (UTF-8 BOM, 머리줄 `날짜,구분,분류,내용,금액,결제수단,메모`).

use crate::store;
use crate::WsSettings;
use anyhow::Result;
use chrono::{Datelike, NaiveDate};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use suite_ui::egui::{self, Color32, RichText};

pub const HEADER: &str = "날짜,구분,분류,내용,금액,결제수단,메모";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind { Income, Expense }

impl Kind {
    pub fn label(self) -> &'static str {
        match self { Kind::Income => "수입", Kind::Expense => "지출" }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub date: NaiveDate,
    pub kind: Kind,
    pub category: String,
    pub desc: String,
    pub amount: i64,
    pub method: String,
    pub memo: String,
}

// ---------- CSV ----------

pub fn csv_split(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

pub fn csv_field(s: &str) -> String {
    let s = s.replace(['\r', '\n'], " ");
    if s.contains([',', '"']) || s.starts_with(' ') || s.ends_with(' ') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

pub fn parse_amount(s: &str) -> Option<i64> {
    let t: String = s.chars().filter(|c| c.is_ascii_digit() || *c == '-').collect();
    if t.is_empty() { None } else { t.parse().ok() }
}

pub fn won(v: i64) -> String {
    let s = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0 { format!("-{out}") } else { out }
}

impl Entry {
    pub fn parse(line: &str) -> Option<Entry> {
        let f = csv_split(line);
        if f.len() < 5 {
            return None;
        }
        let date = NaiveDate::parse_from_str(f[0].trim(), "%Y-%m-%d").ok()?;
        let kind = match f[1].trim() {
            "수입" | "income" => Kind::Income,
            "지출" | "expense" => Kind::Expense,
            _ => return None,
        };
        let amount = parse_amount(&f[4])?;
        let get = |i: usize| f.get(i).map(|s| s.trim().to_string()).unwrap_or_default();
        Some(Entry { date, kind, category: get(2), desc: get(3), amount, method: get(5), memo: get(6) })
    }

    pub fn to_line(&self) -> String {
        [
            self.date.format("%Y-%m-%d").to_string(),
            self.kind.label().to_string(),
            csv_field(&self.category),
            csv_field(&self.desc),
            self.amount.to_string(),
            csv_field(&self.method),
            csv_field(&self.memo),
        ]
        .join(",")
    }

    fn matches(&self, q: &str) -> bool {
        q.is_empty()
            || [&self.category, &self.desc, &self.method, &self.memo].iter().any(|s| s.to_lowercase().contains(q))
    }
}

// ---------- 월 장부 ----------

pub struct Month {
    pub year: i32,
    pub month: u32,
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    /// 해석하지 못한 줄(보존)
    pub other: Vec<String>,
    pub mtime: Option<std::time::SystemTime>,
}

pub fn month_path(root: &Path, year: i32, month: u32) -> PathBuf {
    root.join(store::LEDGER).join(format!("{year:04}-{month:02}.csv"))
}

impl Month {
    pub fn load(root: &Path, year: i32, month: u32) -> Month {
        let path = month_path(root, year, month);
        let mut m = Month { year, month, path: path.clone(), entries: vec![], other: vec![], mtime: store::mtime(&path) };
        if let Ok(text) = store::read_text(&path) {
            for (i, line) in text.lines().enumerate() {
                if line.trim().is_empty() || (i == 0 && line.starts_with("날짜")) {
                    continue;
                }
                match Entry::parse(line) {
                    Some(e) => m.entries.push(e),
                    None => m.other.push(line.to_string()),
                }
            }
        }
        m
    }

    pub fn to_text(&self) -> String {
        let mut entries = self.entries.clone();
        entries.sort_by_key(|e| e.date);
        let mut s = String::from("\u{feff}");
        s.push_str(HEADER);
        s.push('\n');
        for e in &entries {
            s.push_str(&e.to_line());
            s.push('\n');
        }
        for o in &self.other {
            s.push_str(o);
            s.push('\n');
        }
        s
    }

    pub fn save(&mut self) -> Result<()> {
        if self.entries.is_empty() && self.other.is_empty() && !self.path.exists() {
            return Ok(());
        }
        store::write_text(&self.path, &self.to_text())?;
        self.mtime = store::mtime(&self.path);
        Ok(())
    }

    pub fn changed_on_disk(&self) -> bool {
        store::mtime(&self.path) != self.mtime
    }

    pub fn totals(&self) -> (i64, i64) {
        let inc = self.entries.iter().filter(|e| e.kind == Kind::Income).map(|e| e.amount).sum();
        let exp = self.entries.iter().filter(|e| e.kind == Kind::Expense).map(|e| e.amount).sum();
        (inc, exp)
    }

    pub fn by_category(&self, kind: Kind) -> Vec<(String, i64)> {
        let mut m: BTreeMap<String, i64> = BTreeMap::new();
        for e in self.entries.iter().filter(|e| e.kind == kind) {
            let k = if e.category.is_empty() { "(미분류)".to_string() } else { e.category.clone() };
            *m.entry(k).or_default() += e.amount;
        }
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by_key(|(_, a)| std::cmp::Reverse(*a));
        v
    }
}

// ---------- 화면 ----------

#[derive(PartialEq)]
enum Mode { Month, Year }

struct Form {
    date: String,
    kind: Kind,
    category: String,
    desc: String,
    amount: String,
    method: String,
    memo: String,
    /// 편집 중인 항목의 (원래 날짜, 목록 위치)
    editing: Option<usize>,
}

impl Form {
    fn new(date: NaiveDate) -> Form {
        Form {
            date: date.format("%Y-%m-%d").to_string(),
            kind: Kind::Expense,
            category: String::new(),
            desc: String::new(),
            amount: String::new(),
            method: String::new(),
            memo: String::new(),
            editing: None,
        }
    }
    fn from_entry(e: &Entry, idx: usize) -> Form {
        Form {
            date: e.date.format("%Y-%m-%d").to_string(),
            kind: e.kind,
            category: e.category.clone(),
            desc: e.desc.clone(),
            amount: won(e.amount),
            method: e.method.clone(),
            memo: e.memo.clone(),
            editing: Some(idx),
        }
    }
    fn to_entry(&self) -> std::result::Result<Entry, String> {
        let date = NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d").map_err(|_| "날짜는 2026-12-31 형식으로".to_string())?;
        let amount = parse_amount(&self.amount).ok_or("금액을 입력하세요")?;
        Ok(Entry {
            date,
            kind: self.kind,
            category: self.category.trim().to_string(),
            desc: self.desc.trim().to_string(),
            amount,
            method: self.method.trim().to_string(),
            memo: self.memo.trim().to_string(),
        })
    }
}

/// 한 달 합계: (월, 수입, 지출)
type MonthTotal = (u32, i64, i64);

pub struct LedgerView {
    root: PathBuf,
    cur: Month,
    mode: Mode,
    form: Form,
    filter: String,
    year_cache: Option<(i32, Vec<MonthTotal>)>,
    conflicts: Vec<PathBuf>,
    msg: Option<String>,
}

impl LedgerView {
    pub fn new(root: &Path) -> LedgerView {
        let today = chrono::Local::now().date_naive();
        let mut v = LedgerView {
            root: root.to_path_buf(),
            cur: Month::load(root, today.year(), today.month()),
            mode: Mode::Month,
            form: Form::new(today),
            filter: String::new(),
            year_cache: None,
            conflicts: vec![],
            msg: None,
        };
        v.refresh_conflicts();
        v
    }

    pub fn set_root(&mut self, root: &Path) {
        *self = LedgerView::new(root);
    }

    fn refresh_conflicts(&mut self) {
        self.conflicts = store::conflict_copies(&self.root.join(store::LEDGER));
    }

    /// 다른 기기·프로그램에서 바뀌었으면 다시 읽기(편집 중이 아닐 때).
    pub fn poll_disk(&mut self) {
        if self.cur.changed_on_disk() {
            self.cur = Month::load(&self.root, self.cur.year, self.cur.month);
            self.year_cache = None;
            self.refresh_conflicts();
        }
    }

    pub fn reload(&mut self) {
        self.cur = Month::load(&self.root, self.cur.year, self.cur.month);
        self.year_cache = None;
        self.refresh_conflicts();
    }

    fn go(&mut self, year: i32, month: u32) {
        self.cur = Month::load(&self.root, year, month);
        self.year_cache = None;
        let today = chrono::Local::now().date_naive();
        let d = if today.year() == year && today.month() == month {
            today
        } else {
            NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(today)
        };
        if self.form.editing.is_none() {
            self.form.date = d.format("%Y-%m-%d").to_string();
        }
    }

    fn shift(&mut self, delta: i32) {
        let total = self.cur.year * 12 + self.cur.month as i32 - 1 + delta;
        self.go(total.div_euclid(12), (total.rem_euclid(12) + 1) as u32);
    }

    fn submit(&mut self, settings: &mut WsSettings) {
        let e = match self.form.to_entry() {
            Ok(e) => e,
            Err(m) => {
                self.msg = Some(m);
                return;
            }
        };
        // 고칠 때는 기존 항목을 먼저 뺀다
        if let Some(i) = self.form.editing.take() {
            if i < self.cur.entries.len() {
                self.cur.entries.remove(i);
            }
        }
        let remember = |list: &mut Vec<String>, v: &str| {
            if !v.is_empty() && !list.iter().any(|x| x == v) {
                list.push(v.to_string());
            }
        };
        match e.kind {
            Kind::Expense => remember(&mut settings.expense_categories, &e.category),
            Kind::Income => remember(&mut settings.income_categories, &e.category),
        }
        remember(&mut settings.pay_methods, &e.method);

        let same_month = e.date.year() == self.cur.year && e.date.month() == self.cur.month;
        let result = if same_month {
            self.cur.entries.push(e.clone());
            self.cur.save()
        } else {
            // 다른 달 파일에 저장
            let r = self.cur.save();
            let mut other = Month::load(&self.root, e.date.year(), e.date.month());
            other.entries.push(e.clone());
            r.and(other.save())
        };
        self.msg = Some(match result {
            Ok(()) if same_month => format!("{} {}원 기록", e.kind.label(), won(e.amount)),
            Ok(()) => format!("{}월 장부에 기록했습니다", e.date.month()),
            Err(err) => format!("저장 실패: {err:#}"),
        });
        self.year_cache = None;
        let date = self.form.date.clone();
        self.form = Form::new(NaiveDate::parse_from_str(&date, "%Y-%m-%d").unwrap_or(e.date));
        self.form.kind = e.kind;
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, settings: &mut WsSettings) {
        if !self.conflicts.is_empty() {
            crate::conflict_banner(ui, &mut self.conflicts, &mut self.msg);
            if self.conflicts.is_empty() {
                self.reload();
            }
        }
        ui.horizontal(|ui| {
            if ui.button("◀").clicked() {
                self.shift(if self.mode == Mode::Year { -12 } else { -1 });
            }
            let title = match self.mode {
                Mode::Month => format!("{}년 {}월", self.cur.year, self.cur.month),
                Mode::Year => format!("{}년", self.cur.year),
            };
            ui.heading(title);
            if ui.button("▶").clicked() {
                self.shift(if self.mode == Mode::Year { 12 } else { 1 });
            }
            if ui.button("이번 달").clicked() {
                let t = chrono::Local::now().date_naive();
                self.go(t.year(), t.month());
            }
            ui.separator();
            ui.selectable_value(&mut self.mode, Mode::Month, "월별");
            ui.selectable_value(&mut self.mode, Mode::Year, "연간");
            ui.separator();
            if ui.button("파일 위치").on_hover_text("CSV 파일은 엑셀로도 열 수 있습니다").clicked() {
                let p = if self.cur.path.exists() { self.cur.path.clone() } else { self.root.join(store::LEDGER) };
                let _ = std::fs::create_dir_all(self.root.join(store::LEDGER));
                suite_ui::reveal(&p);
            }
            if let Some(m) = &self.msg {
                ui.weak(m);
            }
        });
        ui.separator();
        match self.mode {
            Mode::Month => self.month_ui(ui, settings),
            Mode::Year => self.year_ui(ui),
        }
    }

    fn form_ui(&mut self, ui: &mut egui::Ui, settings: &mut WsSettings) {
        let editing = self.form.editing.is_some();
        ui.strong(if editing { "항목 고치기" } else { "새 항목" });
        egui::Grid::new("ledger_form").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label("날짜");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.form.date).desired_width(100.0));
                if ui.small_button("오늘").clicked() {
                    self.form.date = chrono::Local::now().date_naive().format("%Y-%m-%d").to_string();
                }
            });
            ui.end_row();
            ui.label("구분");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.form.kind, Kind::Expense, "지출");
                ui.selectable_value(&mut self.form.kind, Kind::Income, "수입");
            });
            ui.end_row();
            ui.label("분류");
            let cats = match self.form.kind {
                Kind::Expense => &settings.expense_categories,
                Kind::Income => &settings.income_categories,
            };
            combo_text(ui, "cat", &mut self.form.category, cats);
            ui.end_row();
            ui.label("내용");
            ui.add(egui::TextEdit::singleline(&mut self.form.desc).desired_width(180.0));
            ui.end_row();
            ui.label("금액");
            let r = ui.add(egui::TextEdit::singleline(&mut self.form.amount).desired_width(120.0).hint_text("원"));
            if r.lost_focus() {
                if let Some(v) = parse_amount(&self.form.amount) {
                    self.form.amount = won(v);
                }
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.end_row();
            ui.label("결제수단");
            combo_text(ui, "method", &mut self.form.method, &settings.pay_methods.clone());
            ui.end_row();
            ui.label("메모");
            ui.add(egui::TextEdit::singleline(&mut self.form.memo).desired_width(180.0));
            ui.end_row();
            if enter {
                self.submit(settings);
            }
        });
        ui.horizontal(|ui| {
            if ui.button(if editing { "고친 내용 저장" } else { "＋ 기록 (Enter)" }).clicked() {
                self.submit(settings);
            }
            if editing && ui.button("취소").clicked() {
                let d = self.form.date.clone();
                self.form = Form::new(NaiveDate::parse_from_str(&d, "%Y-%m-%d").unwrap_or_else(|_| chrono::Local::now().date_naive()));
            }
        });
    }

    fn month_ui(&mut self, ui: &mut egui::Ui, settings: &mut WsSettings) {
        let (inc, exp) = self.cur.totals();
        egui::Panel::right("ledger_side").default_size(300.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.form_ui(ui, settings);
                ui.separator();
                ui.strong("이번 달 요약");
                egui::Grid::new("ledger_sum").num_columns(2).show(ui, |ui| {
                    ui.label("수입");
                    ui.label(RichText::new(format!("{}원", won(inc))).color(Color32::from_rgb(90, 160, 255)));
                    ui.end_row();
                    ui.label("지출");
                    ui.label(RichText::new(format!("{}원", won(exp))).color(Color32::from_rgb(240, 110, 100)));
                    ui.end_row();
                    ui.label("남은 돈");
                    ui.strong(format!("{}원", won(inc - exp)));
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.strong("분류별 지출");
                bars(ui, &self.cur.by_category(Kind::Expense), exp, Color32::from_rgb(240, 110, 100));
                let incs = self.cur.by_category(Kind::Income);
                if !incs.is_empty() {
                    ui.add_space(6.0);
                    ui.strong("분류별 수입");
                    bars(ui, &incs, inc, Color32::from_rgb(90, 160, 255));
                }
            });
        });

        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("🔍 내용·분류 검색").desired_width(200.0));
            ui.weak(format!("{}건", self.cur.entries.len()));
        });
        let q = self.filter.to_lowercase();
        let mut order: Vec<usize> = (0..self.cur.entries.len()).filter(|&i| self.cur.entries[i].matches(&q)).collect();
        order.sort_by_key(|&i| std::cmp::Reverse((self.cur.entries[i].date, i)));
        let mut edit = None;
        let mut delete = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            egui::Grid::new("ledger_rows").striped(true).num_columns(7).spacing([14.0, 6.0]).min_col_width(40.0).show(ui, |ui| {
                for h in ["날짜", "분류", "내용", "금액", "결제수단", "메모", ""] {
                    ui.strong(h);
                }
                ui.end_row();
                for &i in &order {
                    let e = &self.cur.entries[i];
                    ui.label(format!("{} ({})", e.date.format("%m-%d"), crate::weekday_ko(e.date)));
                    ui.label(&e.category);
                    ui.label(&e.desc);
                    let (sign, color) = match e.kind {
                        Kind::Income => ("+", Color32::from_rgb(90, 160, 255)),
                        Kind::Expense => ("-", Color32::from_rgb(240, 110, 100)),
                    };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("{sign}{}", won(e.amount))).color(color).monospace());
                    });
                    ui.label(&e.method);
                    ui.weak(&e.memo);
                    ui.horizontal(|ui| {
                        if ui.small_button("✏").on_hover_text("고치기").clicked() {
                            edit = Some(i);
                        }
                        if ui.small_button("🗑").on_hover_text("지우기").clicked() {
                            delete = Some(i);
                        }
                    });
                    ui.end_row();
                }
            });
            if self.cur.entries.is_empty() {
                ui.add_space(20.0);
                ui.weak("이 달에는 기록이 없습니다. 오른쪽에서 기록을 추가하세요.");
            }
        });
        if let Some(i) = edit {
            self.form = Form::from_entry(&self.cur.entries[i], i);
        }
        if let Some(i) = delete {
            let e = self.cur.entries.remove(i);
            self.form.editing = None;
            self.msg = Some(match self.cur.save() {
                Ok(()) => format!("지움: {} {}원", e.desc, won(e.amount)),
                Err(err) => format!("저장 실패: {err:#}"),
            });
            self.year_cache = None;
        }
    }

    fn year_ui(&mut self, ui: &mut egui::Ui) {
        let year = self.cur.year;
        if self.year_cache.as_ref().map(|(y, _)| *y) != Some(year) {
            let rows = (1..=12)
                .map(|m| {
                    let mm = Month::load(&self.root, year, m);
                    let (i, e) = mm.totals();
                    (m, i, e)
                })
                .collect();
            self.year_cache = Some((year, rows));
        }
        let rows = self.year_cache.as_ref().map(|(_, r)| r.clone()).unwrap_or_default();
        let max = rows.iter().map(|(_, i, e)| (*i).max(*e)).max().unwrap_or(0).max(1);
        let (ti, te): (i64, i64) = rows.iter().fold((0, 0), |a, r| (a.0 + r.1, a.1 + r.2));
        ui.horizontal(|ui| {
            ui.label(format!("연 수입 {}원", won(ti)));
            ui.separator();
            ui.label(format!("연 지출 {}원", won(te)));
            ui.separator();
            ui.strong(format!("남은 돈 {}원", won(ti - te)));
        });
        ui.add_space(8.0);
        let mut open = None;
        egui::Grid::new("ledger_year").striped(true).num_columns(5).spacing([16.0, 8.0]).show(ui, |ui| {
            for h in ["월", "수입", "지출", "남은 돈", ""] {
                ui.strong(h);
            }
            ui.end_row();
            for (m, i, e) in rows {
                if ui.link(format!("{m}월")).clicked() {
                    open = Some(m);
                }
                ui.monospace(won(i));
                ui.monospace(won(e));
                ui.monospace(won(i - e));
                let (rect, _) = ui.allocate_exact_size(egui::vec2(260.0, 16.0), egui::Sense::hover());
                let p = ui.painter();
                let wi = rect.width() * i as f32 / max as f32;
                let we = rect.width() * e as f32 / max as f32;
                p.rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(wi, 7.0)), 2.0, Color32::from_rgb(90, 160, 255));
                p.rect_filled(egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 9.0), egui::vec2(we, 7.0)), 2.0, Color32::from_rgb(240, 110, 100));
                ui.end_row();
            }
        });
        if let Some(m) = open {
            self.go(year, m);
            self.mode = Mode::Month;
        }
    }
}

/// 목록에서 고르거나 직접 입력하는 칸.
fn combo_text(ui: &mut egui::Ui, id: &str, value: &mut String, options: &[String]) {
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(value).desired_width(130.0));
        egui::ComboBox::from_id_salt(id).selected_text("").width(20.0).show_ui(ui, |ui| {
            for o in options {
                if ui.selectable_label(value == o, o).clicked() {
                    *value = o.clone();
                }
            }
        });
    });
}

fn bars(ui: &mut egui::Ui, items: &[(String, i64)], total: i64, color: Color32) {
    let total = total.max(1);
    for (name, amount) in items {
        ui.horizontal(|ui| {
            ui.add_sized([80.0, 16.0], egui::Label::new(name.as_str()).truncate());
            let (rect, _) = ui.allocate_exact_size(egui::vec2(110.0, 12.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 2.0, ui.visuals().faint_bg_color);
            let w = rect.width() * (*amount as f32 / total as f32);
            ui.painter().rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(w, rect.height())), 2.0, color);
            ui.weak(format!("{} ({:.0}%)", won(*amount), *amount as f64 * 100.0 / total as f64));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_roundtrip() {
        let e = Entry {
            date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            kind: Kind::Expense,
            category: "식비".into(),
            desc: "점심, \"김밥\"".into(),
            amount: 8500,
            method: "카드".into(),
            memo: String::new(),
        };
        let line = e.to_line();
        assert_eq!(line, "2026-12-05,지출,식비,\"점심, \"\"김밥\"\"\",8500,카드,");
        assert_eq!(Entry::parse(&line).unwrap(), e);
        assert_eq!(won(1234567), "1,234,567");
        assert_eq!(won(-1000), "-1,000");
        assert_eq!(parse_amount("₩12,000"), Some(12000));
    }

    #[test]
    fn month_file_keeps_unknown_lines() {
        let dir = std::env::temp_dir().join(format!("ws-ledger-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = month_path(&dir, 2026, 12);
        store::write_text(&p, "\u{feff}날짜,구분,분류,내용,금액,결제수단,메모\n2026-12-01,수입,월급,,3000000,,\n이상한 줄\n2026-12-02,지출,식비,커피,4500,카드,\n").unwrap();
        let mut m = Month::load(&dir, 2026, 12);
        assert_eq!(m.entries.len(), 2);
        assert_eq!(m.other, vec!["이상한 줄"]);
        assert_eq!(m.totals(), (3000000, 4500));
        m.save().unwrap();
        let again = Month::load(&dir, 2026, 12);
        assert_eq!(again.entries, m.entries);
        assert_eq!(again.other, m.other);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
