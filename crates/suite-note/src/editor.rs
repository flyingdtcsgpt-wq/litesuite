//! 글 사이에 그림과 재생 막대가 보이는 편집기.
//!
//! 글은 처음부터 끝까지 `TextEdit` 하나다. 그래서 선택·되돌리기·찾기가 보통 글상자와 똑같이 된다.
//! 그 위에 두 가지를 얹는다.
//!
//! - **배치(layouter)**: 줄 종류에 따라 글꼴을 바꾼다(제목은 크게, 끝낸 일은 흐리게 줄 긋기).
//!   그림·녹음 줄은 첫 글자의 줄 높이를 키워 그 줄 아래에 빈칸을 만든다.
//! - **덧그림**: 그 빈칸에 그림과 재생 막대를, `[ ]` 자리에 체크 상자를, `=`로 끝난 줄 뒤에 계산한 답을 그린다.
//!
//! 그림·녹음 줄의 원래 글(`![그림](첨부/…)`)은 커서가 그 줄에 있을 때만 보인다.

use crate::images::{Images, Slot};
use crate::scan::{self, Kind};
use std::cell::RefCell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use suite_ui::egui::{self, text::CCursor, text::CCursorRange, text::LayoutJob, Align, Color32, FontId, Rect, Sense, Stroke, TextFormat};

/// 편집기를 품은 쪽이 맡는 일.
pub trait Host {
    /// 녹음 줄 아래 칸에 재생 막대를 그린다(칸은 가로로 길고 높이는 [`AUDIO_HEIGHT`]).
    fn audio(&mut self, ui: &mut egui::Ui, file: &Path, label: &str);
}

/// 녹음을 재생하지 않는 쪽(붙임쪽지)이 쓰는 기본값: 이름만 보여 주고, 누르면 기본 프로그램으로 연다.
pub struct NoHost;

impl Host for NoHost {
    fn audio(&mut self, ui: &mut egui::Ui, file: &Path, label: &str) {
        if ui.button(format!("▶ {label}")).on_hover_text("기본 프로그램으로 열기").clicked() {
            suite_ui::open_default(file);
        }
    }
}

/// 재생 막대 칸의 높이.
pub const AUDIO_HEIGHT: f32 = 30.0;
/// 그림을 보여 주는 가장 큰 크기.
const IMAGE_MAX: egui::Vec2 = egui::vec2(720.0, 520.0);

pub struct Options<'a> {
    pub id: egui::Id,
    /// 메모 파일. 첨부 주소(`첨부/…`)의 기준이다
    pub note: &'a Path,
    pub font_size: f32,
    pub monospace: bool,
    pub wrap: bool,
    /// 이번 프레임에 글상자로 초점을 옮긴다
    pub focus: bool,
    pub hint: &'a str,
    /// 글자색(색종이 위에 쓰는 붙임쪽지용). None이면 테마 색
    pub text_color: Option<Color32>,
    pub min_rows: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// 그림을 두 번 눌렀다(크게 보기)
    OpenImage(PathBuf),
    /// `[3:12]`를 눌렀다. 그 줄 위에서 가장 가까운 녹음과 초
    Seek { audio: Option<PathBuf>, secs: u32 },
}

pub struct Output {
    pub changed: bool,
    pub response: egui::Response,
    pub events: Vec<Event>,
    /// 커서(선택)의 글자 범위
    pub cursor: Option<CCursorRange>,
}

#[derive(Default)]
pub struct NoteEditor {
    pub images: Images,
    /// 지난 프레임에 찾아 둔 것들(키 입력 처리에 쓴다)
    marks: Marks,
    /// 다음에 그릴 때 이 글자가 보이게 화면을 옮긴다
    reveal: Option<usize>,
    /// 다음에 그릴 때 고를 글자 범위
    select: Option<Range<usize>>,
    /// 찾은 곳(글자 범위). 글상자에 초점이 없으면 고른 표시가 보이지 않으므로 따로 칠한다
    found: Option<Range<usize>>,
}

#[derive(Default)]
struct Marks {
    embeds: Vec<Embed>,
    checks: Vec<Check>,
    answers: Vec<Answer>,
    stamps: Vec<Stamp>,
    links: Vec<Link>,
}

struct Embed {
    /// 줄 첫 글자의 글자 번호
    chr: usize,
    /// 줄의 글자 수(줄바꿈 제외)
    chars: usize,
    /// 줄의 바이트 범위(줄바꿈 제외)
    line: Range<usize>,
    kind: EmbedKind,
    /// 줄 아래 빈칸에 그릴 크기
    size: egui::Vec2,
    /// 원래 글이 보이는 중인가(커서가 이 줄에 있다)
    raw_visible: bool,
    first: char,
}

enum EmbedKind {
    Image { file: PathBuf, alt: String },
    Audio { file: PathBuf, label: String },
}

struct Check {
    chr: usize,
    bytes: Range<usize>,
    done: bool,
}

struct Answer {
    /// 줄 끝의 글자 번호·바이트 위치
    chr: usize,
    at: usize,
    line_start: usize,
    text: String,
}

struct Stamp {
    chr: Range<usize>,
    secs: u32,
    audio: Option<PathBuf>,
}

/// 글 속의 웹 주소.
struct Link {
    chr: Range<usize>,
    url: String,
}

/// 글꼴과 색.
struct Look {
    font: FontId,
    mono: FontId,
    caption: FontId,
    caption_height: f32,
    color: Color32,
    weak: Color32,
    strong: Color32,
    link: Color32,
}

impl Look {
    fn new(ui: &egui::Ui, opt: &Options) -> Look {
        let v = ui.visuals();
        // 보통 글상자와 같은 글자색(밝은 쪽). 안내 글 같은 흐린 색은 여기서 바탕 쪽으로 섞어 만든다
        let color = opt.text_color.unwrap_or_else(|| v.widgets.inactive.text_color());
        let blend = |a: Color32, b: Color32, t: f32| {
            let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
            Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
        };
        let (weak, strong) = match opt.text_color {
            // 색종이 위: 바탕색을 모르니 글자색을 옅게 해서 흐린 색을 만든다
            Some(c) => (c.gamma_multiply(0.55), c),
            None => (blend(color, v.window_fill(), 0.45), v.strong_text_color()),
        };
        let font = if opt.monospace { FontId::monospace(opt.font_size) } else { FontId::proportional(opt.font_size) };
        let caption = FontId::proportional((opt.font_size * 0.8).max(9.0));
        let caption_height = ui.fonts_mut(|f| f.row_height(&caption));
        Look { font, mono: FontId::monospace(opt.font_size), caption, caption_height, color, weak, strong, link: v.hyperlink_color }
    }

