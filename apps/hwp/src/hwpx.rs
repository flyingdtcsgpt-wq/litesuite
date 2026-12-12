//! HWPX(OWPML, ZIP + XML) 읽기.
//!
//! Contents/content.hpf(목록·순서), Contents/header.xml(글자·문단 모양, 테두리/배경),
//! Contents/sectionN.xml(본문), BinData/*(그림).

use crate::model::*;
use anyhow::{bail, Context, Result};
use quick_xml::events::Event;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

// ---------- 작은 XML 나무 ----------

#[derive(Debug, Default)]
pub struct El {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<XNode>,
}

#[derive(Debug)]
pub enum XNode {
    El(El),
    Text(String),
}

impl El {
    pub fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    fn num(&self, k: &str) -> f32 {
        self.attr(k).and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0)
    }
    pub fn elements(&self) -> impl Iterator<Item = &El> {
        self.children.iter().filter_map(|c| if let XNode::El(e) = c { Some(e) } else { None })
    }
    pub fn child(&self, name: &str) -> Option<&El> {
        self.elements().find(|e| e.name == name)
    }
    /// 이름이 같은 첫 자손(깊이 우선)
    pub fn find(&self, name: &str) -> Option<&El> {
        for e in self.elements() {
            if e.name == name {
                return Some(e);
            }
            if let Some(f) = e.find(name) {
                return Some(f);
            }
        }
        None
    }
    pub fn text(&self) -> String {
        let mut s = String::new();
        for c in &self.children {
            match c {
                XNode::Text(t) => s.push_str(t),
                XNode::El(e) => s.push_str(&e.text()),
            }
        }
        s
    }
}

fn local(name: &[u8]) -> String {
    let n = match name.iter().rposition(|b| *b == b':') {
        Some(i) => &name[i + 1..],
        None => name,
    };
    String::from_utf8_lossy(n).into_owned()
}

