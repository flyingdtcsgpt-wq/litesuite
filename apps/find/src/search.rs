//! 검색 실행.
//!
//! 이름 덩어리를 128KB쯤씩 나눠 코어마다 한 구간씩 훑는다. 구간마다:
//!
//! 1. 대소문자를 무시해야 하면 구간을 통째로 소문자로 접는다(접은 것은 캐시에 머무는 작은 버퍼).
//!    검색어에 대소문자가 없으면(한글·숫자) 접지 않는다.
//! 2. 가장 긴 낱말을 구간 전체에서 한 번에 찾는다(SIMD 부분 문자열 찾기). 이름 하나하나를 견주지 않는다.
//! 3. 걸린 이름에만 나머지 조건(다른 낱말, 확장자, 크기, 경로 …)을 본다.
//!
//! 항목이 이름순으로 저장되어 있어 결과는 모으기만 하면 이름순이다.

use crate::fold::{fold_into, fold_vec, has_case, is_chosung_query, Fold};
use crate::index::{flag, Index, NONE, SEP};
use crate::query::{Node, Parsed};
use memchr::memmem::Finder;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// 무엇을 보일지.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Scope {
    #[default]
    All,
    Files,
    Dirs,
    /// 휴지통에 있는 것만
    Trash,
}

/// 종류(확장자 묶음).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Any,
    Image,
    Doc,
    Video,
    Audio,
    Archive,
    App,
}