    fn base(&self) -> TextFormat {
        TextFormat::simple(self.font.clone(), self.color)
    }
}

/// 그림을 보여 줄 크기: 화면 배율을 뺀 제 크기 그대로, 너무 크면 너비·높이 한도에 맞춘다.
fn image_size(natural: Option<[u32; 2]>, max_width: f32, pixels_per_point: f32) -> egui::Vec2 {
    let Some([w, h]) = natural.filter(|s| s[0] > 0 && s[1] > 0) else { return egui::vec2(220.0_f32.min(max_width), 44.0) };
    let size = egui::vec2(w as f32, h as f32) / pixels_per_point;
    let limit = egui::vec2(max_width.clamp(40.0, IMAGE_MAX.x), IMAGE_MAX.y);
    let scale = (limit.x / size.x).min(limit.y / size.y).min(1.0);
    (size * scale).round().max(egui::vec2(8.0, 8.0))
}

/// 글을 놓을 자리.
struct Page<'a> {
    /// 메모 파일(첨부 주소의 기준)
    note: &'a Path,
    /// 글을 접는 너비(접지 않으면 무한대)
    wrap_width: f32,
    /// 보이는 너비(그림은 이보다 넓게 그리지 않는다)
    view_width: f32,
    pixels_per_point: f32,
    /// 커서의 바이트 위치
    cursor: Option<usize>,
}

/// 글을 훑어 배치할 글(글꼴 조각)과 덧그릴 것들을 만든다.
fn build(text: &str, look: &Look, page: &Page, images: &mut Images) -> (LayoutJob, Marks) {
    let Page { note, wrap_width, view_width, pixels_per_point, cursor } = *page;
    let mut job = LayoutJob { text: String::with_capacity(text.len()), ..Default::default() };
    job.wrap.max_width = wrap_width;
    let mut marks = Marks::default();
    let mut chr = 0usize;
    let mut last_audio: Option<PathBuf> = None;
    let mut after_picture = false;
    let weak = TextFormat::simple(look.font.clone(), look.weak);
    let hidden = TextFormat::simple(look.font.clone(), Color32::TRANSPARENT);

    for line in scan::lines(text) {
        let t = line.text;
        let chars = t.chars().count();
        let has_newline = line.end() < text.len();
        let nl = if has_newline { "\n" } else { "" };
        match &line.kind {
            Kind::Image { .. } | Kind::Audio { .. } => {
                let (kind, size) = match &line.kind {
                    Kind::Image { alt, target } => {
                        let file = crate::attach::resolve(note, target);
                        let size = image_size(images.dims(&file), view_width, pixels_per_point);
                        (EmbedKind::Image { file, alt: alt.to_string() }, size)
                    }
                    Kind::Audio { label, target } => {
                        let file = crate::attach::resolve(note, target);
                        last_audio = Some(file.clone());
                        (EmbedKind::Audio { file, label: label.to_string() }, egui::vec2(view_width.clamp(120.0, 460.0), AUDIO_HEIGHT))
                    }
                    _ => unreachable!(),
                };
                let raw_visible = cursor.is_some_and(|c| (line.start..=line.end()).contains(&c));
                // 첫 글자가 줄 높이를 정한다(줄 = 글 한 줄 + 빈칸). 높이를 준 글자는 가운데에 놓이므로 숨기고,
                // 원래 글이 보일 때는 덧그림에서 제자리에 따로 그린다.
                let first = t.chars().next().unwrap_or(' ');
                let tall = (look.caption_height + size.y + 8.0).round();
                let strut = TextFormat { line_height: Some(tall), ..TextFormat::simple(look.caption.clone(), Color32::TRANSPARENT) };
                let rest = TextFormat { valign: Align::TOP, ..TextFormat::simple(look.caption.clone(), if raw_visible { look.weak } else { Color32::TRANSPARENT }) };
                job.append(&t[..first.len_utf8()], 0.0, strut);
                job.append(&t[first.len_utf8()..], 0.0, rest.clone());
                job.append(nl, 0.0, rest);
                marks.embeds.push(Embed { chr, chars, line: line.start..line.end(), kind, size, raw_visible, first });
            }
            Kind::Heading(level) => {
                let scale = [1.6, 1.35, 1.2, 1.1, 1.05, 1.0][(*level as usize - 1).min(5)];
                let font = FontId::new((look.font.size * scale).round(), look.font.family.clone());
                let indent = t.len() - t.trim_start().len();
                let body = (indent + *level as usize + 1).min(t.len());
                job.append(&t[..body], 0.0, TextFormat::simple(font.clone(), look.weak));
                job.append(&t[body..], 0.0, TextFormat::simple(font.clone(), look.strong));
                job.append(nl, 0.0, TextFormat::simple(font, look.strong));
            }
            Kind::Quote | Kind::Rule => {
                job.append(t, 0.0, weak.clone());
                job.append(nl, 0.0, weak.clone());
            }
            Kind::Code => {
                // 울타리 줄 자체는 흐리게, 그 안의 글만 또렷하게
                let fence = ["```", "~~~"].iter().any(|f| t.trim_start().starts_with(f));
                let f = TextFormat::simple(look.mono.clone(), if fence { look.weak } else { look.color });
                job.append(t, 0.0, f.clone());
                job.append(nl, 0.0, f);
            }
            Kind::Plain => {
                let mut from = 0;
                // 그림 바로 아래의 `출처:` 줄은 그림 설명처럼 작고 흐리게 보인다
                let caption = after_picture && t.trim_start().starts_with("출처:");
                let font = if caption { look.caption.clone() } else { look.font.clone() };
                let mut body = TextFormat::simple(font.clone(), if caption { look.weak } else { look.color });
                if let Some((range, done)) = &line.check {
                    let (a, b) = (range.start - line.start, range.end - line.start);
                    // `- ` 말머리와 대괄호는 숨기고 그 자리에 상자를 그린다(번호 목록의 번호는 보인다)
                    let marker_hidden = t[..a].trim_start().len() == 2;
                    job.append(&t[..a], 0.0, if marker_hidden { hidden.clone() } else { weak.clone() });
                    // 대괄호 세 글자는 너비가 같은 글꼴로 놓는다: `[ ]`와 `[x]`의 너비가 같아야 상자와 뒤의 글이 줄마다 가지런하다
                    job.append(&t[a..b], 0.0, TextFormat::simple(FontId::monospace(look.font.size * 0.65), Color32::TRANSPARENT));
                    marks.checks.push(Check { chr: chr + t[..a].chars().count(), bytes: range.clone(), done: *done });
                    from = b;
                    if *done {
                        // 상자 바로 뒤의 빈칸에는 줄을 긋지 않는다(상자에 줄이 붙어 보인다)
                        let gap = t[b..].len() - t[b..].trim_start().len();
                        job.append(&t[b..b + gap], 0.0, hidden.clone());
                        from = b + gap;
                        body = TextFormat { strikethrough: Stroke::new(1.0, look.weak), ..weak.clone() };
                    }
                }
                // 누를 수 있는 것들: 녹음 시각 표시와 웹 주소
                let mut spans: Vec<(Range<usize>, Option<u32>)> = scan::timestamps(t).into_iter().map(|(r, secs)| (r, Some(secs))).collect();
                spans.extend(scan::urls(t).into_iter().map(|r| (r, None)));
                spans.sort_by_key(|(r, _)| r.start);
                let link = TextFormat { underline: Stroke::new(1.0, look.link), ..TextFormat::simple(font.clone(), look.link) };
                for (range, secs) in spans {
                    if range.start < from {
                        continue;
                    }
                    job.append(&t[from..range.start], 0.0, body.clone());
                    job.append(&t[range.clone()], 0.0, link.clone());
                    let c0 = chr + t[..range.start].chars().count();
                    let chars = c0..c0 + t[range.clone()].chars().count();
                    match secs {
                        Some(secs) => marks.stamps.push(Stamp { chr: chars, secs, audio: last_audio.clone() }),
                        None => marks.links.push(Link { chr: chars, url: t[range.clone()].to_string() }),
                    }
                    from = range.end;
                }
                job.append(&t[from..], 0.0, body.clone());
                job.append(nl, 0.0, body);
                if t.trim_end().ends_with('=') {
                    if let Some(answer) = crate::calc::line_answer(t) {
                        marks.answers.push(Answer { chr: chr + chars, at: line.end(), line_start: line.start, text: answer });
                    }
                }
            }
        }
        after_picture = matches!(line.kind, Kind::Image { .. });
        chr += chars + 1;
    }
    if job.sections.is_empty() {
        job.append("", 0.0, look.base());
    }
    (job, marks)
}

