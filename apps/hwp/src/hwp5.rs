//! HWP 5.0 바이너리(OLE 복합 파일) 읽기.
//!
//! 스트림: FileHeader, DocInfo, BodyText/SectionN (배포용은 ViewText/SectionN, AES 암호화),
//! BinData/BINxxxx.ext. 압축은 헤더 없는 deflate. 본문은 (태그, 수준, 크기) 레코드의 나열이고
//! 수준으로 나무 구조를 이룬다.

use crate::model::*;
use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::Path;

// 레코드 태그
const DOCUMENT_PROPERTIES: u16 = 0x010;
const BIN_DATA: u16 = 0x012;
const BORDER_FILL: u16 = 0x014;
const CHAR_SHAPE: u16 = 0x015;
const PARA_SHAPE: u16 = 0x019;
const DISTRIBUTE_DOC_DATA: u16 = 0x01C;
const PARA_HEADER: u16 = 0x042;
const PARA_TEXT: u16 = 0x043;
const PARA_CHAR_SHAPE: u16 = 0x044;
const CTRL_HEADER: u16 = 0x047;
const LIST_HEADER: u16 = 0x048;
const PAGE_DEF: u16 = 0x049;
const SHAPE_COMPONENT_PICTURE: u16 = 0x055;
const TABLE: u16 = 0x04D;
const EQEDIT: u16 = 0x058;

fn u16_at(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).unwrap_or(0)
}
fn u32_at(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0)
}
fn i32_at(d: &[u8], o: usize) -> i32 {
    u32_at(d, o) as i32
}

fn colorref(v: u32) -> [u8; 3] {
    [(v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8]
}

#[derive(Debug, Clone)]
pub struct Rec {
    pub tag: u16,
    pub level: u16,
    pub data: Vec<u8>,
}

pub fn parse_records(buf: &[u8]) -> Vec<Rec> {
    let mut out = vec![];
    let mut p = 0usize;
    while p + 4 <= buf.len() {
        let h = u32_at(buf, p);
        p += 4;
        let tag = (h & 0x3FF) as u16;
        let level = ((h >> 10) & 0x3FF) as u16;
        let mut size = (h >> 20) as usize;
        if size == 0xFFF {
            if p + 4 > buf.len() {
                break;
            }
            size = u32_at(buf, p) as usize;
            p += 4;
        }
        let end = (p + size).min(buf.len());
        out.push(Rec { tag, level, data: buf[p..end].to_vec() });
        p = end;
    }
    out
}

/// 수준(level)으로 만든 나무의 마디.
#[derive(Debug)]
pub struct Node {
    pub rec: Rec,
    pub children: Vec<Node>,
}

pub fn build_tree(recs: Vec<Rec>) -> Vec<Node> {
    // 각 레코드는 자기보다 수준이 낮은 가장 가까운 앞 레코드의 자식
    fn take(recs: &mut std::iter::Peekable<std::vec::IntoIter<Rec>>, level: u16) -> Vec<Node> {
        let mut out = vec![];
        while let Some(r) = recs.peek() {
            if r.level < level {
                break;
            }
            let r = recs.next().unwrap();
            let lv = r.level;
            let children = take(recs, lv + 1);
            out.push(Node { rec: r, children });
        }
        out
    }
    let mut it = recs.into_iter().peekable();
    let mut roots = vec![];
    while it.peek().is_some() {
        let lv = it.peek().unwrap().level;
        roots.extend(take(&mut it, lv));
    }
    roots
}

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![];
    flate2::read::DeflateDecoder::new(data).read_to_end(&mut out).context("압축 풀기 실패")?;
    Ok(out)
}

#[derive(Debug, Clone)]
struct ParaShape {
    align: Align,
    left: f32,
    right: f32,
    indent: f32,
    before: f32,
    after: f32,
    spacing: LineSpacing,
    by_char: bool,
}

struct BinEntry {
    id: u16,
    ext: String,
    compress: u16,
}