impl Kind {
    pub const ALL: [Kind; 7] = [Kind::Any, Kind::Image, Kind::Doc, Kind::Video, Kind::Audio, Kind::Archive, Kind::App];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Any => "모든 종류",
            Kind::Image => "그림",
            Kind::Doc => "문서",
            Kind::Video => "영상",
            Kind::Audio => "음악",
            Kind::Archive => "압축 파일",
            Kind::App => "실행 파일",
        }
    }

    pub fn exts(self) -> &'static [&'static str] {
        use suite_core::catalog::{AUDIO_EXTS, VIDEO_EXTS};
        match self {
            Kind::Any => &[],
            Kind::Image => &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "ico", "heic", "heif", "avif", "svg", "psd", "ai", "raw", "cr2", "cr3", "nef", "arw", "dng"],
            Kind::Doc => &["pdf", "hwp", "hwpx", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf", "csv", "odt", "ods", "odp", "epub"],
            Kind::Video => VIDEO_EXTS,
            Kind::Audio => AUDIO_EXTS,
            Kind::Archive => &["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "cbz", "cbr", "cb7", "cbt", "alz", "egg", "iso", "cab"],
            Kind::App => &["exe", "msi", "bat", "cmd", "com", "lnk", "ps1", "sh", "appimage", "apk", "jar"],
        }
    }

    /// 이 확장자(소문자)가 어느 종류인지. 화면의 아이콘을 고를 때 쓴다.
    pub fn of_ext(ext: &str) -> Kind {
        Kind::ALL[1..].iter().copied().find(|k| k.exts().contains(&ext)).unwrap_or(Kind::Any)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Opts {
    /// 대소문자 구분
    pub case: bool,
    /// 이름뿐 아니라 경로 전체에서 찾기
    pub path: bool,
    pub scope: Scope,
    pub kind: Kind,
    /// 휴지통에 있는 것도 함께 보이기
    pub with_trash: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { case: false, path: false, scope: Scope::All, kind: Kind::Any, with_trash: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SortKey {
    #[default]
    Name,
    /// 들어 있는 폴더
    Path,
    Size,
    Modified,
    /// 지운 때(휴지통)
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

/// 어느 모양의 이름에서 찾는지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hay {
    /// 있는 그대로(대소문자 구분, 또는 검색어에 대소문자가 없을 때)
    Raw,
    Lower,
    Chosung,
}

/// 한 항목의 이름(모양별). 준비하지 않은 모양은 빈 것.
struct Names<'a> {
    raw: &'a [u8],
    lower: &'a [u8],
    cho: &'a [u8],
}

impl Names<'_> {
    #[inline]
    fn get(&self, h: Hay) -> &[u8] {
        match h {
            Hay::Raw => self.raw,
            Hay::Lower => self.lower,
            Hay::Chosung => self.cho,
        }
    }
}

/// 스레드마다 하나씩 두고 다시 쓰는 버퍼.
#[derive(Default)]
struct Scratch {
    lower: Vec<u8>,
    cho: Vec<u8>,
    name: Vec<u8>,
    own: Vec<u8>,
    path: Vec<u8>,
    chain: Vec<u32>,
}

enum M {
    True,
    False,
    Sub { finder: Box<Finder<'static>>, hay: Hay },
    Wild { pat: Vec<u8>, hay: Hay },
    /// 한글을 조합하는 중인 낱말(마지막 글자가 아직 바뀔 수 있다)
    Typing(Box<Typing>),
    Path(Box<PathTerm>),
    /// 확장자(소문자). `ascii`면 접지 않은 이름에서 영문 대소문자만 무시하고 견준다.
    Ext { list: Vec<Vec<u8>>, ascii: bool },
    Size(u64, u64),
    Date(i64, i64),
    /// `flags & mask == want`
    Flags { mask: u8, want: u8 },
    Not(Box<M>),
    All(Vec<M>),
    Any(Vec<M>),
}

impl M {
    fn eval(&self, ix: &Index, e: u32, nm: &Names, sc: &mut Scratch) -> bool {
        match self {
            M::True => true,
            M::False => false,
            M::Sub { finder, hay } => finder.find(nm.get(*hay)).is_some(),
            M::Wild { pat, hay } => wild_match(pat, nm.get(*hay)),
            M::Typing(t) => t.matches(nm.get(t.hay)),
            M::Path(p) => p.matches(ix, e, nm.get(p.hay), sc),
            M::Ext { list, ascii } => {
                let name = if *ascii { nm.raw } else { nm.lower };
                !ix.is_dir(e)
                    && memchr::memrchr(b'.', name).is_some_and(|dot| {
                        let ext = &name[dot + 1..];
                        list.iter().any(|x| if *ascii { x.eq_ignore_ascii_case(ext) } else { x == ext })
                    })
            }
            M::Size(a, b) => (*a..=*b).contains(&ix.size(e)),
            M::Date(a, b) => {
                let t = ix.mtime(e) as i64;
                t != 0 && t >= *a && t < *b
            }
            M::Flags { mask, want } => ix.flags(e) & mask == *want,
            M::Not(m) => !m.eval(ix, e, nm, sc),
            M::All(v) => v.iter().all(|m| m.eval(ix, e, nm, sc)),
            M::Any(v) => v.iter().any(|m| m.eval(ix, e, nm, sc)),
        }
    }

    fn visit(&self, f: &mut impl FnMut(&M)) {
        f(self);
        match self {
            M::Not(m) => m.visit(f),
            M::All(v) | M::Any(v) => v.iter().for_each(|m| m.visit(f)),
            _ => {}
        }
    }
}

/// 조합 중인 한글 글자를 "아직 덜 친 글자"로 보고 찾는다. 두벌식으로 `보고서`를 치면 입력 칸의 글은
/// `ㅂ → 보 → 복 → 보고 → 보곳 → 보고서`로 바뀌는데, 글자 그대로만 찾으면 `복`·`보곳`인 순간마다
/// 결과가 엉뚱하게 바뀐다. 조합 중인 마지막 글자는 이렇게 본다:
///
/// - `보`  → 받침이 더 붙을 수 있다: 보, 복, 본 …
/// - `복`  → 겹받침이 될 수 있고(볷), 받침이 다음 글자의 첫소리로 넘어갈 수 있다: 보 + ㄱ으로 시작하는 글자
/// - `닭`  → 그대로, 또는 달 + ㄱ으로 시작하는 글자(달걀)
/// - `닭ㅅ` → 닭 + ㅅ으로 시작하는 글자
struct Typing {
    hay: Hay,
    /// 마지막 글자 앞까지
    head: Vec<u8>,
    /// 먼저 찾을 글: `head`, `head`가 비었으면 마지막 글자가 될 수 있는 글자들의 공통 앞 바이트
    finder: Finder<'static>,
    alts: Vec<Alt>,
}

/// 조합 중인 글자가 될 수 있는 모양 하나: (마지막 글자의 범위, 그다음 글자의 범위).
type Alt = ((u32, u32), Option<(u32, u32)>);

const SYL_FIRST: u32 = 0xAC00;
const SYL_LAST: u32 = 0xD7A3;

/// `h[q..]`가 한글 음절로 시작하면 그 코드.
#[inline]
fn syllable_at(h: &[u8], q: usize) -> Option<u32> {
    let b = h.get(q..q + 3)?;
    if !(0xEA..=0xED).contains(&b[0]) || b[1] & 0xC0 != 0x80 || b[2] & 0xC0 != 0x80 {
        return None;
    }
    let c = ((b[0] & 0x0F) as u32) << 12 | ((b[1] & 0x3F) as u32) << 6 | (b[2] & 0x3F) as u32;
    (SYL_FIRST..=SYL_LAST).contains(&c).then_some(c)
}

/// 첫소리 번호(0~18)로 시작하는 음절 전체의 범위.
fn initial_block(initial: u32) -> (u32, u32) {
    let lo = SYL_FIRST + initial * 588;
    (lo, lo + 587)
}

impl Typing {
    /// 조합 중으로 볼 수 있는 글이면 만든다: 한글 음절로 끝나거나, 음절 뒤에 첫소리 자모 하나로 끝난다.
    fn new(text: &str, case: bool) -> Option<Typing> {
        // 받침 번호(1~27) → 다음 글자의 첫소리가 될 때의 첫소리 번호. 겹받침은 (남는 받침, 넘어가는 첫소리).
        const MOVES: [(u32, u32); 28] = [
            (0, 0), (0, 0), (0, 1), (1, 9), (0, 2), (4, 12), (4, 18), (0, 3), (0, 5), (8, 0), (8, 6), (8, 7), (8, 9), (8, 16),
            (8, 17), (8, 18), (0, 6), (0, 7), (17, 9), (0, 9), (0, 10), (0, 11), (0, 12), (0, 14), (0, 15), (0, 16), (0, 17), (0, 18),
        ];
        let last = text.chars().next_back()?;
        let head = &text[..text.len() - last.len_utf8()];
        let c = last as u32;
        let alts = if (SYL_FIRST..=SYL_LAST).contains(&c) {
            let fin = (c - SYL_FIRST) % 28;
            let open = c - fin;
            if fin == 0 {
                vec![((c, c + 27), None)]
            } else {
                // 겹받침으로 이어질 수 있는 받침: ㄱ→ㄳ, ㄴ→ㄵㄶ, ㄹ→ㄺ…ㅀ, ㅂ→ㅄ
                let grow = match fin {
                    1 => 3,
                    4 => 6,
                    8 => 15,
                    17 => 18,
                    f => f,
                };
                let (stay, moved) = MOVES[fin as usize];
                vec![((c, open + grow), None), ((open + stay, open + stay), Some(initial_block(moved)))]
            }
        } else {
            // 음절 뒤에 붙은 첫소리 자모 하나
            let initial = crate::fold::chosung_index(last).filter(|_| head.chars().next_back().is_some_and(|p| (SYL_FIRST..=SYL_LAST).contains(&(p as u32))))?;
            vec![(initial_block(initial), None)]
        };
        let (hay, head) = if case || !has_case(head) { (Hay::Raw, head.as_bytes().to_vec()) } else { (Hay::Lower, fold_vec(head.as_bytes(), Fold::Lower)) };
        let anchor = if head.is_empty() {
            // 마지막 글자가 될 수 있는 글자들의 UTF-8 앞부분 가운데 모두 같은 바이트들
            let utf8 = |c: u32| {
                let mut b = [0u8; 4];
                if let Some(ch) = char::from_u32(c) {
                    ch.encode_utf8(&mut b);
                }
                b
            };
            let (lo, hi) = (utf8(alts.iter().map(|a| a.0 .0).min()?), utf8(alts.iter().map(|a| a.0 .1).max()?));
            lo.iter().zip(&hi).take(3).take_while(|(a, b)| a == b).map(|(a, _)| *a).collect()
        } else {
            head.clone()
        };
        Some(Typing { hay, head, finder: Finder::new(&anchor).into_owned(), alts })
    }

    fn matches(&self, h: &[u8]) -> bool {
        let fits = |q: usize| {
            syllable_at(h, q).is_some_and(|c| self.alts.iter().any(|&((lo, hi), next)| lo <= c && c <= hi && next.is_none_or(|(a, b)| syllable_at(h, q + 3).is_some_and(|d| a <= d && d <= b))))
        };
        if self.finder.needle().is_empty() {
            return (0..h.len()).any(fits);
        }
        // 겹쳐 나오는 자리도 빠뜨리지 않게 한 바이트씩 옮겨 가며 찾는다
        let mut from = 0;
        while let Some(off) = self.finder.find(&h[from..]) {
            if fits(from + off + self.head.len()) {
                return true;
            }
            from += off + 1;
        }
        false
    }
}

/// `*`(아무 글자들)와 `?`(한 글자)로 이름 전체를 맞춰 본다.
fn wild_match(pat: &[u8], s: &[u8]) -> bool {
    // UTF-8 한 글자의 바이트 수(이어지는 바이트를 함께 넘긴다)
    let step = |s: &[u8], i: usize| 1 + s[i + 1..].iter().take(3).take_while(|&&b| b & 0xC0 == 0x80).count();
    let (mut p, mut i) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && pat[p] == b'*' {
            back = Some((p, i));
            p += 1;
        } else if p < pat.len() && pat[p] == b'?' {
            p += 1;
            i += step(s, i);
        } else if p < pat.len() && pat[p] == s[i] {
            p += 1;
            i += 1;
        } else if let Some((star, at)) = back {
            let at = at + step(s, at);
            back = Some((star, at));
            p = star + 1;
            i = at;
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == b'*')
}

/// 경로에서 찾는 낱말. "항목의 전체 경로(접은 것)에 이 글이 들어 있다"와 정확히 같은 결과를 내되,
/// 경로를 만들지 않고 판단한다: 글의 끝 조각은 어떤 항목의 이름에서 끝나고(그 항목과 그 아래 전부가 맞는다),
/// 앞 조각들은 그 항목의 조상 이름들과 맞아야 한다. 폴더마다 "내 아래는 전부 맞는가"를 한 번만 계산해 둔다.
struct PathTerm {
    hay: Hay,
    term: Vec<u8>,
    finder: Finder<'static>,
    /// 구분자 개수
    k: usize,
    /// 마지막 조각(구분자로 끝나는 글이면 빈 것)
    tail: Vec<u8>,
    /// 마지막 조각 앞부분(구분자로 끝난다)
    lead: Vec<u8>,
    /// 구분자로 끝나는 글일 때: 끝 구분자 바로 앞 조각과, 그 앞부분
    prev: Vec<u8>,
    lead2: Vec<u8>,
    /// 폴더별 기억: 0 모름, 1 아래가 맞지 않음, 2 아래가 전부 맞음
    state: Vec<AtomicU8>,
}

impl PathTerm {
    fn new(ix: &Index, hay: Hay, term: Vec<u8>) -> PathTerm {
        let k = memchr::memchr_iter(SEP, &term).count();
        let cut = memchr::memrchr(SEP, &term).map_or(0, |i| i + 1);
        let (lead, tail) = (term[..cut].to_vec(), term[cut..].to_vec());
        let (mut prev, mut lead2) = (vec![], vec![]);
        if k > 0 && tail.is_empty() {
            let body = &term[..term.len() - 1];
            let cut = memchr::memrchr(SEP, body).map_or(0, |i| i + 1);
            lead2 = body[..cut].to_vec();
            prev = body[cut..].to_vec();
        }
        PathTerm { hay, finder: Finder::new(&term).into_owned(), term, k, tail, lead, prev, lead2, state: (0..ix.len()).map(|_| AtomicU8::new(0)).collect() }
    }

    fn fold_name(&self, src: &[u8], out: &mut Vec<u8>) {
        out.clear();
        out.resize(src.len(), 0);
        match self.hay {
            Hay::Lower => fold_into(src, out, Fold::Lower),
            _ => out.copy_from_slice(src),
        }
    }

    /// `parent`의 경로 + 구분자가 `lead`로 끝나는지(`lead`는 구분자로 끝난다).
    fn before_ends_with(&self, ix: &Index, parent: u32, lead: &[u8], sc: &mut Scratch) -> bool {
        let body = &lead[..lead.len() - 1];
        let cut = memchr::memrchr(SEP, body).map_or(0, |i| i + 1);
        let last = &body[cut..];
        if ix.parent(parent) != NONE {
            // 보통 폴더의 이름에는 구분자가 없다: 마지막 조각은 부모 이름 안에서 맞아야 한다
            let mut name = std::mem::take(&mut sc.name);
            self.fold_name(ix.name(parent), &mut name);
            let ok = if cut > 0 { name == last } else { name.ends_with(last) };
            sc.name = name;
            if !ok || cut == 0 {
                return ok;
            }
        }
        // 앞 조각이 더 있거나 부모가 뿌리(이름이 경로)면 경로를 만들어 확인한다
        let mut path = std::mem::take(&mut sc.path);
        let mut folded = std::mem::take(&mut sc.name);
        ix.path_bytes(parent, &mut path);
        if path.last() != Some(&SEP) {
            path.push(SEP);
        }
        self.fold_name(&path, &mut folded);
        let ok = folded.ends_with(lead);
        sc.path = path;
        sc.name = folded;
        ok
    }

    /// 0: 이 항목에서 끝나는 맞음이 없다. 1: 이 폴더 아래만 맞는다. 2: 이 항목과 그 아래가 맞는다.
    fn direct(&self, ix: &Index, e: u32, nm: &[u8], sc: &mut Scratch) -> u8 {
        let parent = ix.parent(e);
        if parent == NONE {
            // 뿌리는 이름이 경로다
            if self.finder.find(nm).is_some() {
                return 2;
            }
            return (self.k > 0 && self.tail.is_empty() && nm.last() != Some(&SEP) && nm.ends_with(&self.term[..self.term.len() - 1])) as u8;
        }
        if self.k == 0 {
            return if self.finder.find(nm).is_some() { 2 } else { 0 };
        }
        if !self.tail.is_empty() {
            return if nm.starts_with(&self.tail) && self.before_ends_with(ix, parent, &self.lead, sc) { 2 } else { 0 };
        }
        if !ix.is_dir(e) {
            return 0;
        }
        let ok = if self.k == 1 { nm.ends_with(&self.prev) } else { nm == &self.prev[..] && self.before_ends_with(ix, parent, &self.lead2, sc) };
        ok as u8
    }

    /// 폴더 `d` 아래의 것들이 (d나 그 조상 때문에) 전부 맞는지.
    fn inherit(&self, ix: &Index, d: u32, sc: &mut Scratch) -> bool {
        let mut chain = std::mem::take(&mut sc.chain);
        chain.clear();
        let mut cur = d;
        let ans = loop {
            match self.state[cur as usize].load(Relaxed) {
                1 => break false,
                2 => break true,
                _ => {}
            }
            let mut own = std::mem::take(&mut sc.own);
            self.fold_name(ix.name(cur), &mut own);
            let hit = self.direct(ix, cur, &own, sc) != 0;
            sc.own = own;
            if hit {
                self.state[cur as usize].store(2, Relaxed);
                break true;
            }
            chain.push(cur);
            cur = ix.parent(cur);
            if cur == NONE {
                break false;
            }
        };
        for &c in &chain {
            self.state[c as usize].store(if ans { 2 } else { 1 }, Relaxed);
        }
        sc.chain = chain;
        ans
    }

    fn matches(&self, ix: &Index, e: u32, nm: &[u8], sc: &mut Scratch) -> bool {
        let parent = ix.parent(e);
        (parent != NONE && self.inherit(ix, parent, sc)) || self.direct(ix, e, nm, sc) == 2
    }
}

/// 구간 전체에서 한 번에 찾을 글.
struct Needle {
    finder: Finder<'static>,
    hay: Hay,
    /// 이름의 맨 앞에 붙어야 해서 앞에 `\0`을 붙였다(찾은 자리의 다음 바이트가 이름의 시작)
    lead_nul: bool,
}

impl Needle {
    /// 이 조건에 맞는 이름이라면 반드시 들어 있어야 하는 글.
    fn of(m: &M) -> Option<Needle> {
        match m {
            M::Sub { finder, hay } => Some(Needle { finder: (**finder).clone(), hay: *hay, lead_nul: false }),
            M::Typing(t) if !t.finder.needle().is_empty() => Some(Needle { finder: t.finder.clone(), hay: t.hay, lead_nul: false }),
            M::Wild { pat, hay } => {
                // 가장 긴 글자 그대로의 토막. 이름의 처음·끝에 붙는 토막은 구분자(\0)까지 붙여 더 좁힌다.
                let wild = |c: u8| c == b'*' || c == b'?';
                let mut best: Option<(Vec<u8>, bool)> = None;
                let mut i = 0;
                while i < pat.len() {
                    if wild(pat[i]) {
                        i += 1;
                        continue;
                    }
                    let j = i + pat[i..].iter().position(|&c| wild(c)).unwrap_or(pat.len() - i);
                    let mut lit = vec![];
                    if i == 0 {
                        lit.push(0);
                    }
                    lit.extend_from_slice(&pat[i..j]);
                    if j == pat.len() {
                        lit.push(0);
                    }
                    if best.as_ref().is_none_or(|(b, _)| lit.len() > b.len()) {
                        best = Some((lit, i == 0));
                    }
                    i = j;
                }
                best.map(|(lit, lead_nul)| Needle { finder: Finder::new(&lit).into_owned(), hay: *hay, lead_nul })
            }
            _ => None,
        }
    }

    fn len(&self) -> usize {
        self.finder.needle().len()
    }
}

enum Driver {
    /// 이 글이 든 이름만 본다
    One(Box<Needle>),
    /// 이 가운데 하나라도 든 이름만 본다(`a|b|c`)
    Many(Vec<Needle>),
}

/// 실행할 수 있게 다듬은 검색.
pub struct Plan {
    root: M,
    need_lower: bool,
    need_cho: bool,
    driver: Option<Driver>,
    pub warnings: Vec<String>,
}

/// 이름에서 찾을 글을 어느 모양의 이름에서 찾을지 정하고, 그 모양으로 접는다.
fn name_needle(text: &str, case: bool) -> (Hay, Vec<u8>) {
    if case {
        (Hay::Raw, text.as_bytes().to_vec())
    } else if is_chosung_query(text) {
        (Hay::Chosung, fold_vec(text.as_bytes(), Fold::Chosung))
    } else if !has_case(text) {
        (Hay::Raw, text.as_bytes().to_vec())
    } else {
        (Hay::Lower, fold_vec(text.as_bytes(), Fold::Lower))
    }
}

/// 조합 중인 글자로 끝나는 낱말이면 그 글자 앞까지(화면에서 칠할 부분)와 함께 돌려준다.
fn typing_term(text: &str, case: bool) -> Option<Typing> {
    if text.contains(['*', '?']) || (!case && is_chosung_query(text)) {
        return None;
    }
    Typing::new(text, case)
}

fn name_term(text: &str, case: bool, typing: bool) -> M {
    if let Some(t) = typing.then(|| typing_term(text, case)).flatten() {
        return M::Typing(Box::new(t));
    }
    let (hay, needle) = name_needle(text, case);
    if text.contains(['*', '?']) {
        M::Wild { pat: needle, hay }
    } else {
        M::Sub { finder: Box::new(Finder::new(&needle).into_owned()), hay }
    }
}

fn path_term(ix: &Index, text: &str, case: bool) -> M {
    let (hay, term) = if case || !has_case(text) { (Hay::Raw, text.as_bytes().to_vec()) } else { (Hay::Lower, fold_vec(text.as_bytes(), Fold::Lower)) };
    M::Path(Box::new(PathTerm::new(ix, hay, term)))
}

fn text_term(ix: &Index, text: &str, case: Option<bool>, path: Option<bool>, o: &Opts, warnings: &mut Vec<String>, typing: bool) -> M {
    let mut text: String = text.chars().filter(|&c| c != '\0').collect();
    if cfg!(windows) {
        text = text.replace('/', "\\");
    }
    if text.is_empty() {
        return M::True;
    }
    let case = case.unwrap_or(o.case);
    let has_sep = text.as_bytes().contains(&SEP);
    let as_path = path.unwrap_or(o.path || has_sep);
    // "경로 포함"을 켠 채 초성으로 찾으면 이름에서 찾는다(경로는 초성으로 접지 않는다)
    if !as_path || (!has_sep && path.is_none() && !case && is_chosung_query(&text)) {
        return name_term(&text, case, typing);
    }
    if !text.contains(['*', '?']) {
        return path_term(ix, &text, case);
    }
    // 사진\*.jpg → "사진\" 아래 + 이름이 *.jpg
    let cut = text.rfind(SEP as char).map_or(0, |i| i + 1);
    let (dir, name) = text.split_at(cut);
    if dir.contains(['*', '?']) {
        warnings.push("폴더 이름 부분에는 * 와 ? 를 쓸 수 없습니다".into());
        return M::False;
    }
    let mut v = vec![];
    if !dir.is_empty() {
        v.push(path_term(ix, dir, case));
    }
    if !name.is_empty() {
        v.push(name_term(name, case, false));
    }
    M::All(v)
}

/// 지금 치고 있는 낱말: 검색어의 마지막 낱말(`a|b`로 끝나면 그 마지막 것).
fn typing_node(parsed: &Parsed) -> Option<&Node> {
    match parsed.all.last()? {
        n @ Node::Text { .. } => Some(n),
        Node::Any(v) => v.last().filter(|n| matches!(n, Node::Text { .. })),
        _ => None,
    }
}

fn build(ix: &Index, n: &Node, o: &Opts, warnings: &mut Vec<String>, typing: Option<&Node>) -> M {
    match n {
        Node::Text { text, case, path } => text_term(ix, text, *case, *path, o, warnings, typing.is_some_and(|t| std::ptr::eq(t, n))),
        Node::Ext(list) => M::Ext { list: list.iter().map(|e| fold_vec(e.as_bytes(), Fold::Lower)).collect(), ascii: list.iter().all(|e| e.is_ascii()) },
        Node::Size(a, b) => M::Size(*a, *b),
        Node::Date(a, b) => M::Date(*a, *b),
        Node::File => M::Flags { mask: flag::DIR, want: 0 },
        Node::Dir => M::Flags { mask: flag::DIR, want: flag::DIR },
        Node::Trash => M::Flags { mask: flag::TRASH, want: flag::TRASH },
        Node::Not(n) => M::Not(Box::new(build(ix, n, o, warnings, typing))),
        Node::All(v) => M::All(v.iter().map(|n| build(ix, n, o, warnings, typing)).collect()),
        Node::Any(v) => M::Any(v.iter().map(|n| build(ix, n, o, warnings, typing)).collect()),
    }
}

/// 읽은 검색어와 창의 설정을 이 색인에서 돌릴 수 있는 모양으로 만든다.
pub fn compile(ix: &Index, parsed: &Parsed, o: &Opts) -> Plan {
    compile_typing(ix, parsed, o, false)
}

/// [`compile`]과 같되, `composing`이면 마지막 낱말의 끝 글자를 조합 중인 한글로 본다([`Typing`]).
pub fn compile_typing(ix: &Index, parsed: &Parsed, o: &Opts, composing: bool) -> Plan {
    let typing = if composing { typing_node(parsed) } else { None };
    let mut warnings = parsed.warnings.clone();
    // 값만 보면 되는 조건을 앞에 둔다(이름을 보기 전에 걸러진다)
    let mut all: Vec<M> = vec![M::Flags { mask: flag::HOLDER, want: 0 }];
    match o.scope {
        Scope::All => {}
        Scope::Files => all.push(M::Flags { mask: flag::DIR, want: 0 }),
        Scope::Dirs => all.push(M::Flags { mask: flag::DIR, want: flag::DIR }),
        Scope::Trash => all.push(M::Flags { mask: flag::TRASH, want: flag::TRASH }),
    }
    if !o.with_trash && o.scope != Scope::Trash {
        all.push(M::Flags { mask: flag::TRASH, want: 0 });
    }
    if o.kind != Kind::Any {
        all.push(M::Ext { list: o.kind.exts().iter().map(|e| e.as_bytes().to_vec()).collect(), ascii: true });
    }
    for n in &parsed.all {
        match build(ix, n, o, &mut warnings, typing) {
            M::All(v) => all.extend(v),
            M::True => {}
            m => all.push(m),
        }
    }
    // 먼저 거를 글: 꼭 들어 있어야 하는 것 가운데 가장 긴 것. 한 글자뿐이면 `a|b` 묶음이 더 낫다.
    let mut one: Option<Needle> = None;
    let mut many: Option<Vec<Needle>> = None;
    for m in &all {
        if let Some(n) = Needle::of(m) {
            if one.as_ref().is_none_or(|o| n.len() > o.len()) {
                one = Some(n);
            }
        } else if let M::Any(v) = m {
            let list: Option<Vec<Needle>> = v.iter().map(Needle::of).collect();
            let shortest = |l: &Vec<Needle>| l.iter().map(Needle::len).min().unwrap_or(0);
            if let Some(list) = list.filter(|l| !l.is_empty()) {
                if many.as_ref().is_none_or(|m| shortest(&list) > shortest(m)) {
                    many = Some(list);
                }
            }
        }
    }
    let driver = match (one, many) {
        (Some(o), Some(m)) if o.len() < 2 => Some(Driver::Many(m)),
        (Some(o), _) => Some(Driver::One(Box::new(o))),
        (None, m) => m.map(Driver::Many),
    };
    let root = M::All(all);
    let (mut need_lower, mut need_cho) = (false, false);
    root.visit(&mut |m| {
        let hay = match m {
            M::Sub { hay, .. } | M::Wild { hay, .. } => *hay,
            M::Typing(t) => t.hay,
            M::Path(p) => p.hay,
            M::Ext { ascii: false, .. } => Hay::Lower,
            _ => Hay::Raw,
        };
        need_lower |= hay == Hay::Lower;
        need_cho |= hay == Hay::Chosung;
    });
    Plan { root, need_lower, need_cho, driver, warnings }
}

/// 화면에서 맞은 곳을 칠할 때 쓸 글 조각.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    needle: Vec<u8>,
    hay: Hay,
    /// 폴더 경로 칸에서도 칠한다(경로에서 찾는 낱말)
    path: bool,
}

/// 검색어에서 칠할 글 조각들을 뽑는다(빼는 조건 `!글`과 확장자·크기 같은 조건은 칠하지 않는다).
pub fn marks(parsed: &Parsed, o: &Opts, composing: bool) -> Vec<Mark> {
    fn walk(n: &Node, o: &Opts, typing: Option<&Node>, out: &mut Vec<Mark>) {
        match n {
            Node::Text { text, case, path } => {
                let mut text: String = text.chars().filter(|&c| c != '\0').collect();
                if cfg!(windows) {
                    text = text.replace('/', "\\");
                }
                let case = case.unwrap_or(o.case);
                let has_sep = text.as_bytes().contains(&SEP);
                let as_path = path.unwrap_or(o.path || has_sep);
                let in_name = !as_path || (!has_sep && path.is_none() && !case && is_chosung_query(&text));
                if in_name && typing.is_some_and(|t| std::ptr::eq(t, n)) {
                    if let Some(t) = typing_term(&text, case) {
                        out.push(Mark { needle: t.head, hay: t.hay, path: false });
                        return;
                    }
                }
                // 경로로 찾는 낱말은 마지막 구분자 뒤만 칠한다(`폴더\`처럼 폴더만 가리키면 칠할 것이 없다).
                // 별표가 있으면 그 사이의 토막마다.
                let shown = if in_name { text.as_str() } else { text.rsplit(SEP as char).next().unwrap_or("") };
                for piece in shown.split(['*', '?']) {
                    let (hay, needle) = if in_name { name_needle(piece, case) } else if case || !has_case(piece) { (Hay::Raw, piece.as_bytes().to_vec()) } else { (Hay::Lower, fold_vec(piece.as_bytes(), Fold::Lower)) };
                    out.push(Mark { needle, hay, path: !in_name });
                }
            }
            Node::All(v) | Node::Any(v) => v.iter().for_each(|n| walk(n, o, typing, out)),
            _ => {}
        }
    }
    let typing = if composing { typing_node(parsed) } else { None };
    let mut out = vec![];
    for n in &parsed.all {
        walk(n, o, typing, &mut out);
    }
    out.retain(|m| !m.needle.is_empty());
    out
}

/// `text`(이름, 또는 `in_path`면 폴더 경로)에서 칠할 구간들: 바이트 위치, 앞에서부터, 겹치지 않게.
/// 접어도 길이가 같으므로 접은 글에서 찾은 자리가 곧 원래 글의 자리다.
pub fn mark_ranges(marks: &[Mark], text: &[u8], in_path: bool) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = vec![];
    let (mut lower, mut cho): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    for m in marks.iter().filter(|m| m.path || !in_path) {
        let hay: &[u8] = match m.hay {
            Hay::Raw => text,
            Hay::Lower => lower.get_or_insert_with(|| fold_vec(text, Fold::Lower)),
            Hay::Chosung => cho.get_or_insert_with(|| fold_vec(text, Fold::Chosung)),
        };
        out.extend(memchr::memmem::find_iter(hay, &m.needle).map(|at| (at, at + m.needle.len())));
    }
    out.sort_unstable();
    let mut merged: Vec<(usize, usize)> = vec![];
    for (a, b) in out {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    merged
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Found {
    /// 맞은 항목들(이름순)
    pub ids: Vec<u32>,
    pub files: u64,
    pub dirs: u64,
    /// 맞은 파일 크기의 합
    pub bytes: u64,
}

impl Found {
    pub(crate) fn push(&mut self, ix: &Index, e: u32) {
        self.ids.push(e);
        if ix.is_dir(e) {
            self.dirs += 1;
        } else {
            self.files += 1;
            self.bytes += ix.size(e);
        }
    }
}

/// `from..to` 가운데 `start[e] <= off`인 가장 큰 e. 가까운 곳부터 넓혀 가며 찾는다.
#[inline]
fn locate(start: &[u32], from: usize, to: usize, off: u32) -> usize {
    let mut lo = from;
    let mut step = 1;
    while lo + step < to && start[lo + step] <= off {
        lo += step;
        step *= 2;
    }
    let hi = (lo + step).min(to);
    lo + start[lo..hi].partition_point(|&s| s <= off) - 1
}

fn run_chunk(ix: &Index, plan: &Plan, a: u32, b: u32, sc: &mut Scratch) -> Found {
    let start = ix.starts();
    // 구간: 첫 이름 앞의 \0부터 마지막 이름 뒤의 \0까지(`\0이름\0이름\0`)
    let base = start[a as usize] as usize - 1;
    let raw = &ix.names()[base..start[b as usize] as usize];
    let mut lower = std::mem::take(&mut sc.lower);
    let mut cho = std::mem::take(&mut sc.cho);
    if plan.need_lower {
        lower.resize(raw.len(), 0);
        fold_into(raw, &mut lower[..raw.len()], Fold::Lower);
    }
    if plan.need_cho {
        cho.resize(raw.len(), 0);
        fold_into(raw, &mut cho[..raw.len()], Fold::Chosung);
    }
    let mut out = Found::default();
    let check = |e: usize, sc: &mut Scratch, out: &mut Found| {
        let (s, t) = (start[e] as usize - base, start[e + 1] as usize - 1 - base);
        let nm = Names { raw: &raw[s..t], lower: if plan.need_lower { &lower[s..t] } else { &[] }, cho: if plan.need_cho { &cho[s..t] } else { &[] } };
        if plan.root.eval(ix, e as u32, &nm, sc) {
            out.push(ix, e as u32);
        }
    };
    // 글이 든 이름들의 번호를 차례로 넘긴다(이름 하나에 여러 번 들어 있어도 한 번)
    let scan = |n: &Needle, hit: &mut dyn FnMut(usize)| {
        let hay: &[u8] = match n.hay {
            Hay::Raw => raw,
            Hay::Lower => &lower[..raw.len()],
            Hay::Chosung => &cho[..raw.len()],
        };
        let mut e = a as usize;
        let mut pos = 0;
        while let Some(off) = n.finder.find(&hay[pos..]) {
            e = locate(start, e, b as usize, (base + pos + off + n.lead_nul as usize) as u32);
            hit(e);
            e += 1;
            if e >= b as usize {
                break;
            }
            // 다음 이름 앞의 \0부터 다시
            pos = start[e] as usize - 1 - base;
        }
    };
    match &plan.driver {
        Some(Driver::One(n)) => scan(n, &mut |e| check(e, sc, &mut out)),
        Some(Driver::Many(list)) => {
            let mut hits: Vec<u32> = vec![];
            for n in list {
                scan(n, &mut |e| hits.push(e as u32));
            }
            hits.sort_unstable();
            hits.dedup();
            for e in hits {
                check(e as usize, sc, &mut out);
            }
        }
        None => {
            for e in a as usize..b as usize {
                check(e, sc, &mut out);
            }
        }
    }
    sc.lower = lower;
    sc.cho = cho;
    out
}

/// 색인 전체에서 찾는다. `stop`이 true가 되면 그만두고 None(더 새 검색이 들어왔을 때).
pub fn search(ix: &Index, plan: &Plan, stop: &(dyn Fn() -> bool + Sync)) -> Option<Found> {
    let parts: Vec<Option<Found>> = ix.chunks().par_iter().map_init(Scratch::default, |sc, &(a, b)| (!stop()).then(|| run_chunk(ix, plan, a, b, sc))).collect();
    let mut all = Found::default();
    all.ids.reserve(parts.iter().map(|p| p.as_ref().map_or(0, |p| p.ids.len())).sum());
    for p in parts {
        let p = p?;
        all.ids.extend_from_slice(&p.ids);
        all.files += p.files;
        all.dirs += p.dirs;
        all.bytes += p.bytes;
    }
    Some(all)
}

/// 검색어 한 줄을 바로 돌린다(명령줄·테스트용).
pub fn run(ix: &Index, query: &str, o: &Opts) -> (Found, Vec<String>) {
    let plan = compile(ix, &crate::query::parse(query, chrono::Local::now()), o);
    (search(ix, &plan, &|| false).unwrap_or_default(), plan.warnings)
}

/// 결과를 정렬한다. 값이 같으면 이름순이 남는다.
pub fn sort(ix: &Index, ids: &mut [u32], by: Sort) {
    fn by_key<K: Ord + Send>(ids: &mut [u32], desc: bool, key: impl Fn(u32) -> K + Sync) {
        if desc {
            ids.par_sort_unstable_by_key(|&i| (Reverse(key(i)), i));
        } else {
            ids.par_sort_unstable_by_key(|&i| (key(i), i));
        }
    }
    match by.key {
        SortKey::Name => {
            ids.par_sort_unstable();
            if by.desc {
                ids.reverse();
            }
        }
        SortKey::Size => by_key(ids, by.desc, |i| ix.size(i)),
        SortKey::Modified => by_key(ids, by.desc, |i| ix.mtime(i)),
        SortKey::Path => {
            let ranks = ix.ranks();
            by_key(ids, by.desc, |i| match ix.parent(i) {
                NONE => 0,
                p => ranks[p as usize] + 1,
            });
        }
        SortKey::Deleted => {
            // 지운 때는 표를 찾아봐야 해서 먼저 뽑아 둔다
            let mut keyed: Vec<(i64, u32)> = ids.par_iter().map(|&i| (ix.deleted(i), i)).collect();
            if by.desc {
                keyed.par_sort_unstable_by_key(|&(t, i)| (Reverse(t), i));
            } else {
                keyed.par_sort_unstable();
            }
            for (slot, (_, i)) in ids.iter_mut().zip(keyed) {
                *slot = i;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::flag::*;
    use crate::index::testutil::tiny;

    const S: char = std::path::MAIN_SEPARATOR;
    const NONE_FOUND: [u32; 0] = [];

    /// 작은 가짜 디스크. 번호는 여기 적힌 순서(실제 색인처럼 이름순일 필요는 없다).
    fn disk() -> Index {
        let root = format!("{S}data");
        let holder = format!("{S}data{S}문서");
        let items: Vec<(String, u32, u64, u8)> = vec![
            (root, NONE, 0, DIR | ROOT),                // 0
            ("문서".into(), 0, 0, DIR),                   // 1
            ("보고서 최종.hwp".into(), 1, 1 << 20, 0),     // 2
            ("보고서 초안.HWP".into(), 1, 2 << 20, 0),     // 3
            ("Report Final.PDF".into(), 1, 500, 0),     // 4
            ("사진".into(), 0, 0, DIR),                   // 5
            ("여름 휴가".into(), 5, 0, DIR),               // 6
            ("IMG_0001.JPG".into(), 6, 3 << 20, 0),     // 7
            ("img_0002.jpg".into(), 6, 4 << 20, 0),     // 8
            ("한글 문서.txt".into(), 1, 10, 0),            // 9
            ("학교 과제.txt".into(), 1, 20, HIDDEN),       // 10
            ("notes.TXT".into(), 0, 0, 0),              // 11
            (holder, NONE, 0, DIR | HOLDER | TRASH),    // 12
            ("지운 보고서.hwp".into(), 12, 77, TRASH),     // 13
            ("지운 폴더".into(), 12, 0, DIR | TRASH),      // 14
            ("속 파일.jpg".into(), 14, 5, TRASH),         // 15
            ("Ünïcödé Ärger.txt".into(), 0, 1, 0),      // 16
            ("report".into(), 5, 0, DIR),               // 17
            ("readme".into(), 17, 3, 0),                // 18
        ];
        let refs: Vec<(&str, u32, u64, u8)> = items.iter().map(|(n, p, s, f)| (n.as_str(), *p, *s, *f)).collect();
        tiny(&refs)
    }

    fn q(ix: &Index, query: &str) -> Vec<u32> {
        let (found, warnings) = run(ix, query, &Opts::default());
        assert!(warnings.is_empty(), "{query}: {warnings:?}");
        assert_eq!(found.ids.len() as u64, found.files + found.dirs);
        found.ids
    }

    fn with(ix: &Index, query: &str, f: impl FnOnce(&mut Opts)) -> Vec<u32> {
        let mut o = Opts::default();
        f(&mut o);
        run(ix, query, &o).0.ids
    }

    fn typing(ix: &Index, query: &str) -> Vec<u32> {
        let plan = compile_typing(ix, &crate::query::parse(query, chrono::Local::now()), &Opts::default(), true);
        search(ix, &plan, &|| false).unwrap().ids
    }

    #[test]
    fn hangul_being_typed() {
        let names = [
            "뿌리", "보고서.hwp", "복사본.txt", "본문.txt", "보관함", "달걀.jpg", "닭살.txt", "닭.png", "값싼 것.txt", "갑시다.txt", "Report 보고.txt", "볷.txt", "가방.txt", "REPORT보관.txt",
        ];
        let items: Vec<(&str, u32, u64, u8)> = names.iter().enumerate().map(|(i, n)| (*n, if i == 0 { NONE } else { 0 }, 1, if i == 0 { DIR | ROOT } else { 0 })).collect();
        let ix = tiny(&items);
        // 두벌식으로 "보고서"를 치는 동안: ㅂ → 보 → 복 → 보고 → 보곳 → 보고서. 보고서(1)는 한 번도 사라지지 않는다.
        assert_eq!(typing(&ix, "ㅂ"), [1, 2, 3, 4, 10, 11, 12, 13], "자모 하나는 초성 검색");
        assert_eq!(typing(&ix, "보"), [1, 2, 3, 4, 10, 11, 13], "받침이 붙을 수 있다");
        assert_eq!(typing(&ix, "복"), [1, 2, 4, 10, 11, 13], "복·볷, 또는 보 + ㄱ…");
        assert_eq!(typing(&ix, "보고"), [1, 10]);
        assert_eq!(typing(&ix, "보곳"), [1], "고 + ㅅ…");
        assert_eq!(typing(&ix, "보고서"), [1]);
        // 다 친 뒤(조합이 끝난 뒤)에는 글자 그대로
        assert_eq!(q(&ix, "보"), [1, 4, 10, 13]);
        assert_eq!(q(&ix, "복"), [2]);
        assert_eq!(q(&ix, "보곳"), NONE_FOUND);
        // 겹받침
        assert_eq!(typing(&ix, "달"), [5, 6, 7], "달 → 닭이 될 수 있다");
        assert_eq!(typing(&ix, "닭"), [5, 6, 7], "닭, 또는 달 + ㄱ…(달걀)");
        assert_eq!(typing(&ix, "값"), [8, 9], "값, 또는 갑 + ㅅ…(갑시다)");
        assert_eq!(typing(&ix, "닭ㅅ"), [6], "받침이 꽉 찬 글자 뒤의 자모는 다음 글자의 첫소리");
        assert_eq!(q(&ix, "닭ㅅ"), NONE_FOUND);
        // 치고 있는 것은 마지막 낱말뿐이다
        assert_eq!(typing(&ix, "report 복"), [10, 13]);
        assert_eq!(typing(&ix, "복 report"), NONE_FOUND);
        assert_eq!(typing(&ix, "report보"), [13], "앞부분은 대소문자를 가리지 않는다");
        assert_eq!(typing(&ix, "없는것|복"), [1, 2, 4, 10, 11, 13]);
        assert_eq!(typing(&ix, "!복"), [0, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13], "빼는 낱말은 글자 그대로");
        assert_eq!(typing(&ix, "*복*"), [2], "별표가 있으면 글자 그대로");
    }

    /// 조합 중인 글자 맞추기를 글자 단위로 풀어 쓴 것(자모 이름으로 직접 따진다).
    fn typed_naive(name: &str, text: &str) -> bool {
        const INITIALS: &str = "ㄱㄲㄴㄷㄸㄹㅁㅂㅃㅅㅆㅇㅈㅉㅊㅋㅌㅍㅎ";
        const FINALS: &str = "ㄱㄲㄳㄴㄵㄶㄷㄹㄺㄻㄼㄽㄾㄿㅀㅁㅂㅄㅅㅆㅇㅈㅊㅋㅌㅍㅎ";
        const DOUBLES: [(char, char, char); 11] = [
            ('ㄳ', 'ㄱ', 'ㅅ'), ('ㄵ', 'ㄴ', 'ㅈ'), ('ㄶ', 'ㄴ', 'ㅎ'), ('ㄺ', 'ㄹ', 'ㄱ'), ('ㄻ', 'ㄹ', 'ㅁ'), ('ㄼ', 'ㄹ', 'ㅂ'),
            ('ㄽ', 'ㄹ', 'ㅅ'), ('ㄾ', 'ㄹ', 'ㅌ'), ('ㄿ', 'ㄹ', 'ㅍ'), ('ㅀ', 'ㄹ', 'ㅎ'), ('ㅄ', 'ㅂ', 'ㅅ'),
        ];
        let syl = |c: char| ('가'..='힣').contains(&c);
        // (첫소리 자모, 가운뎃소리 번호, 받침 자모)
        let parts = |c: char| {
            let v = c as u32 - '가' as u32;
            (INITIALS.chars().nth((v / 588) as usize).unwrap(), v % 588 / 28, (v % 28).checked_sub(1).map(|f| FINALS.chars().nth(f as usize).unwrap()))
        };
        let name: Vec<char> = name.to_lowercase().chars().collect();
        let q: Vec<char> = text.to_lowercase().chars().collect();
        let (&last, head) = q.split_last().unwrap();
        (0..name.len()).any(|i| {
            if !name[i..].starts_with(head) {
                return false;
            }
            let rest = &name[i + head.len()..];
            let Some(&a) = rest.first().filter(|&&a| syl(a)) else { return false };
            let (ai, am, af) = parts(a);
            if !syl(last) {
                return ai == last;
            }
            let (li, lm, lf) = parts(last);
            if (ai, am) != (li, lm) {
                return false;
            }
            let Some(lf) = lf else { return true };
            // 받침이 그대로이거나, 그 받침으로 시작하는 겹받침으로 자랐다(ㄱ→ㄲ도 봐준다)
            if af == Some(lf) || af.is_some_and(|af| DOUBLES.iter().any(|d| d.0 == af && d.1 == lf) || (lf == 'ㄱ' && af == 'ㄲ')) {
                return true;
            }
            // 받침(겹받침이면 뒤쪽 것)이 다음 글자의 첫소리로 넘어갔다
            let (stay, moved) = DOUBLES.iter().find(|d| d.0 == lf).map_or((None, lf), |d| (Some(d.1), d.2));
            af == stay && rest.get(1).is_some_and(|&b| syl(b) && parts(b).0 == moved)
        })
    }

    #[test]
    fn typed_hangul_agrees_with_the_obvious_way() {
        let mut seed = 0x51ed_270b_u64;
        let mut rnd = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        // 첫소리 ㄱㅂㅅ × 가운뎃소리 ㅏㅗ × 받침 여러 가지 + 바이트 경계에 걸친 글자들(꿰 U+AFF0 … 뀀 U+B000)
        let mut letters: Vec<char> = vec!['a', 'B', 'ㅅ', 'ㄱ', '꿰', '뀀', '뀁', '꿱'];
        for initial in [0u32, 7, 9] {
            for medial in [0u32, 8] {
                for fin in [0u32, 1, 3, 4, 8, 9, 17, 18, 19, 21] {
                    letters.push(char::from_u32(0xAC00 + initial * 588 + medial * 28 + fin).unwrap());
                }
            }
        }
        let syllables: Vec<char> = letters.iter().copied().filter(|c| ('가'..='힣').contains(c)).collect();
        let word = |rnd: &mut dyn FnMut(usize) -> usize, len: usize| -> String { (0..len).map(|_| letters[rnd(letters.len())]).collect() };
        let names: Vec<String> = (0..4000)
            .map(|_| {
                let len = 1 + rnd(5);
                word(&mut rnd, len)
            })
            .collect();
        let mut items: Vec<(&str, u32, u64, u8)> = vec![("뿌리", NONE, 0, DIR | ROOT)];
        items.extend(names.iter().map(|n| (n.as_str(), 0, 1, 0)));
        let ix = tiny(&items);
        let mut hits = 0;
        for round in 0..1500 {
            // 음절로 끝나거나, 음절 + 첫소리 자모로 끝나는 검색어
            let len = rnd(3);
            let mut text = word(&mut rnd, len);
            text.push(syllables[rnd(syllables.len())]);
            if round % 5 == 0 {
                text.push(['ㅅ', 'ㄱ', 'ㅂ'][rnd(3)]);
            }
            let want: Vec<u32> = (1..ix.len() as u32).filter(|&e| typed_naive(&ix.name_str(e), &text)).collect();
            assert_eq!(typing(&ix, &format!("\"{text}\"")), want, "{text}");
            hits += want.len();
        }
        assert!(hits > 3000, "맞는 것이 충분히 나와야 견주는 뜻이 있다: {hits}");
    }

    #[test]
    fn marks_for_painting() {
        let o = Opts::default();
        let ranges = |query: &str, text: &str, in_path: bool, o: &Opts, composing: bool| {
            let m = marks(&crate::query::parse(query, chrono::Local::now()), o, composing);
            mark_ranges(&m, text.as_bytes(), in_path).iter().map(|&(a, b)| &text[a..b]).collect::<Vec<_>>().join("|")
        };
        assert_eq!(ranges("보고 2024", "2024 최종 보고서.hwp", false, &o, false), "2024|보고");
        assert_eq!(ranges("report", "My REPORT report.txt", false, &o, false), "REPORT|report");
        assert_eq!(ranges("ㅂㄱㅅ", "최종 보고서", false, &o, false), "보고서");
        assert_eq!(ranges("보고 고서", "보고서", false, &o, false), "보고서", "겹치면 하나로");
        assert_eq!(ranges("*.hwp 보?서", "보고서.hwp", false, &o, false), "보|서.hwp", "맞닿은 것도 하나로");
        assert_eq!(ranges("!보고 ext:hwp size:>1", "보고서.hwp", false, &o, false), "", "빼는 낱말과 조건은 칠하지 않는다");
        assert_eq!(ranges("a|b", "abc", false, &o, false), "ab");
        // 폴더 칸은 경로에서 찾는 낱말만
        assert_eq!(ranges("문서", "문서함", true, &o, false), "");
        let dir = format!("{S}data{S}문서{S}보고");
        assert_eq!(ranges(&format!("문서{S}보고"), &dir, true, &o, false), "보고", "경로 낱말은 끝 조각만");
        assert_eq!(ranges(&format!("문서{S}보고"), "보고서.hwp", false, &o, false), "보고");
        assert_eq!(ranges(&format!("\"{S}data{S}문서{S}\" 보고"), &dir, true, &o, false), "", "폴더만 가리키는 낱말은 칠하지 않는다");
        let in_path = Opts { path: true, ..o };
        assert_eq!(ranges("DATA", &dir, true, &in_path, false), "data");
        // 조합 중인 마지막 글자는 칠하지 않는다(아직 무엇이 될지 모른다)
        assert_eq!(ranges("최종 보곳", "최종 보고서", false, &o, true), "최종|보");
        assert_eq!(ranges("최종 보곳", "최종 보고서", false, &o, false), "최종");
    }

    #[test]
    fn names_words_and_case() {
        let ix = disk();
        assert_eq!(q(&ix, "").len(), 18, "빈 검색어는 전부(자리 표시 항목만 빼고)");
        assert_eq!(q(&ix, "보고서"), [2, 3, 13]);
        assert_eq!(q(&ix, "보고서 최종"), [2]);
        assert_eq!(q(&ix, "최종 보고서"), [2], "낱말 순서는 상관없다");
        assert_eq!(q(&ix, "\"보고서 최종\""), [2]);
        assert_eq!(q(&ix, "\"최종 보고서\""), NONE_FOUND, "따옴표 안은 그대로");
        assert_eq!(q(&ix, "report"), [4, 17], "대소문자 무시");
        assert_eq!(q(&ix, "REPORT final"), [4]);
        assert_eq!(q(&ix, "case:Report"), [4]);
        assert_eq!(q(&ix, "case:report"), [17]);
        assert_eq!(with(&ix, "IMG", |o| o.case = true), [7]);
        assert_eq!(q(&ix, "img"), [7, 8]);
        assert_eq!(q(&ix, "ünïcödé ärger"), [16]);
        assert_eq!(q(&ix, "ÜNÏCÖDÉ"), [16]);
        assert_eq!(q(&ix, "없는것"), NONE_FOUND);
        assert_eq!(q(&ix, "hwp|pdf"), [2, 3, 4, 13]);
        assert_eq!(q(&ix, "보고서 !초안 !지운"), [2]);
        assert_eq!(q(&ix, "!보고서 hwp|jpg"), [7, 8, 15]);
    }

    #[test]
    fn chosung() {
        let ix = disk();
        assert_eq!(q(&ix, "ㅎㄱ"), [6, 9, 10], "휴가·한글·학교");
        assert_eq!(q(&ix, "ㅎㄱ ㅁㅅ"), [9]);
        assert_eq!(q(&ix, "ㅂㄱㅅ"), [2, 3, 13]);
        assert_eq!(q(&ix, "ㅂㄱㅅ.hwp"), [13], "지운 보고서.hwp");
        assert_eq!(q(&ix, "ㅊㅈ.HWP"), [2]);
        assert_eq!(q(&ix, "ㅂㄱㅅ*.hwp"), [2, 3]);
        assert_eq!(q(&ix, "한ㄱ"), NONE_FOUND, "완성된 글자가 섞이면 글자 그대로");
        // 경로 포함을 켜도 초성은 이름에서
        assert_eq!(with(&ix, "ㅎㄱ", |o| o.path = true), [6, 9, 10]);
    }

    #[test]
    fn wildcards_match_the_whole_name() {
        let ix = disk();
        assert_eq!(q(&ix, "*.hwp"), [2, 3, 13]);
        assert_eq!(q(&ix, "보고서*"), [2, 3]);
        assert_eq!(q(&ix, "*보고서*"), [2, 3, 13]);
        assert_eq!(q(&ix, "img_000?.jpg"), [7, 8]);
        assert_eq!(q(&ix, "\"보고서 ??.hwp\""), [2, 3], "? 는 한글도 한 글자");
        assert_eq!(q(&ix, "\"보고서 ?.hwp\""), NONE_FOUND);
        assert_eq!(q(&ix, "*"), q(&ix, ""));
        assert_eq!(q(&ix, "r*e"), [18]);
        assert_eq!(q(&ix, "case:*.HWP"), [3]);
        assert!(wild_match(b"a*b*c", b"aXXbYYc") && wild_match(b"a*b*c", b"abc") && !wild_match(b"a*b*c", b"abcd"));
        assert!(wild_match(b"*", b"") && wild_match(b"", b"") && !wild_match(b"", b"a") && !wild_match(b"?", b""));
        assert!(wild_match("?".as_bytes(), "가".as_bytes()) && !wild_match("??".as_bytes(), "가".as_bytes()));
        assert!(wild_match("*나?".as_bytes(), "가나나다".as_bytes()));
    }

    #[test]
    fn filters_scope_and_kind() {
        let ix = disk();
        assert_eq!(q(&ix, "ext:hwp"), [2, 3, 13]);
        assert_eq!(q(&ix, "ext:JPG;txt"), [7, 8, 9, 10, 11, 15, 16]);
        assert_eq!(q(&ix, "보고서 !ext:hwp"), NONE_FOUND);
        assert_eq!(q(&ix, "size:>=2mb"), [3, 7, 8]);
        assert_eq!(q(&ix, "size:1..100 !ext:txt"), [13, 15, 18]);
        assert_eq!(q(&ix, "folder:"), [0, 1, 5, 6, 14, 17]);
        assert_eq!(q(&ix, "file: 보고서"), [2, 3, 13]);
        assert_eq!(q(&ix, "folder:report"), [17]);
        assert_eq!(q(&ix, "trash:"), [13, 14, 15]);
        assert_eq!(q(&ix, "!trash: 보고서"), [2, 3]);
        assert_eq!(with(&ix, "보고서", |o| o.with_trash = false), [2, 3]);
        assert_eq!(with(&ix, "", |o| o.scope = Scope::Trash), [13, 14, 15]);
        assert_eq!(with(&ix, "", |o| (o.scope, o.with_trash) = (Scope::Trash, false)), [13, 14, 15], "휴지통만 보기는 설정과 상관없이");
        assert_eq!(with(&ix, "보고서", |o| o.scope = Scope::Files), [2, 3, 13]);
        assert_eq!(with(&ix, "", |o| o.scope = Scope::Dirs), [0, 1, 5, 6, 14, 17]);
        assert_eq!(with(&ix, "", |o| o.kind = Kind::Image), [7, 8, 15]);
        assert_eq!(with(&ix, "", |o| o.kind = Kind::Doc), [2, 3, 4, 9, 10, 11, 13, 16]);
        assert_eq!(with(&ix, "보고서", |o| o.kind = Kind::Doc), [2, 3, 13]);
        // 날짜: tiny()는 수정한 때를 1_700_000_000 + 번호로 넣는다
        let plan = compile(&ix, &Parsed { all: vec![Node::Date(1_700_000_002, 1_700_000_005)], warnings: vec![] }, &Opts::default());
        assert_eq!(search(&ix, &plan, &|| false).unwrap().ids, [2, 3, 4]);
        let (found, warnings) = run(&ix, "size:모름 보고서", &Opts::default());
        assert_eq!((found.ids, warnings.len()), (vec![2, 3, 13], 1));
        let stats = run(&ix, "보고서", &Opts::default()).0;
        assert_eq!((stats.files, stats.dirs, stats.bytes), (3, 0, (3 << 20) + 77));
        assert_eq!(Kind::of_ext("jpg"), Kind::Image);
        assert_eq!(Kind::of_ext("hwp"), Kind::Doc);
        assert_eq!(Kind::of_ext("xyz"), Kind::Any);
    }

    #[test]
    fn paths() {
        let ix = disk();
        // 구분자로 끝나면 그 폴더 안의 것 전부(폴더 자신은 빼고)
        assert_eq!(q(&ix, &format!("사진{S}")), [6, 7, 8, 17, 18]);
        assert_eq!(q(&ix, &format!("문서{S}")), [2, 3, 4, 9, 10, 13, 14, 15], "휴지통 항목은 지우기 전 경로로 찾는다");
        assert_eq!(q(&ix, &format!("문서{S} !trash:")), [2, 3, 4, 9, 10]);
        assert_eq!(q(&ix, &format!("사진{S}여름")), [6, 7, 8]);
        assert_eq!(q(&ix, &format!("\"진{S}여름 휴가{S}img\"")), [7, 8]);
        assert_eq!(q(&ix, &format!("\"사진{S}여름 휴가{S}\"")), [7, 8]);
        assert_eq!(q(&ix, &format!("사진{S}휴가")), NONE_FOUND, "조각은 이름의 앞에서부터 맞아야 한다");
        assert_eq!(q(&ix, &format!("{S}data{S}사진{S}rep")), [17, 18]);
        assert_eq!(q(&ix, &format!("{S}DATA{S}사진{S}REP")), [17, 18]);
        assert_eq!(q(&ix, &format!("case:{S}DATA{S}사진")), NONE_FOUND);
        assert_eq!(q(&ix, &format!("data{S}")), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16, 17, 18]);
        assert_eq!(q(&ix, &format!("{S}data")).len(), 18);
        // 폴더 + 이름 조건
        assert_eq!(q(&ix, &format!("문서{S} hwp")), [2, 3, 13]);
        assert_eq!(q(&ix, &format!("문서{S}*.hwp")), [2, 3, 13]);
        assert_eq!(q(&ix, &format!("문서{S}보고서*")), [2, 3]);
        assert_eq!(q(&ix, &format!("\"지운 폴더{S}\"")), [15]);
        // 경로 포함: 이름이 아니라 경로 어디에든
        assert_eq!(q(&ix, "사진"), [5]);
        assert_eq!(with(&ix, "사진", |o| o.path = true), [5, 6, 7, 8, 17, 18]);
        assert_eq!(q(&ix, "path:사진 jpg"), [7, 8]);
        assert_eq!(with(&ix, "name:사진", |o| o.path = true), [5]);
        assert_eq!(with(&ix, "문서 !path:data", |o| o.path = true), NONE_FOUND);
        let (found, warnings) = run(&ix, &format!("사*{S}img"), &Opts::default());
        assert_eq!((found.ids.len(), warnings.len()), (0, 1));
    }

    #[test]
    fn sorting() {
        let ix = disk();
        let mut ids = q(&ix, "file:");
        sort(&ix, &mut ids, Sort { key: SortKey::Size, desc: true });
        assert_eq!(&ids[..5], [8, 7, 3, 2, 4]);
        sort(&ix, &mut ids, Sort { key: SortKey::Size, desc: false });
        assert_eq!(&ids[..4], [11, 16, 18, 15]);
        sort(&ix, &mut ids, Sort { key: SortKey::Modified, desc: true });
        assert_eq!(&ids[..3], [18, 16, 15]);
        sort(&ix, &mut ids, Sort { key: SortKey::Name, desc: true });
        assert_eq!(&ids[..2], [18, 16]);
        sort(&ix, &mut ids, Sort { key: SortKey::Name, desc: false });
        assert_eq!(&ids[..2], [2, 3]);
        // 위치순: 같은 폴더의 것들이 모인다
        let mut all = q(&ix, "");
        sort(&ix, &mut all, Sort { key: SortKey::Path, desc: false });
        let dirs: Vec<u32> = all.iter().map(|&i| ix.parent(i)).collect();
        let mut seen = vec![];
        for d in dirs {
            if seen.last() != Some(&d) {
                assert!(!seen.contains(&d), "{d}번 폴더의 항목이 흩어져 있다");
                seen.push(d);
            }
        }
        assert_eq!(seen[..3], [NONE, 0, 1]);
    }

    /// 느리지만 뻔한 방법: 항목마다 경로를 만들어 글자 그대로 견준다.
    mod naive {
        use super::*;

        pub fn name_has(ix: &Index, e: u32, needle: &str) -> bool {
            fold_vec(ix.name(e), Fold::Lower).windows(needle.len().max(1)).any(|w| w == fold_vec(needle.as_bytes(), Fold::Lower)) || needle.is_empty()
        }

        /// 글자 단위로 하나씩 맞춰 보는 와일드카드(되짚기).
        pub fn wild(pat: &[char], s: &[char]) -> bool {
            match pat.split_first() {
                None => s.is_empty(),
                Some(('*', rest)) => (0..=s.len()).any(|k| wild(rest, &s[k..])),
                Some(('?', rest)) => !s.is_empty() && wild(rest, &s[1..]),
                Some((c, rest)) => s.first() == Some(c) && wild(rest, &s[1..]),
            }
        }

        pub fn name_like(ix: &Index, e: u32, pat: &str) -> bool {
            let lower = |b: &[u8]| String::from_utf8(fold_vec(b, Fold::Lower)).unwrap().chars().collect::<Vec<char>>();
            wild(&lower(pat.as_bytes()), &lower(ix.name(e)))
        }

        pub fn ext_is(ix: &Index, e: u32, ext: &str) -> bool {
            let name = fold_vec(ix.name(e), Fold::Lower);
            !ix.is_dir(e) && name.iter().rposition(|&b| b == b'.').is_some_and(|dot| name[dot + 1..] == fold_vec(ext.as_bytes(), Fold::Lower))
        }

        pub fn path_has(ix: &Index, e: u32, needle: &str) -> bool {
            let mut p = vec![];
            ix.path_bytes(e, &mut p);
            let (p, n) = (fold_vec(&p, Fold::Lower), fold_vec(needle.as_bytes(), Fold::Lower));
            p.windows(n.len()).any(|w| w == n)
        }
    }

    /// 무작위 폴더 나무에서 빠른 방법과 뻔한 방법의 결과가 같은지.
    #[test]
    fn fast_search_agrees_with_the_obvious_one() {
        let mut seed = 0x2545F4914F6CDD1Du64;
        let mut rnd = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        // 글자 종류가 적어야 우연히 맞는 일이 많다
        let alphabet = ["a", "b", "A", "B", "ab", "1", ".", "가", "나", "Ä", "ä", " "];
        let sep = S.to_string();
        let mut items: Vec<(String, u32, u64, u8)> = vec![];
        // 뿌리: 구분자로 끝나는 것, 여러 조각으로 된 것, 휴지통 자리 표시
        items.push((sep.clone(), NONE, 0, DIR | ROOT));
        items.push((format!("{S}ab{S}Ba"), NONE, 0, DIR | ROOT));
        items.push((format!("{S}ab{S}Ba{S}가a"), NONE, 0, DIR | HOLDER | TRASH));
        let mut dirs: Vec<u32> = vec![0, 1, 2];
        for _ in 0..3000 {
            let parent = dirs[rnd(dirs.len())];
            let name: String = (0..1 + rnd(4)).map(|_| alphabet[rnd(alphabet.len())]).collect();
            let name = if name.trim().is_empty() { "x".to_string() } else { name };
            let is_dir = rnd(4) == 0;
            let trash = items[parent as usize].3 & TRASH;
            let id = items.len() as u32;
            items.push((name, parent, rnd(1000) as u64, trash | if is_dir { DIR } else { 0 }));
            if is_dir {
                dirs.push(id);
            }
        }
        let refs: Vec<(&str, u32, u64, u8)> = items.iter().map(|(n, p, s, f)| (n.as_str(), *p, *s, *f)).collect();
        let ix = tiny(&refs);
        let shown = |e: u32| ix.flags(e) & HOLDER == 0;
        let all: Vec<u32> = (0..ix.len() as u32).collect();

        let pieces = |n: usize, rnd: &mut dyn FnMut(usize) -> usize| -> String { (0..n).map(|_| alphabet[rnd(alphabet.len() - 1)]).collect::<String>() };
        for round in 0..600 {
            // 이름 낱말 1~2개
            let (a, b) = (pieces(1 + rnd(2), &mut rnd), pieces(1 + rnd(2), &mut rnd));
            let want: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && naive::name_has(&ix, e, &a) && naive::name_has(&ix, e, &b)).collect();
            assert_eq!(run(&ix, &format!("\"{a}\" \"{b}\""), &Opts::default()).0.ids, want, "{round}: [{a}] [{b}]");

            // 둘 중 하나, 셋 중 하나
            let c = pieces(1 + rnd(2), &mut rnd);
            let want: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && (naive::name_has(&ix, e, &a) || naive::name_has(&ix, e, &b) || naive::name_has(&ix, e, &c))).collect();
            assert_eq!(run(&ix, &format!("\"{a}\"|\"{b}\"|\"{c}\""), &Opts::default()).0.ids, want, "{round}: [{a}]|[{b}]|[{c}]");
            let want: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && (naive::name_has(&ix, e, &a) || naive::name_has(&ix, e, &b)) && naive::name_has(&ix, e, &c)).collect();
            assert_eq!(run(&ix, &format!("\"{a}\"|\"{b}\" \"{c}\""), &Opts::default()).0.ids, want, "{round}: ([{a}]|[{b}]) [{c}]");

            // 와일드카드: 토막 사이사이, 앞뒤에 * 나 ?
            let mut pat = String::new();
            for k in 0..1 + rnd(3) {
                if k > 0 || rnd(2) == 0 {
                    pat.push(['*', '?', '*'][rnd(3)]);
                }
                pat.push_str(&pieces(rnd(3), &mut rnd));
            }
            if rnd(2) == 0 {
                pat.push(['*', '?'][rnd(2)]);
            }
            if pat.contains(['*', '?']) {
                let want: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && naive::name_like(&ix, e, &pat)).collect();
                assert_eq!(run(&ix, &format!("\"{pat}\""), &Opts::default()).0.ids, want, "{round}: 와일드카드 [{pat}]");
                let want: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && (naive::name_like(&ix, e, &pat) || naive::name_has(&ix, e, &a))).collect();
                assert_eq!(run(&ix, &format!("\"{pat}\"|\"{a}\""), &Opts::default()).0.ids, want, "{round}: 와일드카드 [{pat}] | [{a}]");
            }

            // 확장자
            let ext = ["a", "B", "ab", "1", "가", "ä", "Ä"][rnd(7)];
            let want: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && naive::ext_is(&ix, e, ext)).collect();
            assert_eq!(run(&ix, &format!("ext:{ext}"), &Opts::default()).0.ids, want, "{round}: 확장자 [{ext}]");

            // 경로 낱말: 조각 1~3개, 가끔 앞뒤에 구분자
            let k = 1 + rnd(3);
            let mut t: String = (0..k).map(|_| pieces(rnd(3), &mut rnd)).collect::<Vec<_>>().join(&sep);
            if rnd(4) == 0 {
                t.insert_str(0, &sep);
            }
            if rnd(4) == 0 {
                t.push_str(&sep);
            }
            if t.is_empty() {
                continue;
            }
            let want: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && naive::path_has(&ix, e, &t)).collect();
            let got = run(&ix, &format!("path:\"{t}\""), &Opts::default()).0.ids;
            assert_eq!(got, want, "{round}: 경로 [{t}]");
            // 이름 낱말과 함께(가장 긴 낱말로 먼저 거른 뒤 경로를 본다)
            let want2: Vec<u32> = want.iter().copied().filter(|&e| naive::name_has(&ix, e, &a)).collect();
            assert_eq!(run(&ix, &format!("path:\"{t}\" \"{a}\""), &Opts::default()).0.ids, want2, "{round}: 경로 [{t}] + [{a}]");
            // 부정
            let want3: Vec<u32> = all.iter().copied().filter(|&e| shown(e) && !naive::path_has(&ix, e, &t) && naive::name_has(&ix, e, &a)).collect();
            assert_eq!(run(&ix, &format!("!path:\"{t}\" \"{a}\""), &Opts::default()).0.ids, want3, "{round}: 경로 아님 [{t}] + [{a}]");
        }
    }

    #[test]
    fn stopping_gives_nothing() {
        let ix = disk();
        let plan = compile(&ix, &crate::query::parse("보고서", chrono::Local::now()), &Opts::default());
        assert!(search(&ix, &plan, &|| true).is_none());
        assert!(search(&Index::empty(), &plan, &|| false).unwrap().ids.is_empty());
    }
}