/// 글자 번호로 화면의 줄과 가로 위치를 찾는다. 앞에서부터 차례로 물으면 줄 목록을 한 번만 훑는다.
struct RowFinder<'a> {
    galley: &'a egui::Galley,
    row: usize,
    start: usize,
}

struct Spot {
    x: f32,
    top: f32,
    bottom: f32,
    row: usize,
}

impl<'a> RowFinder<'a> {
    fn new(galley: &'a egui::Galley) -> Self {
        RowFinder { galley, row: 0, start: 0 }
    }

    fn at(&mut self, chr: usize) -> Option<Spot> {
        if chr < self.start {
            (self.row, self.start) = (0, 0);
        }
        loop {
            let row = self.galley.rows.get(self.row)?;
            let len = row.char_count_excluding_newline().0;
            let last = self.row + 1 == self.galley.rows.len();
            // 자동으로 접힌 줄의 끝은 다음 줄의 처음으로 친다
            if chr < self.start + len || (chr == self.start + len && (row.ends_with_newline || last)) {
                let x = row.pos.x + row.x_offset(egui::text::CharIndex(chr - self.start));
                return Some(Spot { x, top: row.min_y(), bottom: row.max_y(), row: self.row });
            }
            self.start += row.char_count_including_newline().0;
            self.row += 1;
        }
    }

    /// 글자 범위를 덮는 네모들(화면 줄마다 하나).
    fn rects(&mut self, chars: Range<usize>) -> Vec<Rect> {
        let mut out = vec![];
        let Some(first) = self.at(chars.start) else { return out };
        let (mut index, mut start) = (first.row, self.start);
        while let Some(row) = self.galley.rows.get(index) {
            if start >= chars.end && !out.is_empty() {
                break;
            }
            let len = row.char_count_excluding_newline().0;
            let a = chars.start.max(start) - start;
            let b = chars.end.saturating_sub(start).min(len);
            if a <= b {
                let x = |col: usize| row.pos.x + row.x_offset(egui::text::CharIndex(col));
                out.push(Rect::from_min_max(egui::pos2(x(a), row.min_y()), egui::pos2(x(b).max(x(a) + 3.0), row.max_y())));
            }
            if start + len >= chars.end {
                break;
            }
            start += row.char_count_including_newline().0;
            index += 1;
        }
        out
    }

    /// 한 줄 안에 있는 글자 범위의 네모. 두 줄에 걸치면 None.
    fn span(&mut self, chars: Range<usize>) -> Option<Rect> {
        let a = self.at(chars.start)?;
        // 끝은 "마지막 글자의 오른쪽"이다. 그 글자가 줄 끝이면 다음 줄 처음으로 넘어가 버리므로 따로 구한다
        let row = self.galley.rows.get(a.row)?;
        let end_col = chars.end.checked_sub(self.start)?;
        if end_col > row.char_count_excluding_newline().0 {
            return None;
        }
        let right = row.pos.x + row.x_offset(egui::text::CharIndex(end_col));
        Some(Rect::from_min_max(egui::pos2(a.x, a.top), egui::pos2(right, a.bottom)))
    }
}

/// 덧그림을 누른 결과로 글에 할 일.
enum Edit {
    Toggle(Range<usize>),
    Answer { at: usize, text: String },
    Remove(Range<usize>),
}