struct Ctx {
    char_shapes: Vec<CharStyle>,
    para_shapes: Vec<ParaShape>,
    fills: Vec<BorderFill>,
    /// BinData 항목 번호(1부터) → Document::images 위치
    bin_index: Vec<Option<usize>>,
    doc: Document,
    page_set: bool,
}

fn read_stream<F: Read + std::io::Seek>(cf: &mut cfb::CompoundFile<F>, name: &str) -> Option<Vec<u8>> {
    let mut s = cf.open_stream(name).ok()?;
    let mut v = vec![];
    s.read_to_end(&mut v).ok()?;
    Some(v)
}

pub fn read(path: &Path) -> Result<Document> {
    let bytes = std::fs::read(path).with_context(|| format!("읽기 실패: {}", path.display()))?;
    read_bytes(bytes)
}

pub fn read_bytes(bytes: Vec<u8>) -> Result<Document> {
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(bytes)).context("HWP 파일 형식이 아닙니다(OLE 구조를 읽지 못함)")?;
    let header = read_stream(&mut cf, "/FileHeader").context("FileHeader가 없습니다")?;
    if !header.starts_with(b"HWP Document File") {
        bail!("HWP 문서 서명이 없습니다");
    }
    let version = u32_at(&header, 32);
    let props = u32_at(&header, 36);
    let compressed = props & 1 != 0;
    if props & 2 != 0 {
        bail!("암호가 걸린 HWP 문서는 열 수 없습니다");
    }
    let distribution = props & 4 != 0;
    if version >> 24 != 5 {
        bail!("HWP 5.0 형식만 지원합니다(이 파일: {}.x)", version >> 24);
    }

    let mut doc_info = read_stream(&mut cf, "/DocInfo").context("DocInfo가 없습니다")?;
    if compressed {
        doc_info = inflate(&doc_info)?;
    }
    let mut ctx = Ctx { char_shapes: vec![], para_shapes: vec![], fills: vec![], bin_index: vec![], doc: Document { kind: "HWP", ..Default::default() }, page_set: false };
    let mut bins: Vec<BinEntry> = vec![];
    let mut sections = 1u16;
    for r in parse_records(&doc_info) {
        match r.tag {
            DOCUMENT_PROPERTIES => sections = u16_at(&r.data, 0).max(1),
            CHAR_SHAPE => ctx.char_shapes.push(char_shape(&r.data)),
            PARA_SHAPE => ctx.para_shapes.push(para_shape(&r.data)),
            BORDER_FILL => ctx.fills.push(border_fill(&r.data)),
            BIN_DATA => {
                let p = u16_at(&r.data, 0);
                let kind = p & 0xF;
                if kind == 0 {
                    // 바깥 파일 연결
                    bins.push(BinEntry { id: 0, ext: String::new(), compress: 0 });
                } else {
                    let id = u16_at(&r.data, 2);
                    let n = u16_at(&r.data, 4) as usize;
                    let ext: Vec<u16> = (0..n).map(|i| u16_at(&r.data, 6 + i * 2)).collect();
                    bins.push(BinEntry { id, ext: String::from_utf16_lossy(&ext).to_lowercase(), compress: (p >> 4) & 3 });
                }
            }
            _ => {}
        }
    }

    // 그림 데이터
    for b in &bins {
        if b.id == 0 {
            ctx.bin_index.push(None);
            continue;
        }
        let name = format!("/BinData/BIN{:04X}.{}", b.id, b.ext);
        let alt = format!("/BinData/BIN{:04x}.{}", b.id, b.ext);
        let raw = read_stream(&mut cf, &name).or_else(|| read_stream(&mut cf, &alt));
        match raw {
            Some(raw) => {
                let want = b.compress == 1 || (b.compress == 0 && compressed);
                let data = if want { inflate(&raw).unwrap_or(raw) } else { raw };
                ctx.doc.images.push(ImageData { bytes: data, ext: b.ext.clone() });
                ctx.bin_index.push(Some(ctx.doc.images.len() - 1));
            }
            None => ctx.bin_index.push(None),
        }
    }

    // 본문
    for s in 0..sections {
        let name = if distribution { format!("/ViewText/Section{s}") } else { format!("/BodyText/Section{s}") };
        let Some(mut data) = read_stream(&mut cf, &name) else {
            if s == 0 {
                bail!("본문 스트림이 없습니다");
            }
            break;
        };
        if distribution {
            data = decrypt_distribution(&data).context("배포용 문서 풀기 실패")?;
        }
        if compressed {
            data = inflate(&data).with_context(|| format!("구역 {s} 압축 풀기 실패"))?;
        }
        let tree = build_tree(parse_records(&data));
        let blocks = paragraphs(&mut ctx, &tree);
        if s > 0 && !blocks.is_empty() {
            ctx.doc.blocks.push(Block::PageBreak);
        }
        ctx.doc.blocks.extend(blocks);
    }

    if ctx.doc.blocks.iter().all(|b| matches!(b, Block::Para(p) if p.is_empty())) {
        // 본문을 못 읽었으면 미리보기 글이라도
        if let Some(prv) = read_stream(&mut cf, "/PrvText") {
            let w: Vec<u16> = prv.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let text = String::from_utf16_lossy(&w);
            if text.trim().is_empty() {
                return Ok(ctx.doc);
            }
            ctx.doc.warnings.push("본문을 해석하지 못해 미리보기 글만 보여 줍니다".into());
            ctx.doc.blocks = text.lines().map(|l| Block::Para(Para { runs: vec![Run { text: l.to_string(), style: CharStyle::default() }], ..Default::default() })).collect();
        }
    }
    Ok(ctx.doc)
}

