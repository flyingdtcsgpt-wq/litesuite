//! 쪽 배치. 문서 모델을 pt 단위 그리기 항목(글자 조각·선·채움·그림)으로 바꾸고 쪽으로 나눈다.
//! 화면 보기와 PDF 내보내기가 같은 결과를 쓴다. 한글과 똑같은 조판이 아니라 "읽기 좋은 근사"가 목표.

use crate::fonts::Fonts;
use crate::model::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// y는 글자 기준선
    Text { x: f32, y: f32, size: f32, bold: bool, italic: bool, color: [u8; 3], text: String },
    Fill { x: f32, y: f32, w: f32, h: f32, color: [u8; 3] },
    Line { x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: [u8; 3] },
    Image { x: f32, y: f32, w: f32, h: f32, index: usize },
}

impl Item {
    fn shift(&mut self, dx: f32, dy: f32) {
        match self {
            Item::Text { x, y, .. } | Item::Fill { x, y, .. } | Item::Image { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Item::Line { x1, y1, x2, y2, .. } => {
                *x1 += dx;
                *x2 += dx;
                *y1 += dy;
                *y2 += dy;
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub struct Layout {
    pub width: f32,
    pub height: f32,
    pub pages: Vec<Page>,
}

#[derive(PartialEq)]
enum Kind {
    Content,
    /// 쪽 맨 위에서는 버리는 문단 위·아래 간격
    Spacer,
    Break,
}

struct Unit {
    h: f32,
    items: Vec<Item>,
    kind: Kind,
}

impl Unit {
    fn spacer(h: f32) -> Unit {
        Unit { h, items: vec![], kind: Kind::Spacer }
    }
}

const TAB: f32 = 40.0;
const BASELINE: f32 = 0.85;
const NO_START: &str = ".,!?)]}>」』》〉:;%’”…、。·";
const NO_END: &str = "([{<「『《〈‘“";

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF) || is_hangul(c)
}

fn can_break_before(a: char, b: char, by_char: bool) -> bool {
    if NO_START.contains(b) || NO_END.contains(a) {
        return false;
    }
    if a == ' ' || a == '\t' {
        return true;
    }
    if b == ' ' {
        return false;
    }
    let (ha, hb) = (is_hangul(a), is_hangul(b));
    if (is_cjk(a) && !ha) || (is_cjk(b) && !hb) {
        return true;
    }
    by_char && (ha || hb)
}

struct G {
    c: char,
    run: usize,
    adv: f32,
}

pub fn layout(doc: &Document, fonts: &Fonts) -> Layout {
    let page = doc.page;
    let width = page.content_width();
    let content_h = (page.height - page.top - page.bottom).max(72.0);
    let lay = Layouter { fonts, max_h: content_h };
    let mut units = lay.blocks(&doc.blocks, width);
    if !doc.notes.is_empty() {
        units.push(Unit::spacer(14.0));
        units.push(Unit { h: 8.0, items: vec![Item::Line { x1: 0.0, y1: 4.0, x2: width / 3.0, y2: 4.0, width: 0.5, color: [0, 0, 0] }], kind: Kind::Content });
        for (i, note) in doc.notes.iter().enumerate() {
            let mut note = note.clone();
            let mark = format!("{})", i + 1);
            match note.iter_mut().find_map(|b| if let Block::Para(p) = b { Some(p) } else { None }) {
                Some(p) => {
                    let style = p.runs.first().map(|r| r.style.clone()).unwrap_or_default();
                    p.runs.insert(0, Run { text: format!("{mark} "), style });
                }
                None => note.insert(0, Block::Para(Para { runs: vec![Run { text: mark, style: CharStyle { size: 9.0, ..Default::default() } }], ..Default::default() })),
            }
            units.extend(lay.blocks(&note, width));
        }
    }

    let mut pages = vec![];
    let mut cur = Page::default();
    let mut y = 0.0f32;
    let mut used = false;
    for mut u in units {
        match u.kind {
            Kind::Break => {
                if used {
                    pages.push(std::mem::take(&mut cur));
                    y = 0.0;
                    used = false;
                }
                continue;
            }
            Kind::Spacer if !used => continue,
            _ => {}
        }
        if used && y + u.h > content_h + 0.5 {
            pages.push(std::mem::take(&mut cur));
            y = 0.0;
            used = false;
            if u.kind == Kind::Spacer {
                continue;
            }
        }
        for it in &mut u.items {
            it.shift(page.left, page.top + y);
        }
        cur.items.append(&mut u.items);
        y += u.h;
        used = true;
    }
    if used || pages.is_empty() {
        pages.push(cur);
    }
    Layout { width: page.width, height: page.height, pages }
}

struct Layouter<'a> {
    fonts: &'a Fonts,
    max_h: f32,
}

impl Layouter<'_> {
    fn blocks(&self, blocks: &[Block], width: f32) -> Vec<Unit> {
        let mut out = vec![];
        for b in blocks {
            match b {
                Block::Para(p) => self.para(p, width, &mut out),
                Block::Table(t) => self.table(t, width, &mut out),
                Block::Image(img) => out.push(self.image(img, width)),
                Block::PageBreak => out.push(Unit { h: 0.0, items: vec![], kind: Kind::Break }),
            }
        }
        out
    }

    /// 쪽 나눔 없이 쌓아 올린 항목과 전체 높이(표 칸 안쪽용)
    fn stack(&self, blocks: &[Block], width: f32) -> (Vec<Item>, f32) {
        let mut items = vec![];
        let mut y = 0.0;
        for mut u in self.blocks(blocks, width) {
            if u.kind == Kind::Break {
                continue;
            }
            for it in &mut u.items {
                it.shift(0.0, y);
            }
            items.append(&mut u.items);
            y += u.h;
        }
        (items, y)
    }

    fn image(&self, img: &ImageBlock, width: f32) -> Unit {
        let (mut w, mut h) = if img.width > 1.0 && img.height > 1.0 { (img.width, img.height) } else { (120.0, 90.0) };
        let s = (width / w).min(self.max_h / h).min(1.0);
        w *= s;
        h *= s;
        let x = ((width - w) / 2.0).max(0.0);
        Unit { h: h + 2.0, items: vec![Item::Image { x, y: 1.0, w, h, index: img.index }], kind: Kind::Content }
    }

    fn para(&self, p: &Para, width: f32, out: &mut Vec<Unit>) {
        let eff = |s: &CharStyle| if s.superscript || s.subscript { s.size * 0.7 } else { s.size };
        let mut gs: Vec<G> = vec![];
        for (ri, r) in p.runs.iter().enumerate() {
            let font = self.fonts.get(r.style.bold);
            let size = eff(&r.style);
            for c in r.text.chars() {
                let adv = match c {
                    '\n' | '\t' => 0.0,
                    _ => font.advance(c) * size,
                };
                gs.push(G { c, run: ri, adv });
            }
        }
        if p.space_before > 0.0 {
            out.push(Unit::spacer(p.space_before));
        }
        let left = p.left.max(-width / 2.0);
        let first_x = left + p.indent.max(0.0);
        let rest_x = left + (-p.indent).max(0.0);
        let avail_of = |x0: f32| (width - x0 - p.right.max(0.0)).max(12.0);

        // (시작, 끝, 강제 줄 끝인지)
        let mut lines: Vec<(usize, usize, bool)> = vec![];
        let mut seg_start = 0;
        loop {
            let seg_end = (seg_start..gs.len()).find(|&i| gs[i].c == '\n').unwrap_or(gs.len());
            let mut start = seg_start;
            loop {
                let x0 = if lines.is_empty() { first_x } else { rest_x };
                let avail = avail_of(x0);
                let mut x = 0.0f32;
                let mut last_break = None;
                let mut end = seg_end;
                let mut i = start;
                while i < seg_end {
                    let g = &gs[i];
                    let adv = if g.c == '\t' { ((x + x0 - left) / TAB).floor() * TAB + TAB - (x + x0 - left) } else { g.adv };
                    if i > start && can_break_before(gs[i - 1].c, g.c, p.break_by_char) {
                        last_break = Some(i);
                    }
                    if i > start && g.c != ' ' && x + adv > avail + 0.01 {
                        end = last_break.filter(|b| *b > start).unwrap_or(i);
                        break;
                    }
                    x += adv;
                    i += 1;
                }
                let forced = end >= seg_end;
                lines.push((start, end, forced));
                if forced {
                    break;
                }
                start = end;
                while start < seg_end && gs[start].c == ' ' {
                    start += 1;
                }
                if start >= seg_end {
                    if let Some(l) = lines.last_mut() {
                        l.2 = true;
                    }
                    break;
                }
            }
            if seg_end >= gs.len() {
                break;
            }
            seg_start = seg_end + 1;
        }

        let fallback_size = p.base_size();
        for (li, &(s, e, forced)) in lines.iter().enumerate() {
            let x0 = if li == 0 { first_x } else { rest_x };
            let avail = avail_of(x0);
            let mut size = gs[s..e].iter().map(|g| p.runs[g.run].style.size).fold(0.0, f32::max);
            if size <= 0.0 {
                size = gs.get(e).or(gs.get(s.saturating_sub(1))).map(|g| p.runs[g.run].style.size).unwrap_or(fallback_size);
            }
            let line_h = match p.line_spacing {
                LineSpacing::Percent(v) => size * v / 100.0,
                LineSpacing::Fixed(v) => v.max(1.0),
                LineSpacing::Extra(v) => size + v,
            }
            .max(size * 0.5);
            let base = size * BASELINE;

            // 줄 끝 공백 제외
            let mut ce = e;
            while ce > s && gs[ce - 1].c == ' ' {
                ce -= 1;
            }
            // 탭을 반영한 x 위치
            let mut xs = Vec::with_capacity(ce - s + 1);
            let mut x = 0.0f32;
            for g in &gs[s..ce] {
                xs.push(x);
                x += if g.c == '\t' { ((x + x0 - left) / TAB).floor() * TAB + TAB - (x + x0 - left) } else { g.adv };
            }
            let used = x;
            let slack = (avail - used).max(0.0);
            let has_tab = gs[s..ce].iter().any(|g| g.c == '\t');
            let mut space_extra = 0.0;
            let mut char_extra = 0.0;
            let mut offset = 0.0;
            match p.align {
                Align::Left => {}
                Align::Right => offset = slack,
                Align::Center => offset = slack / 2.0,
                Align::Justify if !forced && !has_tab => {
                    let spaces = gs[s..ce].iter().filter(|g| g.c == ' ').count();
                    if spaces > 0 {
                        space_extra = slack / spaces as f32;
                    } else if ce - s > 1 && slack < avail * 0.25 {
                        char_extra = slack / (ce - s - 1) as f32;
                    }
                }
                Align::Justify => {}
            }

            let mut items = vec![];
            let split_spaces = space_extra > 0.0;
            let mut shift = 0.0f32;
            let mut frag: Option<(usize, f32, String, f32)> = None; // (run, x, text, width)
            let flush = |frag: &mut Option<(usize, f32, String, f32)>, items: &mut Vec<Item>| {
                if let Some((run, fx, text, fw)) = frag.take() {
                    let st = &p.runs[run].style;
                    let (fsize, dy) = if st.superscript {
                        (st.size * 0.7, -st.size * 0.35)
                    } else if st.subscript {
                        (st.size * 0.7, st.size * 0.15)
                    } else {
                        (st.size, 0.0)
                    };
                    let x = x0 + offset + fx;
                    if st.underline {
                        let uy = base + dy + fsize * 0.12;
                        items.push(Item::Line { x1: x, y1: uy, x2: x + fw, y2: uy, width: (fsize * 0.06).max(0.4), color: st.color });
                    }
                    if st.strike {
                        let sy = base + dy - fsize * 0.3;
                        items.push(Item::Line { x1: x, y1: sy, x2: x + fw, y2: sy, width: (fsize * 0.06).max(0.4), color: st.color });
                    }
                    if !text.trim().is_empty() {
                        items.push(Item::Text { x, y: base + dy, size: fsize, bold: st.bold, italic: st.italic, color: st.color, text });
                    }
                }
            };
            for (k, g) in gs[s..ce].iter().enumerate() {
                let gx = xs[k] + shift;
                let gw = xs.get(k + 1).map(|n| n - xs[k]).unwrap_or(used - xs[k]);
                let breaks_here = g.c == '\t' || (split_spaces && g.c == ' ') || char_extra > 0.0;
                match &mut frag {
                    Some((run, _, text, fw)) if *run == g.run && !breaks_here && !text.ends_with(['\t']) => {
                        text.push(g.c);
                        *fw += gw;
                    }
                    _ => {
                        flush(&mut frag, &mut items);
                        if g.c != '\t' && !(split_spaces && g.c == ' ') {
                            frag = Some((g.run, gx, g.c.to_string(), gw));
                        }
                    }
                }
                if split_spaces && g.c == ' ' {
                    shift += space_extra;
                    flush(&mut frag, &mut items);
                }
                if char_extra > 0.0 {
                    shift += char_extra;
                    flush(&mut frag, &mut items);
                }
            }
            flush(&mut frag, &mut items);
            out.push(Unit { h: line_h, items, kind: Kind::Content });
        }
        if p.space_after > 0.0 {
            out.push(Unit::spacer(p.space_after));
        }
    }

    fn table(&self, t: &Table, width: f32, out: &mut Vec<Unit>) {
        let cols = t.cols.max(t.cells.iter().map(|c| c.col + c.col_span).max().unwrap_or(0));
        let rows = t.rows.max(t.cells.iter().map(|c| c.row + c.row_span).max().unwrap_or(0));
        if cols == 0 || rows == 0 {
            return;
        }
        let xs = column_bounds(t, cols, width);
        let col_w = |c: &Cell| xs[(c.col + c.col_span).min(cols)] - xs[c.col.min(cols)];

        struct Laid {
            items: Vec<Item>,
            h: f32,
        }
        let laid: Vec<Laid> = t
            .cells
            .iter()
            .map(|c| {
                let inner = (col_w(c) - c.padding[0] - c.padding[1]).max(6.0);
                let (items, h) = self.stack(&c.blocks, inner);
                Laid { items, h }
            })
            .collect();

        let mut heights = vec![0.0f32; rows];
        for (c, l) in t.cells.iter().zip(&laid) {
            if c.row_span == 1 && c.row < rows {
                heights[c.row] = heights[c.row].max(c.height.max(l.h + c.padding[2] + c.padding[3]));
            }
        }
        for (c, l) in t.cells.iter().zip(&laid) {
            if c.row_span > 1 {
                let end = (c.row + c.row_span).min(rows);
                let need = c.height.max(l.h + c.padding[2] + c.padding[3]);
                let have: f32 = heights[c.row.min(rows)..end].iter().sum();
                if need > have && end > 0 {
                    heights[end - 1] += need - have;
                }
            }
        }
        for h in heights.iter_mut() {
            if *h <= 0.0 {
                *h = 4.0;
            }
        }

        // 병합 칸이 걸쳐 있지 않은 행 경계에서만 쪽을 나눈다
        let mut group_start = 0;
        for r in 0..rows {
            let can_break = r + 1 == rows || !t.cells.iter().any(|c| c.row <= r && r + 1 < c.row + c.row_span);
            if !can_break {
                continue;
            }
            let ys: Vec<f32> = std::iter::once(0.0)
                .chain(heights[group_start..=r].iter().scan(0.0, |acc, h| {
                    *acc += h;
                    Some(*acc)
                }))
                .collect();
            let mut items = vec![];
            for (c, l) in t.cells.iter().zip(&laid) {
                if c.row < group_start || c.row > r {
                    continue;
                }
                let x = xs[c.col.min(cols)];
                let w = col_w(c);
                let y = ys[c.row - group_start];
                let h = ys[(c.row + c.row_span).min(r + 1) - group_start] - y;
                if let Some(color) = c.fill {
                    items.push(Item::Fill { x, y, w, h, color });
                }
                let room = h - c.padding[2] - c.padding[3] - l.h;
                let dy = match c.valign {
                    1 => room.max(0.0) / 2.0,
                    2 => room.max(0.0),
                    _ => 0.0,
                };
                for it in &l.items {
                    let mut it = it.clone();
                    it.shift(x + c.padding[0], y + c.padding[2] + dy);
                    items.push(it);
                }
                let sides = [(x, y, x, y + h), (x + w, y, x + w, y + h), (x, y, x + w, y), (x, y + h, x + w, y + h)];
                for (b, (x1, y1, x2, y2)) in c.borders.iter().zip(sides) {
                    if let Some(s) = b {
                        items.push(Item::Line { x1, y1, x2, y2, width: s.width.max(0.3), color: s.color });
                    }
                }
            }
            out.push(Unit { h: *ys.last().unwrap_or(&0.0), items, kind: Kind::Content });
            group_start = r + 1;
        }
        out.push(Unit::spacer(2.0));
    }
}

/// 칸 너비로부터 열 경계 x 위치를 구한다. 모자라면 남은 폭을 나눠 주고, 본문보다 넓으면 줄인다.
fn column_bounds(t: &Table, cols: usize, width: f32) -> Vec<f32> {
    let mut b: Vec<Option<f32>> = vec![None; cols + 1];
    b[0] = Some(0.0);
    for _ in 0..=cols {
        let mut changed = false;
        for c in &t.cells {
            if c.width <= 0.0 {
                continue;
            }
            let (a, e) = (c.col.min(cols), (c.col + c.col_span).min(cols));
            match (b[a], b[e]) {
                (Some(x), None) => {
                    b[e] = Some(x + c.width);
                    changed = true;
                }
                (None, Some(x)) => {
                    b[a] = Some(x - c.width);
                    changed = true;
                }
                _ => {}
            }
        }
        if !changed {
            break;
        }
    }
    // 빈 경계는 앞뒤 알려진 값 사이를 고르게
    let known_end = b.iter().rposition(|x| x.is_some()).unwrap_or(0);
    if b[cols].is_none() {
        let last = b[known_end].unwrap_or(0.0);
        let rest = (width - last).max(20.0 * (cols - known_end) as f32);
        b[cols] = Some(last + rest);
    }
    let mut xs = vec![0.0f32; cols + 1];
    let mut i = 0;
    while i < cols {
        let x0 = b[i].unwrap_or(0.0);
        let j = (i + 1..=cols).find(|&j| b[j].is_some()).unwrap_or(cols);
        let x1 = b[j].unwrap_or(x0);
        for (k, x) in xs[i..=j].iter_mut().enumerate() {
            *x = x0 + (x1 - x0) * k as f32 / (j - i) as f32;
        }
        i = j;
    }
    for k in 1..=cols {
        if xs[k] < xs[k - 1] + 2.0 {
            xs[k] = xs[k - 1] + 2.0;
        }
    }
    let total = xs[cols];
    if total > width + 1.0 {
        let s = width / total;
        for x in &mut xs {
            *x *= s;
        }
    }
    xs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn para(text: &str) -> Block {
        Block::Para(Para { runs: vec![Run { text: text.into(), style: CharStyle::default() }], ..Default::default() })
    }

    #[test]
    fn breaks() {
        assert!(can_break_before(' ', 'a', false));
        assert!(!can_break_before('a', 'b', false));
        assert!(!can_break_before('한', '글', false));
        assert!(can_break_before('한', '글', true));
        assert!(!can_break_before('다', '.', true));
        assert!(can_break_before('中', '文', false));
    }

    #[test]
    fn columns_from_cell_widths() {
        let cell = |row, col, col_span, width| Cell { row, col, row_span: 1, col_span, width, height: 0.0, blocks: vec![], fill: None, borders: [None; 4], padding: DEFAULT_CELL_PADDING, valign: 0 };
        let t = Table { rows: 2, cols: 3, cells: vec![cell(0, 0, 2, 200.0), cell(0, 2, 1, 100.0), cell(1, 0, 1, 50.0), cell(1, 1, 2, 250.0)] };
        assert_eq!(column_bounds(&t, 3, 400.0), vec![0.0, 50.0, 200.0, 300.0]);
        // 본문보다 넓으면 줄인다
        let xs = column_bounds(&t, 3, 150.0);
        assert!((xs[3] - 150.0).abs() < 0.01);
    }

    #[test]
    fn paginates() {
        let Some(fonts) = crate::fonts::get() else { return };
        let mut doc = Document::default();
        for i in 0..200 {
            doc.blocks.push(para(&format!("{i}번째 문단입니다. 글자가 이어지면 줄이 바뀌어야 합니다. 같은 문장을 여러 번 써서 한 줄을 넘깁니다. 같은 문장을 여러 번 써서 한 줄을 넘깁니다.")));
        }
        doc.blocks.insert(5, Block::PageBreak);
        let l = layout(&doc, fonts);
        assert!(l.pages.len() > 5, "{}", l.pages.len());
        // 첫 쪽에는 쪽 나눔 앞의 다섯 문단만
        let first: String = l.pages[0].items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.as_str()) } else { None }).collect();
        assert!(first.contains("4번째") && !first.contains("5번째"));
        // 모든 글자가 본문 영역 안에
        for p in &l.pages {
            for it in &p.items {
                if let Item::Text { x, y, .. } = it {
                    assert!(*x >= doc.page.left - 0.1 && *x < doc.page.width - doc.page.right);
                    assert!(*y > doc.page.top && *y < doc.page.height - doc.page.bottom + 1.0);
                }
            }
        }
    }
}