impl NoteEditor {
    pub fn show(&mut self, ui: &mut egui::Ui, text: &mut String, opt: &Options, host: &mut dyn Host) -> Output {
        let ctx = ui.ctx().clone();
        let id = opt.id;
        self.images.begin_frame();
        let look = Look::new(ui, opt);
        let mut changed = false;
        let wanted = self.select.take().map(|r| CCursorRange::two(CCursor::new(r.start), CCursor::new(r.end)));
        if let Some(range) = wanted {
            set_range(&ctx, id, range);
        }
        let had_focus = ui.memory(|m| m.has_focus(id));
        if had_focus {
            changed |= self.keys(ui, id, text);
        }

        let before = cursor_range(&ctx, id);
        // 초점이 없을 때는 그림 줄의 원래 글을 보이지 않는다
        let cursor_byte = before.filter(|_| had_focus || opt.focus).map(|r| byte_index(text, r.primary.index.0));
        let view_width = ui.available_width();
        let pixels_per_point = ctx.pixels_per_point();
        let found = RefCell::new(Marks::default());
        let out = {
            let images = &mut self.images;
            let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
                let page = Page { note: opt.note, wrap_width: if opt.wrap { wrap_width } else { f32::INFINITY }, view_width: view_width.min(wrap_width), pixels_per_point, cursor: cursor_byte };
                let (job, marks) = build(buf.as_str(), &look, &page, images);
                *found.borrow_mut() = marks;
                ui.fonts_mut(|f| f.layout_job(job))
            };
            egui::TextEdit::multiline(text)
                .id(id)
                // 글꼴은 줄 높이(최소 높이 계산)에만 쓰인다. 글자는 배치 함수가 정한다
                .font(look.font.clone())
                .frame(egui::Frame::NONE)
                .desired_width(f32::INFINITY)
                .desired_rows(opt.min_rows)
                // Tab은 탭 글자를 넣고, Esc를 눌러도 글상자가 초점을 놓지 않는다
                .event_filter(egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true })
                .hint_text(egui::RichText::new(opt.hint).color(look.weak))
                .layouter(&mut layouter)
                .show(ui)
        };
        if opt.focus {
            out.response.request_focus();
            // 초점이 없던 글상자는 그리면서 선택을 풀어 버린다. 초점을 주는 김에 다시 넣는다
            if let Some(range) = wanted {
                set_range(&ctx, id, range);
            }
        }
        changed |= out.response.changed();
        if changed || out.response.has_focus() {
            self.found = None;
        }
        let marks = found.into_inner();
        let after = cursor_range(&ctx, id);
        // 커서가 그림 줄에 들어가거나 나오면 원래 글을 보이거나 숨겨야 하므로 한 번 더 그린다
        if before.map(|r| r.primary.index) != after.map(|r| r.primary.index) {
            ctx.request_repaint();
        }

        if let Some(spot) = self.reveal.take().and_then(|chr| RowFinder::new(&out.galley).at(chr)) {
            let at = Rect::from_min_max(egui::pos2(spot.x, spot.top), egui::pos2(spot.x + 1.0, spot.bottom)).translate(out.galley_pos.to_vec2());
            ui.scroll_to_rect(at.expand2(egui::vec2(0.0, 60.0)), None);
        }

        let mut events = vec![];
        let mut edits: Vec<Edit> = vec![];
        self.overlays(ui, &out, &marks, &look, opt, host, &mut events, &mut edits);
        self.marks = marks;

        for edit in edits {
            changed = true;
            match edit {
                Edit::Toggle(at) => scan::toggle_check(text, at),
                Edit::Answer { at, text: answer } => {
                    let insert = format!(" {answer}");
                    shift_cursor(&ctx, id, text[..at].chars().count(), insert.chars().count() as isize);
                    text.insert_str(at, &insert);
                }
                Edit::Remove(line) => {
                    // 줄바꿈까지 지운다
                    let end = (line.end + 1).min(text.len());
                    shift_cursor(&ctx, id, text[..line.start].chars().count(), -(text[line.start..end].chars().count() as isize));
                    text.replace_range(line.start..end, "");
                }
            }
            ctx.request_repaint();
        }
        Output { changed, response: out.response.response, events, cursor: after }
    }

    /// 글자 범위를 고르고, 다음에 그릴 때 그 자리가 보이게 한다(찾기).
    ///
    /// 글상자에 초점이 없으면(찾기 칸에서 Enter를 누르는 동안) 고른 표시 대신 같은 자리를 칠해 보여 준다.
    /// 그때 커서는 찾은 글 끝에 놓인다.
    pub fn select(&mut self, chars: Range<usize>) {
        self.reveal = Some(chars.start);
        self.found = Some(chars.clone());
        self.select = Some(chars);
    }

    /// 다른 메모를 열었다: 그림, 커서, 되돌리기 기록을 모두 비운다.
    /// (되돌리기 기록을 남기면 Ctrl+Z가 앞 메모의 글을 이 메모에 되살려 놓는다.)
    pub fn reset(&mut self, ctx: &egui::Context, id: egui::Id) {
        self.images.clear();
        self.marks = Marks::default();
        (self.reveal, self.select, self.found) = (None, None, None);
        egui::text_edit::TextEditState::default().store(ctx, id);
    }

    /// 커서 자리에 글을 넣는다(고른 글이 있으면 바꾼다). 커서는 넣은 글 뒤로 간다.
    pub fn insert(&mut self, ctx: &egui::Context, id: egui::Id, text: &mut String, what: &str) {
        let (from, to) = selected_bytes(ctx, id, text);
        text.replace_range(from..to, what);
        self.put_cursor(ctx, id, text, from + what.len());
    }

    /// 글의 `at`(바이트) 자리에 글을 넣는다. 그 뒤에 있던 커서는 함께 밀려, 쓰던 자리가 그대로 남는다.
    pub fn insert_at(&mut self, ctx: &egui::Context, id: egui::Id, text: &mut String, at: usize, what: &str) {
        let chr = text[..at].chars().count();
        text.insert_str(at, what);
        shift_cursor(ctx, id, chr, what.chars().count() as isize);
    }

    /// 그림·녹음처럼 줄을 통째로 차지하는 것을 넣는다. 커서가 있는 줄이 비어 있으면 그 줄에, 아니면 그 아랫줄에 넣고,
    /// 커서는 넣은 것 바로 아래 빈 줄에 둔다(이어서 쓰거나 또 넣기 좋게).
    pub fn insert_block(&mut self, ctx: &egui::Context, id: egui::Id, text: &mut String, block: &str) {
        let caret = selected_bytes(ctx, id, text).1;
        let caret = place_block(text, caret, block);
        self.put_cursor(ctx, id, text, caret);
    }

    /// 커서가 있는(또는 고른) 줄들의 앞머리를 켜거나 끈다.
    pub fn toggle_prefix(&mut self, ctx: &egui::Context, id: egui::Id, text: &mut String, prefix: Prefix) {
        let (from, to) = selected_bytes(ctx, id, text);
        let first = line_at(text, from).start;
        let last = line_at(text, to).end;
        let changed = toggled(&text[first..last], prefix);
        let end = first + changed.len();
        text.replace_range(first..last, &changed);
        self.put_cursor(ctx, id, text, end);
    }

    /// 커서를 바이트 위치 `at`에 두고, 다음에 그릴 때 그 자리가 보이게 한다.
    fn put_cursor(&mut self, ctx: &egui::Context, id: egui::Id, text: &str, at: usize) {
        let chr = text[..at.min(text.len())].chars().count();
        set_cursor(ctx, id, chr);
        self.reveal = Some(chr);
        self.found = None;
    }

    /// 글상자보다 먼저 받아야 하는 키: 계산 줄의 Tab, 목록 줄의 Enter.
    fn keys(&mut self, ui: &egui::Ui, id: egui::Id, text: &mut String) -> bool {
        let ctx = ui.ctx();
        let Some(range) = cursor_range(ctx, id) else { return false };
        if !range.is_empty() {
            return false;
        }
        let caret = byte_index(text, range.primary.index.0);
        let line = line_at(text, caret);
        // 한글을 조합하는 중에는 Enter·Tab이 조합을 끝내는 데 쓰인다
        let composing = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Ime(_))));
        if composing {
            return false;
        }
        let pressed = |key: egui::Key| ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: k, pressed: true, modifiers, .. } if *k == key && modifiers.is_none())));
        let swallow = |key: egui::Key| ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { key: k, modifiers, .. } if *k == key && modifiers.is_none())));

        if pressed(egui::Key::Tab) {
            if let Some(answer) = self.marks.answers.iter().find(|a| a.line_start == line.start && a.at == line.end) {
                // 지난 프레임의 답이 지금 글과 맞는지 다시 계산해 확인한다
                if crate::calc::line_answer(&text[line.clone()]).as_deref() == Some(answer.text.as_str()) {
                    swallow(egui::Key::Tab);
                    let insert = format!(" {}", answer.text);
                    text.insert_str(line.end, &insert);
                    set_cursor(ctx, id, text[..line.end + insert.len()].chars().count());
                    return true;
                }
            }
        }
        if pressed(egui::Key::Enter) {
            if let Some(c) = scan::continuation(&text[line.clone()]) {
                if c.empty {
                    // 빈 항목에서 Enter: 말머리를 지우고 목록을 끝낸다
                    swallow(egui::Key::Enter);
                    text.replace_range(line.clone(), "");
                    set_cursor(ctx, id, text[..line.start].chars().count());
                    return true;
                }
                if caret >= line.start + c.len {
                    swallow(egui::Key::Enter);
                    let insert = format!("\n{}", c.prefix);
                    text.insert_str(caret, &insert);
                    set_cursor(ctx, id, text[..caret + insert.len()].chars().count());
                    return true;
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn overlays(&mut self, ui: &mut egui::Ui, out: &egui::text_edit::TextEditOutput, marks: &Marks, look: &Look, opt: &Options, host: &mut dyn Host, events: &mut Vec<Event>, edits: &mut Vec<Edit>) {
        let ctx = ui.ctx().clone();
        let origin = out.galley_pos.to_vec2();
        let galley = &*out.galley;
        // `text_clip_rect`는 글이 차지한 너비까지만이다. 그림과 답은 그보다 오른쪽에도 그리므로 글상자 전체로 자른다
        let clip = out.response.rect.intersect(ui.clip_rect());
        let painter = ui.painter().with_clip_rect(clip);
        let id = opt.id;
        let row_height = ui.fonts_mut(|f| f.row_height(&look.font));

        // 찾은 곳
        if let Some(found) = &self.found {
            let fill = ui.visuals().selection.bg_fill.gamma_multiply(0.55);
            for rect in RowFinder::new(galley).rects(found.clone()) {
                let rect = rect.translate(origin);
                if clip.intersects(rect) {
                    painter.rect_filled(rect, 2.0, fill);
                }
            }
        }

        // 그림과 녹음
        let mut rows = RowFinder::new(galley);
        for e in &marks.embeds {
            let Some(spot) = rows.at(e.chr) else { continue };
            let top = spot.top + origin.y;
            let content = Rect::from_min_size(egui::pos2(out.galley_pos.x, top + look.caption_height + 2.0), e.size);
            if !clip.intersects(Rect::from_min_max(egui::pos2(content.left(), top), content.max)) {
                continue;
            }
            if e.raw_visible {
                painter.text(egui::pos2(spot.x + origin.x, top), egui::Align2::LEFT_TOP, e.first, look.caption.clone(), look.weak);
            }
            match &e.kind {
                EmbedKind::Image { file, alt } => {
                    if !e.raw_visible && !alt.is_empty() && !["그림", "스케치"].contains(&alt.as_str()) {
                        painter.text(egui::pos2(content.left(), top), egui::Align2::LEFT_TOP, alt, look.caption.clone(), look.weak);
                    }
                    let resp = ui.interact(content, id.with(("image", e.line.start)), Sense::click());
                    match self.images.get(&ctx, file) {
                        Slot::Ready { texture, .. } => {
                            egui::Image::from_texture((texture.id(), content.size())).corner_radius(4.0).paint_at(ui, content);
                        }
                        Slot::Loading => {
                            painter.rect_filled(content, 4.0, ui.visuals().faint_bg_color);
                            painter.text(content.center(), egui::Align2::CENTER_CENTER, "그림 불러오는 중…", look.caption.clone(), look.weak);
                        }
                        Slot::Failed(why) => {
                            painter.rect_filled(content, 4.0, ui.visuals().faint_bg_color);
                            let name = file.file_name().unwrap_or_default().to_string_lossy();
                            painter.text(content.left_center() + egui::vec2(8.0, 0.0), egui::Align2::LEFT_CENTER, format!("⚠ {name}: {why}"), look.caption.clone(), look.weak);
                        }
                    }
                    if resp.hovered() {
                        painter.rect_stroke(content, 4.0, Stroke::new(1.5, look.link), egui::StrokeKind::Inside);
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.double_clicked() {
                        events.push(Event::OpenImage(file.clone()));
                    } else if resp.clicked() {
                        // 한 번 누르면 그 줄에 커서를 둔다: 원래 글이 보이고, 여느 줄처럼 지우거나 옮길 수 있다
                        set_cursor(&ctx, id, e.chr + e.chars);
                        ui.memory_mut(|m| m.request_focus(id));
                        ctx.request_repaint();
                    }
                    let resp = resp.on_hover_text("두 번 누르면 크게 봅니다 · 오른쪽 단추: 메뉴");
                    resp.context_menu(|ui| {
                        if ui.button("크게 보기").clicked() {
                            events.push(Event::OpenImage(file.clone()));
                            ui.close();
                        }
                        if ui.button("파일 위치 열기").clicked() {
                            suite_ui::reveal(file);
                            ui.close();
                        }
                        if ui.button("메모에서 빼기").on_hover_text("그림 줄만 지웁니다. 파일은 첨부 폴더에 남습니다").clicked() {
                            edits.push(Edit::Remove(e.line.clone()));
                            ui.close();
                        }
                    });
                }
                EmbedKind::Audio { file, label } => {
                    if !e.raw_visible {
                        painter.text(egui::pos2(content.left(), top), egui::Align2::LEFT_TOP, label, look.caption.clone(), look.weak);
                    }
                    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("audio", e.line.start)).max_rect(content).layout(egui::Layout::left_to_right(Align::Center)));
                    child.set_clip_rect(clip.intersect(content.expand(2.0)));
                    host.audio(&mut child, file, label);
                }
            }
        }

        // 체크 상자
        let mut rows = RowFinder::new(galley);
        for c in &marks.checks {
            let Some(rect) = rows.span(c.chr..c.chr + 3).map(|r| r.translate(origin)) else { continue };
            if !clip.intersects(rect) {
                continue;
            }
            let side = (look.font.size * 0.9).round().min(row_height);
            let boxed = Rect::from_min_size(egui::pos2(rect.left(), (rect.center().y - side / 2.0).round()), egui::vec2(side, side));
            let resp = ui.interact(boxed.expand(3.0), id.with(("check", c.bytes.start)), Sense::click());
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if c.done {
                painter.rect_filled(boxed, 3.0, look.link);
                let (a, b, d) = (boxed.left_center() + egui::vec2(side * 0.22, 0.0), boxed.center_bottom() + egui::vec2(-side * 0.08, -side * 0.24), boxed.right_top() + egui::vec2(-side * 0.2, side * 0.26));
                let stroke = Stroke::new((side * 0.13).max(1.4), Color32::WHITE);
                painter.line_segment([a, b], stroke);
                painter.line_segment([b, d], stroke);
            } else {
                let color = if resp.hovered() { look.link } else { look.weak };
                painter.rect_stroke(boxed, 3.0, Stroke::new(1.4, color), egui::StrokeKind::Inside);
            }
            if resp.clicked() {
                edits.push(Edit::Toggle(c.bytes.clone()));
            }
        }

        // 계산한 답
        let caret = out.cursor_range.filter(|r| r.is_empty()).map(|r| r.primary.index.0);
        let mut rows = RowFinder::new(galley);
        for a in &marks.answers {
            let Some(spot) = rows.at(a.chr) else { continue };
            let pos = egui::pos2(spot.x + origin.x + look.font.size * 0.35, spot.top + origin.y);
            if !clip.y_range().contains(pos.y) && !clip.y_range().contains(spot.bottom + origin.y) {
                continue;
            }
            let rect = painter.text(pos, egui::Align2::LEFT_TOP, &a.text, look.font.clone(), look.link.gamma_multiply(0.75));
            let resp = ui.interact(rect.expand(2.0), id.with(("answer", a.line_start)), Sense::click());
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                painter.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, look.link));
            }
            let on_line = caret.is_some_and(|c| c == a.chr);
            if on_line {
                painter.text(rect.right_top() + egui::vec2(8.0, (rect.height() - look.caption_height) / 2.0), egui::Align2::LEFT_TOP, "Tab: 답 적기", look.caption.clone(), look.weak);
            }
            if resp.on_hover_text("누르면 답을 적습니다").clicked() {
                edits.push(Edit::Answer { at: a.at, text: a.text.clone() });
            }
        }

        // 웹 주소: Ctrl을 누른 채 누르면 연다(그냥 누르면 보통 글처럼 커서가 놓인다)
        let ctrl = ui.input(|i| i.modifiers.command);
        let mut rows = RowFinder::new(galley);
        for l in &marks.links {
            for (part, rect) in rows.rects(l.chr.clone()).into_iter().enumerate() {
                let rect = rect.translate(origin);
                if !clip.intersects(rect) {
                    continue;
                }
                let sense = if ctrl { Sense::click() } else { Sense::hover() };
                let resp = ui.interact(rect, id.with(("link", l.chr.start, part)), sense);
                if ctrl && resp.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.on_hover_text("Ctrl+클릭: 브라우저로 열기").clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(&l.url));
                }
            }
        }

        // 녹음 시각 표시
        let mut rows = RowFinder::new(galley);
        for s in &marks.stamps {
            let Some(rect) = rows.span(s.chr.clone()).map(|r| r.translate(origin)) else { continue };
            if !clip.intersects(rect) {
                continue;
            }
            let resp = ui.interact(rect, id.with(("stamp", s.chr.start)), Sense::click());
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.on_hover_text("이 시각부터 녹음 듣기").clicked() {
                events.push(Event::Seek { audio: s.audio.clone(), secs: s.secs });
            }
        }
    }
}