/// 배포용 문서: 첫 레코드(DISTRIBUTE_DOC_DATA 256바이트)에서 AES 키를 만들어 나머지를 푼다.
fn decrypt_distribution(data: &[u8]) -> Result<Vec<u8>> {
    use aes::cipher::{BlockDecrypt, KeyInit};
    let recs = parse_records(&data[..data.len().min(4 + 256)]);
    let first = recs.first().context("배포용 데이터가 없습니다")?;
    if first.tag != DISTRIBUTE_DOC_DATA || first.data.len() < 256 {
        bail!("배포용 데이터 레코드가 없습니다");
    }
    let mut buf = first.data[..256].to_vec();
    let seed = u32_at(&buf, 0);
    // MS Visual C rand()
    let mut state = seed;
    let mut rand = || {
        state = state.wrapping_mul(214013).wrapping_add(2531011);
        (state >> 16) & 0x7FFF
    };
    let mut i = 0usize;
    while i < 256 {
        let key = (rand() & 0xFF) as u8;
        let n = (rand() & 0xF) as usize + 1;
        for _ in 0..n {
            if i >= 256 {
                break;
            }
            if i >= 4 {
                buf[i] ^= key;
            }
            i += 1;
        }
    }
    let off = 4 + (seed & 0xF) as usize;
    let key: [u8; 16] = buf[off..off + 16].try_into().unwrap();
    let cipher = aes::Aes128::new(&key.into());
    let mut rest = data[4 + 256..].to_vec();
    let usable = rest.len() / 16 * 16;
    for chunk in rest[..usable].chunks_exact_mut(16) {
        cipher.decrypt_block(chunk.into());
    }
    rest.truncate(usable);
    Ok(rest)
}

fn char_shape(d: &[u8]) -> CharStyle {
    let size = i32_at(d, 42) as f32 / 100.0;
    let p = u32_at(d, 46);
    CharStyle {
        size: if size > 0.5 { size } else { 10.0 },
        italic: p & 1 != 0,
        bold: p & 2 != 0,
        underline: (p >> 2) & 3 == 1,
        superscript: p & (1 << 15) != 0,
        subscript: p & (1 << 16) != 0,
        strike: (p >> 18) & 7 != 0,
        color: colorref(u32_at(d, 52)),
    }
}