pub fn parse_xml(s: &str) -> Result<El> {
    let mut reader = quick_xml::Reader::from_str(s);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<El> = vec![El { name: "#root".into(), ..Default::default() }];
    let make = |e: &quick_xml::events::BytesStart| -> El {
        #[allow(deprecated)]
        let attrs = e
            .attributes()
            .flatten()
            .map(|a| (local(a.key.as_ref()), a.unescape_value().map(|v| v.into_owned()).unwrap_or_default()))
            .collect();
        El { name: local(e.name().as_ref()), attrs, children: vec![] }
    };
    let push_text = |stack: &mut Vec<El>, t: &str| {
        if t.is_empty() {
            return;
        }
        let top = stack.last_mut().unwrap();
        if let Some(XNode::Text(prev)) = top.children.last_mut() {
            prev.push_str(t);
        } else {
            top.children.push(XNode::Text(t.to_string()));
        }
    };
    loop {
        match reader.read_event().context("XML 해석 실패")? {
            Event::Start(e) => stack.push(make(&e)),
            Event::Empty(e) => {
                let el = make(&e);
                stack.last_mut().unwrap().children.push(XNode::El(el));
            }
            Event::End(_) => {
                if stack.len() > 1 {
                    let el = stack.pop().unwrap();
                    stack.last_mut().unwrap().children.push(XNode::El(el));
                }
            }
            Event::Text(t) => {
                let s = t.decode().map(|c| c.into_owned()).unwrap_or_default();
                push_text(&mut stack, &s);
            }
            Event::CData(t) => {
                let s = String::from_utf8_lossy(&t).into_owned();
                push_text(&mut stack, &s);
            }
            Event::GeneralRef(r) => {
                let ch = match r.resolve_char_ref() {
                    Ok(Some(c)) => Some(c),
                    _ => match r.decode().as_deref() {
                        Ok("amp") => Some('&'),
                        Ok("lt") => Some('<'),
                        Ok("gt") => Some('>'),
                        Ok("quot") => Some('"'),
                        Ok("apos") => Some('\''),
                        _ => None,
                    },
                };
                if let Some(c) = ch {
                    push_text(&mut stack, &c.to_string());
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    while stack.len() > 1 {
        let el = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(XNode::El(el));
    }
    Ok(stack.pop().unwrap())
}

// ---------- HWPX ----------

fn color(s: Option<&str>) -> Option<[u8; 3]> {
    let s = s?.trim().trim_start_matches('#');
    if s.len() < 6 || s.eq_ignore_ascii_case("none") {
        return None;
    }
    // #AARRGGBB 이면 뒤 6자리
    let s = &s[s.len() - 6..];
    let v = u32::from_str_radix(s, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

#[derive(Clone)]
struct PStyle {
    align: Align,
    indent: f32,
    left: f32,
    right: f32,
    before: f32,
    after: f32,
    spacing: LineSpacing,
    by_char: bool,
}

struct Ctx<'a> {
    zip: &'a mut zip::ZipArchive<std::io::Cursor<Vec<u8>>>,
    manifest: HashMap<String, String>,
    chars: HashMap<String, CharStyle>,
    paras: HashMap<String, PStyle>,
    fills: HashMap<String, BorderFill>,
    image_ids: HashMap<String, usize>,
    doc: Document,
    page_set: bool,
}

fn read_entry(zip: &mut zip::ZipArchive<std::io::Cursor<Vec<u8>>>, name: &str) -> Option<Vec<u8>> {
    let mut f = zip.by_name(name).ok()?;
    let mut v = vec![];
    f.read_to_end(&mut v).ok()?;
    Some(v)
}

pub fn read(path: &Path) -> Result<Document> {
    let bytes = std::fs::read(path).with_context(|| format!("읽기 실패: {}", path.display()))?;
    read_bytes(bytes)
}

pub fn read_bytes(bytes: Vec<u8>) -> Result<Document> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).context("HWPX(ZIP) 형식이 아닙니다")?;
    if let Some(m) = read_entry(&mut zip, "META-INF/manifest.xml") {
        if String::from_utf8_lossy(&m).contains("encryption-data") {
            bail!("암호가 걸린 HWPX 문서는 열 수 없습니다");
        }
    }
    // 목록과 구역 순서
    let mut manifest = HashMap::new();
    let mut spine: Vec<String> = vec![];
    if let Some(hpf) = read_entry(&mut zip, "Contents/content.hpf") {
        let root = parse_xml(&String::from_utf8_lossy(&hpf))?;
        if let Some(m) = root.find("manifest") {
            for it in m.elements().filter(|e| e.name == "item") {
                if let (Some(id), Some(href)) = (it.attr("id"), it.attr("href")) {
                    manifest.insert(id.to_string(), href.to_string());
                }
            }
        }
        if let Some(s) = root.find("spine") {
            for r in s.elements().filter(|e| e.name == "itemref") {
                if let Some(href) = r.attr("idref").and_then(|id| manifest.get(id)) {
                    if href.contains("section") {
                        spine.push(href.clone());
                    }
                }
            }
        }
    }
    if spine.is_empty() {
        let mut names: Vec<String> = (0..zip.len()).filter_map(|i| zip.by_index(i).ok().and_then(|f| f.name().ok().map(|n| n.to_string()))).filter(|n| n.starts_with("Contents/section") && n.ends_with(".xml")).collect();
        names.sort_by_key(|n| n.trim_start_matches("Contents/section").trim_end_matches(".xml").parse::<u32>().unwrap_or(0));
        spine = names;
    }
    if spine.is_empty() {
        bail!("본문(section)이 없습니다");
    }

    let mut ctx = Ctx {
        zip: &mut zip,
        manifest,
        chars: HashMap::new(),
        paras: HashMap::new(),
        fills: HashMap::new(),
        image_ids: HashMap::new(),
        doc: Document { kind: "HWPX", ..Default::default() },
        page_set: false,
    };
    if let Some(h) = read_entry(ctx.zip, "Contents/header.xml") {
        let root = parse_xml(&String::from_utf8_lossy(&h))?;
        read_header(&mut ctx, &root);
    }
    for (i, sec) in spine.iter().enumerate() {
        let name = sec.trim_start_matches('/');
        let Some(x) = read_entry(ctx.zip, name) else { continue };
        let root = parse_xml(&String::from_utf8_lossy(&x))?;
        let Some(sec) = root.find("sec").or(Some(&root)) else { continue };
        let blocks = paragraphs(&mut ctx, sec);
        if i > 0 && !blocks.is_empty() {
            ctx.doc.blocks.push(Block::PageBreak);
        }
        ctx.doc.blocks.extend(blocks);
    }
    Ok(ctx.doc)
}

fn read_header(ctx: &mut Ctx, root: &El) {
    fn walk(ctx: &mut Ctx, e: &El) {
        match e.name.as_str() {
            "charPr" => {
                let mut s = CharStyle { size: e.num("height") / 100.0, color: color(e.attr("textColor")).unwrap_or([0, 0, 0]), ..Default::default() };
                if s.size < 0.5 {
                    s.size = 10.0;
                }
                for c in e.elements() {
                    match c.name.as_str() {
                        "bold" => s.bold = true,
                        "italic" => s.italic = true,
                        "underline" => s.underline = c.attr("type").is_some_and(|t| t != "NONE"),
                        "strikeout" => s.strike = c.attr("shape").is_some_and(|t| t != "NONE"),
                        "supscript" => s.superscript = true,
                        "subscript" => s.subscript = true,
                        _ => {}
                    }
                }
                if let Some(id) = e.attr("id") {
                    ctx.chars.insert(id.to_string(), s);
                }
            }
            "paraPr" => {
                let align = match e.child("align").and_then(|a| a.attr("horizontal")) {
                    Some("LEFT") => Align::Left,
                    Some("RIGHT") => Align::Right,
                    Some("CENTER") => Align::Center,
                    _ => Align::Justify,
                };
                // switch 안에서는 default(HWPUNIT 2배 값)를 쓴다
                let holder = e.find("default").unwrap_or(e);
                let margin = holder.find("margin");
                let m = |n: &str| margin.and_then(|m| m.child(n)).map(|x| x.num("value") / 200.0).unwrap_or(0.0);
                let spacing = match holder.find("lineSpacing") {
                    Some(ls) => {
                        let v = ls.num("value");
                        match ls.attr("type") {
                            Some("FIXED") => LineSpacing::Fixed(v / 100.0),
                            Some("BETWEEN_LINES") => LineSpacing::Extra(v / 100.0),
                            Some("AT_LEAST") => LineSpacing::Fixed(v / 100.0),
                            _ => LineSpacing::Percent(if v > 0.0 { v } else { 160.0 }),
                        }
                    }
                    None => LineSpacing::default(),
                };
                if let Some(id) = e.attr("id") {
                    ctx.paras.insert(id.to_string(), PStyle { align, indent: m("intent"), left: m("left"), right: m("right"), before: m("prev"), after: m("next"), spacing, by_char: e.find("breakSetting").and_then(|b| b.attr("breakNonLatinWord")) == Some("BREAK_WORD") });
                }
            }
            "borderFill" => {
                if let Some(id) = e.attr("id") {
                    let fill = e.find("winBrush").and_then(|b| color(b.attr("faceColor"))).filter(|c| *c != [255, 255, 255]);
                    let mut borders = [None; 4];
                    for (i, side) in ["leftBorder", "rightBorder", "topBorder", "bottomBorder"].iter().enumerate() {
                        if let Some(b) = e.child(side) {
                            if b.attr("type").is_some_and(|t| t != "NONE") {
                                let mm = b.attr("width").and_then(|w| w.trim_end_matches("mm").trim().parse::<f32>().ok()).unwrap_or(0.12);
                                borders[i] = Some(Stroke { width: mm_to_pt(mm), color: color(b.attr("color")).unwrap_or([0, 0, 0]) });
                            }
                        }
                    }
                    ctx.fills.insert(id.to_string(), BorderFill { fill, borders });
                }
            }
            _ => {
                for c in e.elements() {
                    walk(ctx, c);
                }
            }
        }
    }
    walk(ctx, root);
}

fn paragraphs(ctx: &mut Ctx, parent: &El) -> Vec<Block> {
    let mut out = vec![];
    for p in parent.elements().filter(|e| e.name == "p") {
        out.extend(paragraph(ctx, p));
    }
    out
}

fn image(ctx: &mut Ctx, id: &str) -> Option<usize> {
    if let Some(i) = ctx.image_ids.get(id) {
        return Some(*i);
    }
    let href = ctx.manifest.get(id).cloned().unwrap_or_else(|| format!("BinData/{id}"));
    let bytes = read_entry(ctx.zip, href.trim_start_matches('/'))?;
    let ext = Path::new(&href).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    ctx.doc.images.push(ImageData { bytes, ext });
    let i = ctx.doc.images.len() - 1;
    ctx.image_ids.insert(id.to_string(), i);
    Some(i)
}

fn paragraph(ctx: &mut Ctx, p: &El) -> Vec<Block> {
    let st = p.attr("paraPrIDRef").and_then(|id| ctx.paras.get(id)).cloned().unwrap_or(PStyle {
        align: Align::Justify,
        indent: 0.0,
        left: 0.0,
        right: 0.0,
        before: 0.0,
        after: 0.0,
        spacing: LineSpacing::default(),
        by_char: false,
    });
    let new_para = |cont: bool| Para {
        runs: vec![],
        align: st.align,
        indent: if cont { 0.0 } else { st.indent },
        left: st.left,
        right: st.right,
        space_before: if cont { 0.0 } else { st.before },
        space_after: st.after,
        line_spacing: st.spacing,
        break_by_char: st.by_char,
    };
    let mut blocks = vec![];
    if p.attr("pageBreak") == Some("1") {
        blocks.push(Block::PageBreak);
    }
    let mut para = new_para(false);
    let mut first_style: Option<CharStyle> = None;
    for run in p.elements().filter(|e| e.name == "run") {
        let style = run.attr("charPrIDRef").and_then(|id| ctx.chars.get(id)).cloned().unwrap_or_default();
        if first_style.is_none() {
            first_style = Some(style.clone());
        }
        for c in run.elements() {
            match c.name.as_str() {
                "t" => {
                    let mut s = String::new();
                    for n in &c.children {
                        match n {
                            XNode::Text(t) => s.push_str(t),
                            XNode::El(e) => match e.name.as_str() {
                                "tab" => s.push('\t'),
                                "lineBreak" => s.push('\n'),
                                "hyphen" => s.push('-'),
                                "nbSpace" | "fwSpace" => s.push(' '),
                                _ => s.push_str(&e.text()),
                            },
                        }
                    }
                    if !s.is_empty() {
                        para.runs.push(Run { text: s, style: style.clone() });
                    }
                }
                "secPr" => {
                    if !ctx.page_set {
                        if let Some(pp) = c.child("pagePr") {
                            let (mut w, mut h) = (pp.num("width") / 100.0, pp.num("height") / 100.0);
                            if pp.attr("landscape") == Some("NARROWLY") && w < h {
                                std::mem::swap(&mut w, &mut h);
                            }
                            if w > 72.0 && h > 72.0 {
                                let m = pp.child("margin");
                                let g = |n: &str| m.map(|m| m.num(n) / 100.0).unwrap_or(0.0);
                                ctx.doc.page = PageSetup { width: w, height: h, left: g("left") + g("gutter"), right: g("right"), top: g("top") + g("header"), bottom: g("bottom") + g("footer") };
                                ctx.page_set = true;
                            }
                        }
                    }
                }
                "tbl" => {
                    if !para.is_empty() {
                        blocks.push(Block::Para(std::mem::replace(&mut para, new_para(true))));
                    }
                    if let Some(t) = table(ctx, c) {
                        blocks.push(Block::Table(t));
                    }
                }
                "pic" => {
                    let sz = c.child("sz").or_else(|| c.child("curSz"));
                    let (w, h) = sz.map(|s| (s.num("width") / 100.0, s.num("height") / 100.0)).unwrap_or((100.0, 100.0));
                    if let Some(idx) = c.find("img").and_then(|i| i.attr("binaryItemIDRef")).and_then(|id| image(ctx, id)) {
                        if !para.is_empty() {
                            blocks.push(Block::Para(std::mem::replace(&mut para, new_para(true))));
                        }
                        blocks.push(Block::Image(ImageBlock { index: idx, width: w, height: h }));
                    }
                }
                "equation" => {
                    let script = c.find("script").map(|s| s.text()).unwrap_or_default();
                    para.runs.push(Run { text: format!("[수식: {}]", script.trim()), style: style.clone() });
                }
                "ctrl" => {
                    for k in c.elements() {
                        if k.name == "footNote" || k.name == "endNote" {
                            let note = k.find("subList").map(|s| paragraphs(ctx, s)).unwrap_or_default();
                            ctx.doc.notes.push(note);
                            let mut st = style.clone();
                            st.superscript = true;
                            para.runs.push(Run { text: format!("{})", ctx.doc.notes.len()), style: st });
                        }
                    }
                }
                // 글상자 등 그리기 개체 안의 글
                "rect" | "ellipse" | "polygon" | "curve" | "arc" | "container" | "textart" => {
                    let mut inner = vec![];
                    collect_draw_text(ctx, c, &mut inner);
                    if !inner.is_empty() {
                        if !para.is_empty() {
                            blocks.push(Block::Para(std::mem::replace(&mut para, new_para(true))));
                        }
                        blocks.extend(inner);
                    }
                }
                _ => {}
            }
        }
    }
    if !para.runs.is_empty() || blocks.iter().all(|b| matches!(b, Block::PageBreak)) {
        if para.runs.is_empty() {
            para.runs.push(Run { text: String::new(), style: first_style.unwrap_or_default() });
        }
        blocks.push(Block::Para(para));
    }
    blocks
}

fn collect_draw_text(ctx: &mut Ctx, e: &El, out: &mut Vec<Block>) {
    for c in e.elements() {
        if c.name == "subList" {
            out.extend(paragraphs(ctx, c));
        } else if c.name == "pic" {
            let sz = c.child("sz");
            let (w, h) = sz.map(|s| (s.num("width") / 100.0, s.num("height") / 100.0)).unwrap_or((100.0, 100.0));
            if let Some(idx) = c.find("img").and_then(|i| i.attr("binaryItemIDRef")).and_then(|id| image(ctx, id)) {
                out.push(Block::Image(ImageBlock { index: idx, width: w, height: h }));
            }
        } else {
            collect_draw_text(ctx, c, out);
        }
    }
}

fn margins(m: &El) -> [f32; 4] {
    ["left", "right", "top", "bottom"].map(|k| m.num(k) / 100.0)
}

fn table(ctx: &mut Ctx, e: &El) -> Option<Table> {
    let mut t = Table { rows: e.num("rowCnt") as usize, cols: e.num("colCnt") as usize, cells: vec![] };
    let table_pad = e.child("inMargin").map(margins).unwrap_or(DEFAULT_CELL_PADDING);
    for tr in e.elements().filter(|x| x.name == "tr") {
        for tc in tr.elements().filter(|x| x.name == "tc") {
            let addr = tc.child("cellAddr");
            let span = tc.child("cellSpan");
            let sz = tc.child("cellSz");
            let blocks = tc.child("subList").map(|s| paragraphs(ctx, s)).unwrap_or_default();
            let bf = tc.attr("borderFillIDRef").and_then(|id| ctx.fills.get(id)).copied().unwrap_or_default();
            t.cells.push(Cell {
                col: addr.map(|a| a.num("colAddr") as usize).unwrap_or(0),
                row: addr.map(|a| a.num("rowAddr") as usize).unwrap_or(0),
                col_span: span.map(|s| s.num("colSpan") as usize).unwrap_or(1).max(1),
                row_span: span.map(|s| s.num("rowSpan") as usize).unwrap_or(1).max(1),
                width: sz.map(|s| s.num("width") / 100.0).unwrap_or(0.0),
                height: sz.map(|s| s.num("height") / 100.0).unwrap_or(0.0),
                blocks,
                fill: bf.fill,
                borders: bf.borders,
                padding: match tc.child("cellMargin") {
                    Some(m) if tc.attr("hasMargin") == Some("1") => margins(m),
                    _ => table_pad,
                },
                valign: match tc.child("subList").and_then(|s| s.attr("vertAlign")) {
                    Some("CENTER") => 1,
                    Some("BOTTOM") => 2,
                    _ => 0,
                },
            });
        }
    }
    if t.cells.is_empty() {
        return None;
    }
    t.rows = t.rows.max(t.cells.iter().map(|c| c.row + c.row_span).max().unwrap_or(0));
    t.cols = t.cols.max(t.cells.iter().map(|c| c.col + c.col_span).max().unwrap_or(0));
    Some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_tree() {
        let x = parse_xml(r#"<a:root><hp:t>가&amp;나<hp:tab/>다&#65;</hp:t><b x="1"/></a:root>"#).unwrap();
        let r = x.child("root").unwrap();
        assert_eq!(r.child("t").unwrap().text(), "가&나다A");
        assert_eq!(r.child("b").unwrap().attr("x"), Some("1"));
        assert_eq!(color(Some("#FF8000")), Some([255, 128, 0]));
        assert_eq!(color(Some("none")), None);
    }
}