// ───────────────────────── 커서와 글 고치기 ─────────────────────────

/// 글상자의 커서(선택) 범위.
pub fn cursor_range(ctx: &egui::Context, id: egui::Id) -> Option<CCursorRange> {
    egui::text_edit::TextEditState::load(ctx, id)?.cursor.char_range()
}

/// 커서를 글자 번호 `chr`로 옮긴다(선택은 푼다).
pub fn set_cursor(ctx: &egui::Context, id: egui::Id, chr: usize) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(chr))));
    state.store(ctx, id);
}

fn set_range(ctx: &egui::Context, id: egui::Id, range: CCursorRange) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(range));
    state.store(ctx, id);
}

/// 글자 번호 `at` 뒤가 `delta` 글자만큼 늘거나 줄 때, 그 뒤에 있던 커서를 같이 옮긴다.
/// 지워지는 구간 안에 있던 커서는 그 시작으로 간다.
fn shift_cursor(ctx: &egui::Context, id: egui::Id, at: usize, delta: isize) {
    let Some(mut state) = egui::text_edit::TextEditState::load(ctx, id) else { return };
    let Some(range) = state.cursor.char_range() else { return };
    let moved = |c: CCursor| -> CCursor {
        match c.index.0 {
            i if i <= at => c,
            i => CCursor::new((i as isize + delta).max(at as isize) as usize),
        }
    };
    state.cursor.set_char_range(Some(CCursorRange::two(moved(range.secondary), moved(range.primary))));
    state.store(ctx, id);
}