fn para_shape(d: &[u8]) -> ParaShape {
    let p1 = u32_at(d, 0);
    let align = match (p1 >> 2) & 7 {
        1 => Align::Left,
        2 => Align::Right,
        3 => Align::Center,
        _ => Align::Justify,
    };
    // 문단 여백 값은 HWPUNIT의 2배로 저장된다
    let u = |o| i32_at(d, o) as f32 / 200.0;
    let (kind, value) = if d.len() >= 54 { (u32_at(d, 46) & 0x1F, u32_at(d, 50) as i32) } else { (p1 & 3, i32_at(d, 24)) };
    let spacing = match kind {
        0 => LineSpacing::Percent(if value > 0 { value as f32 } else { 160.0 }),
        1 => LineSpacing::Fixed(value as f32 / 100.0),
        2 => LineSpacing::Extra(value as f32 / 100.0),
        _ => LineSpacing::Percent(160.0),
    };
    ParaShape { align, left: u(4), right: u(8), indent: u(12), before: u(16), after: u(20), spacing, by_char: p1 & (1 << 7) != 0 }
}

fn border_fill(d: &[u8]) -> BorderFill {
    // 속성(2) 다음 왼·오른·위·아래 순으로 (종류 u8, 굵기 u8, 색 u32)
    let mut borders = [None; 4];
    for (i, b) in borders.iter_mut().enumerate() {
        let o = 2 + i * 6;
        let kind = d.get(o).copied().unwrap_or(0);
        if kind != 0 {
            let w = LINE_WIDTH_MM[(d.get(o + 1).copied().unwrap_or(0) as usize).min(15)];
            *b = Some(Stroke { width: mm_to_pt(w), color: colorref(u32_at(d, o + 2)) });
        }
    }
    let fill_type = u32_at(d, 32);
    let c = u32_at(d, 36);
    // 흰색·투명은 채우지 않음
    let fill = (fill_type & 1 != 0 && c != 0xFFFFFF && c != 0xFFFFFFFF).then(|| colorref(c));
    BorderFill { fill, borders }
}

fn ctrl_id(d: &[u8]) -> [u8; 4] {
    u32_at(d, 0).to_be_bytes()
}

/// 형제 마디들 중 문단(PARA_HEADER)들을 블록으로.
fn paragraphs(ctx: &mut Ctx, nodes: &[Node]) -> Vec<Block> {
    let mut out = vec![];
    for n in nodes {
        if n.rec.tag == PARA_HEADER {
            out.extend(paragraph(ctx, n));
        }
    }
    out
}

enum Seg {
    Text(String, u32),
    Ctrl(usize),
}

fn paragraph(ctx: &mut Ctx, node: &Node) -> Vec<Block> {
    let ps_id = u16_at(&node.rec.data, 8) as usize;
    let shape = ctx.para_shapes.get(ps_id).cloned().unwrap_or(ParaShape {
        align: Align::Justify,
        left: 0.0,
        right: 0.0,
        indent: 0.0,
        before: 0.0,
        after: 0.0,
        spacing: LineSpacing::default(),
        by_char: false,
    });
    let mut text: &[u8] = &[];
    let mut shapes: Vec<(u32, u32)> = vec![];
    let mut ctrls: Vec<&Node> = vec![];
    for c in &node.children {
        match c.rec.tag {
            PARA_TEXT => text = &c.rec.data,
            PARA_CHAR_SHAPE => {
                shapes = c.rec.data.chunks_exact(8).map(|ch| (u32_at(ch, 0), u32_at(ch, 4))).collect();
            }
            CTRL_HEADER => ctrls.push(c),
            _ => {}
        }
    }
    let first_shape = shapes.first().map(|s| s.1).unwrap_or(0);

    // 글자 → 조각(글자 모양 바뀜·조판 부호 위치에서 끊음)
    let wchars: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let mut segs: Vec<Seg> = vec![];
    let mut cur = String::new();
    let mut cur_shape = first_shape;
    let mut next_ctrl = 0usize;
    let mut i = 0usize;
    let shape_at = |pos: u32| -> u32 {
        let mut s = first_shape;
        for (p, id) in &shapes {
            if *p <= pos {
                s = *id;
            } else {
                break;
            }
        }
        s
    };
    while i < wchars.len() {
        let pos = i as u32;
        let sh = shape_at(pos);
        if sh != cur_shape {
            if !cur.is_empty() {
                segs.push(Seg::Text(std::mem::take(&mut cur), cur_shape));
            }
            cur_shape = sh;
        }
        let c = wchars[i];
        match c {
            13 => break,
            10 => {
                cur.push('\n');
                i += 1;
            }
            24 => {
                cur.push('-');
                i += 1;
            }
            30 | 31 => {
                cur.push(' ');
                i += 1;
            }
            9 => {
                cur.push('\t');
                i += 8;
            }
            1 | 2 | 3 | 11 | 12 | 14 | 15 | 16 | 17 | 18 | 21 | 22 | 23 => {
                if !cur.is_empty() {
                    segs.push(Seg::Text(std::mem::take(&mut cur), cur_shape));
                }
                segs.push(Seg::Ctrl(next_ctrl));
                next_ctrl += 1;
                i += 8;
            }
            4..=8 | 19 | 20 => i += 8,
            0..=31 => i += 1,
            _ => {
                // 서로게이트 쌍 처리
                if (0xD800..0xDC00).contains(&c) && i + 1 < wchars.len() {
                    let s = String::from_utf16_lossy(&wchars[i..i + 2]);
                    cur.push_str(&s);
                    i += 2;
                } else {
                    cur.push(char::from_u32(c as u32).unwrap_or('\u{FFFD}'));
                    i += 1;
                }
            }
        }
    }
    if !cur.is_empty() {
        segs.push(Seg::Text(cur, cur_shape));
    }

    let style_of = |ctx: &Ctx, id: u32| ctx.char_shapes.get(id as usize).cloned().unwrap_or_default();
    let new_para = |cont: bool| Para {
        runs: vec![],
        align: shape.align,
        indent: if cont { 0.0 } else { shape.indent },
        left: shape.left,
        right: shape.right,
        space_before: if cont { 0.0 } else { shape.before },
        space_after: shape.after,
        line_spacing: shape.spacing,
        break_by_char: shape.by_char,
    };
    let mut blocks = vec![];
    let mut para = new_para(false);
    // 빈 문단도 높이를 갖도록 글자 모양을 남긴다
    if segs.iter().all(|s| matches!(s, Seg::Ctrl(_))) && ctrls.is_empty() {
        para.runs.push(Run { text: String::new(), style: style_of(ctx, first_shape) });
    }
    for seg in segs {
        match seg {
            Seg::Text(t, sh) => {
                let style = style_of(ctx, sh);
                para.runs.push(Run { text: t, style });
            }
            Seg::Ctrl(k) => {
                let Some(c) = ctrls.get(k) else { continue };
                let id = ctrl_id(&c.rec.data);
                match &id {
                    b"tbl " => {
                        if !para.is_empty() {
                            blocks.push(Block::Para(std::mem::replace(&mut para, new_para(true))));
                        }
                        if let Some(t) = table(ctx, c) {
                            blocks.push(Block::Table(t));
                        }
                    }
                    b"gso " => {
                        let mut objs = vec![];
                        gso(ctx, c, &mut objs);
                        if !objs.is_empty() {
                            if !para.is_empty() {
                                blocks.push(Block::Para(std::mem::replace(&mut para, new_para(true))));
                            }
                            blocks.extend(objs);
                        }
                    }
                    b"fn  " | b"en  " => {
                        let note = paragraphs(ctx, &c.children);
                        ctx.doc.notes.push(note);
                        let mut style = style_of(ctx, cur_shape);
                        style.superscript = true;
                        para.runs.push(Run { text: format!("{})", ctx.doc.notes.len()), style });
                    }
                    b"secd" => {
                        if !ctx.page_set {
                            if let Some(pd) = c.children.iter().find(|x| x.rec.tag == PAGE_DEF) {
                                ctx.doc.page = page_def(&pd.rec.data);
                                ctx.page_set = true;
                            }
                        }
                    }
                    b"eqed" => {
                        if let Some(eq) = c.children.iter().find(|x| x.rec.tag == EQEDIT) {
                            let n = u16_at(&eq.rec.data, 4) as usize;
                            let w: Vec<u16> = (0..n).map(|i| u16_at(&eq.rec.data, 6 + i * 2)).collect();
                            let script = String::from_utf16_lossy(&w);
                            para.runs.push(Run { text: format!("[수식: {}]", script.trim()), style: style_of(ctx, cur_shape) });
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if !para.runs.is_empty() || blocks.is_empty() {
        if para.runs.is_empty() {
            para.runs.push(Run { text: String::new(), style: style_of(ctx, first_shape) });
        }
        blocks.push(Block::Para(para));
    }
    blocks
}

fn page_def(d: &[u8]) -> PageSetup {
    let u = |i: usize| u32_at(d, i * 4) as f32 / 100.0;
    let (mut w, mut h) = (u(0), u(1));
    let landscape = u32_at(d, 36) & 1 != 0;
    if landscape && w < h {
        std::mem::swap(&mut w, &mut h);
    }
    if w < 72.0 || h < 72.0 {
        return PageSetup::default();
    }
    PageSetup { width: w, height: h, left: u(2) + u(8), right: u(3), top: u(4) + u(6), bottom: u(5) + u(7) }
}

fn table(ctx: &mut Ctx, node: &Node) -> Option<Table> {
    let mut t = Table::default();
    let mut cur: Option<Cell> = None;
    let mut table_pad = DEFAULT_CELL_PADDING;
    for c in &node.children {
        match c.rec.tag {
            TABLE => {
                t.rows = u16_at(&c.rec.data, 4) as usize;
                t.cols = u16_at(&c.rec.data, 6) as usize;
                let d = &c.rec.data;
                let m = [u16_at(d, 10), u16_at(d, 12), u16_at(d, 14), u16_at(d, 16)].map(|v| v as f32 / 100.0);
                if m.iter().sum::<f32>() > 0.0 && m.iter().all(|v| *v < 50.0) {
                    table_pad = m;
                }
            }
            LIST_HEADER => {
                if let Some(cell) = cur.take() {
                    t.cells.push(cell);
                }
                let d = &c.rec.data;
                let fill_id = u16_at(d, 32) as usize;
                let bf = if fill_id > 0 { ctx.fills.get(fill_id - 1).copied().unwrap_or_default() } else { BorderFill::default() };
                cur = Some(Cell {
                    col: u16_at(d, 8) as usize,
                    row: u16_at(d, 10) as usize,
                    col_span: (u16_at(d, 12) as usize).max(1),
                    row_span: (u16_at(d, 14) as usize).max(1),
                    width: u32_at(d, 16) as f32 / 100.0,
                    height: u32_at(d, 20) as f32 / 100.0,
                    blocks: vec![],
                    fill: bf.fill,
                    borders: bf.borders,
                    padding: {
                        let m = [u16_at(d, 24), u16_at(d, 26), u16_at(d, 28), u16_at(d, 30)].map(|v| v as f32 / 100.0);
                        if m.iter().sum::<f32>() > 0.0 { m } else { table_pad }
                    },
                    valign: ((u32_at(d, 4) >> 5) & 3) as u8,
                });
            }
            PARA_HEADER => {
                let blocks = paragraph(ctx, c);
                if let Some(cell) = cur.as_mut() {
                    cell.blocks.extend(blocks);
                }
            }
            _ => {}
        }
    }
    if let Some(cell) = cur.take() {
        t.cells.push(cell);
    }
    if t.cells.is_empty() {
        return None;
    }
    t.rows = t.rows.max(t.cells.iter().map(|c| c.row + c.row_span).max().unwrap_or(0));
    t.cols = t.cols.max(t.cells.iter().map(|c| c.col + c.col_span).max().unwrap_or(0));
    Some(t)
}

/// 그리기 개체: 그림과 글상자 글을 블록으로.
fn gso(ctx: &mut Ctx, node: &Node, out: &mut Vec<Block>) {
    let d = &node.rec.data;
    let (w, h) = (u32_at(d, 16) as f32 / 100.0, u32_at(d, 20) as f32 / 100.0);
    fn walk(ctx: &mut Ctx, n: &Node, w: f32, h: f32, out: &mut Vec<Block>) {
        let mut i = 0;
        while i < n.children.len() {
            let c = &n.children[i];
            match c.rec.tag {
                SHAPE_COMPONENT_PICTURE => {
                    let bin = u16_at(&c.rec.data, 71) as usize;
                    if let Some(Some(idx)) = ctx.bin_index.get(bin.wrapping_sub(1)) {
                        out.push(Block::Image(ImageBlock { index: *idx, width: w, height: h }));
                    }
                }
                LIST_HEADER => {
                    // 글상자: 뒤따르는 문단들
                    let mut j = i + 1;
                    while j < n.children.len() && n.children[j].rec.tag == PARA_HEADER {
                        out.extend(paragraph(ctx, &n.children[j]));
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                PARA_HEADER => out.extend(paragraph(ctx, c)),
                _ => walk(ctx, c, w, h, out),
            }
            i += 1;
        }
    }
    walk(ctx, node, w, h, out);
}

/// 개발용: 본문 레코드 나무를 출력(`lite-hwp --dump-records 파일`).
pub fn dump(path: &Path) -> Result<()> {
    let mut cf = cfb::open(path).context("OLE 구조를 읽지 못함")?;
    let header = read_stream(&mut cf, "/FileHeader").unwrap_or_default();
    let compressed = header.get(36).is_some_and(|b| b & 1 != 0);
    for i in 0.. {
        let Some(raw) = read_stream(&mut cf, &format!("/BodyText/Section{i}")) else { break };
        let data = if compressed { inflate(&raw)? } else { raw };
        println!("== Section{i}");
        for r in parse_records(&data) {
            let preview: String = if r.tag == 0x43 {
                String::from_utf16_lossy(&r.data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).chars().map(|c| if (c as u32) < 32 { '·' } else { c }).take(50).collect()
            } else {
                r.data.iter().take(32).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
            };
            println!("{}{:#05x} ({}) {}", "  ".repeat(r.level as usize), r.tag, r.data.len(), preview);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_tree_by_level() {
        let mk = |tag: u16, level: u16, data: &[u8]| {
            let h = (tag as u32) | ((level as u32) << 10) | ((data.len() as u32) << 20);
            let mut v = h.to_le_bytes().to_vec();
            v.extend_from_slice(data);
            v
        };
        let mut buf = vec![];
        buf.extend(mk(PARA_HEADER, 0, &[0; 4]));
        buf.extend(mk(PARA_TEXT, 1, &[0x41, 0, 13, 0]));
        buf.extend(mk(CTRL_HEADER, 1, b" lbt"));
        buf.extend(mk(TABLE, 2, &[0; 8]));
        buf.extend(mk(PARA_HEADER, 0, &[0; 4]));
        let recs = parse_records(&buf);
        assert_eq!(recs.len(), 5);
        let tree = build_tree(recs);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].children.len(), 2);
        assert_eq!(tree[0].children[1].children.len(), 1);
        assert_eq!(&ctrl_id(&tree[0].children[1].rec.data), b"tbl ");
    }
}