/// 글자 번호 → 바이트 위치.
pub fn byte_index(text: &str, chr: usize) -> usize {
    text.char_indices().nth(chr).map(|(i, _)| i).unwrap_or(text.len())
}

/// `at`(바이트)이 든 줄의 범위(줄바꿈 제외).
pub fn line_at(text: &str, at: usize) -> Range<usize> {
    let at = at.min(text.len());
    let start = text[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = text[at..].find('\n').map(|i| i + at).unwrap_or(text.len());
    start..end
}

/// 고른 글. 고른 것이 없으면 빈 글.
pub fn selection<'t>(ctx: &egui::Context, id: egui::Id, text: &'t str) -> &'t str {
    match cursor_range(ctx, id) {
        Some(r) if !r.is_empty() => {
            let (a, b) = selected_bytes(ctx, id, text);
            &text[a..b]
        }
        _ => "",
    }
}

/// 고른 글의 바이트 범위(고른 것이 없으면 커서 자리, 커서도 없으면 글 끝).
fn selected_bytes(ctx: &egui::Context, id: egui::Id, text: &str) -> (usize, usize) {
    match cursor_range(ctx, id) {
        Some(r) => {
            let [a, b] = r.sorted_cursors();
            (byte_index(text, a.index.0), byte_index(text, b.index.0))
        }
        None => (text.len(), text.len()),
    }
}

/// 줄을 통째로 차지하는 `block`을 `caret`(바이트)이 있는 줄에 넣고, 커서를 둘 바이트 위치를 돌려준다.
/// 그 줄이 비어 있으면 그 줄에, 아니면 그 아랫줄에 넣는다. 넣은 것 아래에는 빈 줄이 하나 있게 한다.
fn place_block(text: &mut String, caret: usize, block: &str) -> usize {
    let block = block.trim_end_matches('\n');
    let line = line_at(text, caret);
    let end = if text[line.clone()].trim().is_empty() {
        text.replace_range(line.clone(), block);
        line.start + block.len()
    } else {
        text.insert_str(line.end, &format!("\n{block}"));
        line.end + 1 + block.len()
    };
    // 넣은 것 다음 줄이 비어 있지 않으면(또는 없으면) 빈 줄을 만든다
    let next = line_at(text, (end + 1).min(text.len()));
    if end == text.len() || !text[next].trim().is_empty() {
        text.insert(end, '\n');
    }
    end + 1
}

/// 줄 앞머리 종류.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prefix {
    /// `- [ ] `
    Check,
    /// `- `
    Bullet,
    /// `# ` → `## ` → `### ` → 없음
    Heading,
}

/// 줄에서 들여쓰기와 말머리(목록·체크 상자·제목 표시)를 떼어 낸 (들여쓰기, 본문).
fn split_prefix(l: &str) -> (&str, &str) {
    let indent = l.len() - l.trim_start_matches([' ', '\t']).len();
    let rest = &l[indent..];
    if let Some(c) = scan::continuation(l) {
        return (&l[..indent], &l[c.len.min(l.len())..]);
    }
    let hashes = rest.bytes().take_while(|b| *b == b'#').count();
    if (1..=6).contains(&hashes) && rest[hashes..].starts_with(' ') {
        return (&l[..indent], rest[hashes..].trim_start());
    }
    (&l[..indent], rest)
}

fn toggled(block: &str, prefix: Prefix) -> String {
    let lines: Vec<&str> = block.split('\n').collect();
    let has = |l: &str| match prefix {
        Prefix::Check => scan::lines(l).first().is_some_and(|x| x.check.is_some()),
        Prefix::Bullet => scan::continuation(l).is_some_and(|c| !c.prefix.contains('[')),
        Prefix::Heading => false,
    };
    let filled: Vec<&&str> = lines.iter().filter(|l| !l.trim().is_empty()).collect();
    let all = !filled.is_empty() && filled.iter().all(|l| has(l));
    lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() && lines.len() > 1 {
                return l.to_string();
            }
            let (lead, body) = split_prefix(l);
            match prefix {
                Prefix::Check if all => format!("{lead}{body}"),
                Prefix::Check => format!("{lead}- [ ] {body}"),
                Prefix::Bullet if all => format!("{lead}{body}"),
                Prefix::Bullet => format!("{lead}- {body}"),
                Prefix::Heading => {
                    let level = l.trim_start().bytes().take_while(|b| *b == b'#').count();
                    let is_heading = (1..=6).contains(&level) && l.trim_start()[level..].starts_with(' ');
                    match if is_heading { level } else { 0 } {
                        0 => format!("{lead}# {body}"),
                        n if n < 3 => format!("{lead}{} {body}", "#".repeat(n + 1)),
                        _ => format!("{lead}{body}"),
                    }
                }
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look() -> Look {
        Look {
            font: FontId::proportional(15.0),
            mono: FontId::monospace(15.0),
            caption: FontId::proportional(12.0),
            caption_height: 14.0,
            color: Color32::BLACK,
            weak: Color32::GRAY,
            strong: Color32::BLACK,
            link: Color32::BLUE,
        }
    }

    #[test]
    fn the_layout_covers_every_byte_and_marks_what_to_draw() {
        let text = "# 장보기\n- [ ] 우유 1200*3 =\n- [x] 달걀\n![그림](첨부/없는-그림.png)\n출처: <https://example.com>\n[🎙 녹음](첨부/녹음-1.wav)\n[0:42] 가격 이야기\n합계: 3600 + 2500 =\n```\n1+1 =\n```\n끝";
        let mut images = Images::default();
        let note = Path::new("/tmp/어딘가/메모.md");
        let page = |cursor| Page { note, wrap_width: 600.0, view_width: 600.0, pixels_per_point: 1.0, cursor };
        let (job, marks) = build(text, &look(), &page(None), &mut images);
        assert_eq!(job.text, text, "글은 한 글자도 바뀌지 않는다");
        // 조각들이 글 전체를 빈틈없이 차례로 덮는다
        let mut at = 0;
        for s in &job.sections {
            assert_eq!(s.byte_range.start.0, at);
            at = s.byte_range.end.0;
        }
        assert_eq!(at, text.len());

        assert_eq!(marks.checks.iter().map(|c| (c.done, &text[c.bytes.clone()])).collect::<Vec<_>>(), [(false, "[ ]"), (true, "[x]")]);
        // 체크 상자의 글자 번호는 `[`를 가리킨다
        assert_eq!(text.chars().nth(marks.checks[0].chr), Some('['));
        assert_eq!(marks.embeds.len(), 2);
        assert!(matches!(&marks.embeds[0].kind, EmbedKind::Image { file, .. } if file == Path::new("/tmp/어딘가/첨부/없는-그림.png")));
        assert_eq!(text.chars().nth(marks.embeds[1].chr), Some('['));
        assert!(marks.embeds.iter().all(|e| !e.raw_visible));
        // 답: 체크 줄 안의 식과 말머리 뒤의 식. 코드 안의 것은 계산하지 않는다
        assert_eq!(marks.answers.iter().map(|a| a.text.as_str()).collect::<Vec<_>>(), ["3,600", "6,100"]);
        assert_eq!(&text[marks.answers[0].line_start..marks.answers[0].at], "- [ ] 우유 1200*3 =");
        // 시각 표시는 바로 위 녹음을 가리킨다
        assert_eq!(marks.stamps.len(), 1);
        assert_eq!((marks.stamps[0].secs, marks.stamps[0].audio.as_deref()), (42, Some(Path::new("/tmp/어딘가/첨부/녹음-1.wav"))));
        let stamp: String = text.chars().skip(marks.stamps[0].chr.start).take(marks.stamps[0].chr.len()).collect();
        assert_eq!(stamp, "[0:42]");

        // 출처 줄의 주소는 누를 수 있고, 그림 설명처럼 작은 글씨다
        assert_eq!(marks.links.len(), 1);
        assert_eq!(marks.links[0].url, "https://example.com");
        let shown: String = text.chars().skip(marks.links[0].chr.start).take(marks.links[0].chr.len()).collect();
        assert_eq!(shown, "https://example.com");
        let source_line = text.find("출처:").unwrap();
        assert!(job.sections.iter().filter(|s| s.byte_range.start.0 >= source_line && s.byte_range.end.0 <= source_line + "출처: <https://example.com>".len()).all(|s| s.format.font_id == look().caption));

        // 그림 줄은 첫 글자만 줄 높이를 키운다(줄이 접혀도 빈칸은 한 번만 생긴다)
        let embed_line = text.find("![그림]").unwrap();
        let strut = job.sections.iter().find(|s| s.byte_range.start.0 == embed_line).unwrap();
        assert_eq!(strut.byte_range.end.0 - strut.byte_range.start.0, 1);
        assert!(strut.format.line_height.unwrap() > 40.0);

        // 커서가 그림 줄에 있으면 원래 글이 보인다
        let (_, marks) = build(text, &look(), &page(Some(embed_line + 3)), &mut images);
        assert!(marks.embeds[0].raw_visible && !marks.embeds[1].raw_visible);
        // 빈 글도 배치할 수 있다
        assert_eq!(build("", &look(), &page(None), &mut images).0.sections.len(), 1);
    }

    #[test]
    fn pictures_are_shown_at_their_own_size_but_never_wider_than_the_note() {
        assert_eq!(image_size(Some([300, 200]), 600.0, 1.0), egui::vec2(300.0, 200.0));
        assert_eq!(image_size(Some([300, 200]), 600.0, 2.0), egui::vec2(150.0, 100.0), "배율 200%에서는 화소 그대로 선명하게");
        assert_eq!(image_size(Some([4000, 3000]), 600.0, 1.0), egui::vec2(600.0, 450.0));
        assert_eq!(image_size(Some([4000, 3000]), 2000.0, 1.0), egui::vec2(693.0, 520.0), "높이 한도");
        assert_eq!(image_size(Some([1000, 4000]), 600.0, 1.0), egui::vec2(130.0, 520.0));
        assert_eq!(image_size(None, 600.0, 1.0), egui::vec2(220.0, 44.0));
    }

    #[test]
    fn line_helpers() {
        let text = "가나\n다라마\n\n바";
        assert_eq!(byte_index(text, 3), 7);
        assert_eq!(byte_index(text, 99), text.len());
        assert_eq!(&text[line_at(text, 7)], "다라마");
        assert_eq!(&text[line_at(text, 16)], "다라마", "줄 끝(줄바꿈 바로 앞)도 그 줄이다");
        assert_eq!(&text[line_at(text, 6)], "가나");
        assert_eq!(line_at(text, 17), 17..17);
        assert_eq!(&text[line_at(text, text.len())], "바");
    }

    #[test]
    fn a_block_takes_whole_lines_and_leaves_an_empty_line_to_write_on() {
        let put = |text: &str, caret: usize| {
            let mut t = text.to_string();
            let at = place_block(&mut t, caret, "![그림](a.png)\n");
            (t.replace("![그림](a.png)", "B"), at - "![그림](a.png)".len() + 1)
        };
        // (넣은 뒤의 글, 커서 자리) — 커서는 언제나 넣은 것 바로 아래 빈 줄 처음이다
        assert_eq!(put("", 0), ("B\n".into(), 2));
        assert_eq!(put("a", 1), ("a\nB\n".into(), 4));
        assert_eq!(put("a\nb", 0), ("a\nB\n\nb".into(), 4), "글 사이에 넣으면 아래에 빈 줄을 만든다");
        assert_eq!(put("a\n\nb", 2), ("a\nB\n\nb".into(), 4), "빈 줄에서는 그 줄을 채운다");
        assert_eq!(put("a\n\n\nb", 2), ("a\nB\n\nb".into(), 4), "아래가 이미 비어 있으면 그대로");
        assert_eq!(put("a\n  ", 3), ("a\nB\n".into(), 4), "공백뿐인 줄도 빈 줄이다");
        // 이어서 넣으면 차례대로 쌓인다
        let mut t = String::from("메모");
        let end = t.len();
        let at = place_block(&mut t, end, "1");
        let at = place_block(&mut t, at, "2");
        assert_eq!((t.as_str(), at), ("메모\n1\n2\n", t.len()));
    }

    #[test]
    fn prefixes_toggle_on_whole_lines() {
        assert_eq!(toggled("우유\n달걀", Prefix::Check), "- [ ] 우유\n- [ ] 달걀");
        assert_eq!(toggled("- [ ] 우유\n- [x] 달걀", Prefix::Check), "우유\n달걀");
        assert_eq!(toggled("- 우유\n달걀", Prefix::Check), "- [ ] 우유\n- [ ] 달걀", "하나라도 아니면 모두 켠다");
        assert_eq!(toggled("  우유", Prefix::Bullet), "  - 우유");
        assert_eq!(toggled("  - 우유", Prefix::Bullet), "  우유");
        assert_eq!(toggled("- [ ] 우유", Prefix::Bullet), "- 우유");
        assert_eq!(toggled("제목", Prefix::Heading), "# 제목");
        assert_eq!(toggled("# 제목", Prefix::Heading), "## 제목");
        assert_eq!(toggled("### 제목", Prefix::Heading), "제목");
        assert_eq!(toggled("우유\n\n달걀", Prefix::Check), "- [ ] 우유\n\n- [ ] 달걀", "사이의 빈 줄은 그대로");
        assert_eq!(toggled("", Prefix::Check), "- [ ] ");
    }
}
