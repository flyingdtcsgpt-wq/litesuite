//! 글자 접기: 대소문자를 무시하고(그리고 초성으로) 찾기 위해 이름을 한 가지 모양으로 바꾼다.
//!
//! **바이트 길이를 바꾸지 않는다.** 그래서 접은 글에서 찾은 위치가 그대로 원래 글의 위치이고,
//! 이름 수백만 개를 이어 붙인 덩어리를 통째로 접어 한 번에 훑을 수 있다.
//! 소문자로 바꾸면 길이가 달라지는 글자(İ, ẞ, K 등 몇 개)는 그대로 둔다.

use std::cmp::Ordering;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    /// 소문자로
    Lower,
    /// 소문자로 + 한글 음절은 첫소리 자모로(한 → ㅎ)
    Chosung,
}

/// 첫소리 19개에 해당하는 호환 자모(ㄱ ㄲ ㄴ ㄷ ㄸ ㄹ ㅁ ㅂ ㅃ ㅅ ㅆ ㅇ ㅈ ㅉ ㅊ ㅋ ㅌ ㅍ ㅎ).
const CHOSUNG: [char; 19] = ['ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ'];

#[inline(always)]
fn lower_ascii(b: u8) -> u8 {
    b | ((b.wrapping_sub(b'A') < 26) as u8) << 5
}

/// 2바이트 글자(U+0080~U+07FF: 라틴 보충·그리스·키릴 등)의 소문자 표. 길이가 달라지면 자기 자신.
fn low2() -> &'static [u16; 0x800] {
    static T: OnceLock<Box<[u16; 0x800]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0u16; 0x800]);
        for cp in 0x80..0x800u32 {
            let c = char::from_u32(cp).unwrap();
            t[cp as usize] = same_len_lower(c).map(|l| l as u32 as u16).unwrap_or(cp as u16);
        }
        t
    })
}

/// 소문자가 한 글자이고 UTF-8 길이가 같을 때만.
fn same_len_lower(c: char) -> Option<char> {
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        (Some(l), None) if l != c && l.len_utf8() == c.len_utf8() => Some(l),
        _ => None,
    }
}

/// 바꿀 것이 있을 수 있는 글자의 첫 바이트인지: 2바이트 글자(C2~DF), 3바이트 가운데 E0~E2·EA·EF로
/// 시작하는 것, 4바이트 글자(F0~F4). 한중일 글자와 한글 음절(대소문자 없음)은 여기 들지 않는다.
/// 초성 접기에서는 한글 음절(EA~ED)도 바꿀 것이다.
#[inline(always)]
fn maybe_cased(b: u8, chosung: bool) -> bool {
    (b.wrapping_sub(0xC2) <= 0x20) | (b == 0xEA) | (b.wrapping_sub(0xEF) <= 5) | (chosung & (b.wrapping_sub(0xEA) <= 3))
}

/// `at`에서 시작하는 (ASCII가 아닌) 글자 하나를 접어 `dst`의 같은 자리에 쓴다. 올바르지 않으면 그대로 둔다.
#[inline]
fn fold_wide(src: &[u8], dst: &mut [u8], at: usize, mode: Fold) {
    let b = src[at];
    let len = match b {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return,
    };
    if at + len > src.len() || src[at + 1..at + len].iter().any(|&c| c & 0xC0 != 0x80) {
        return;
    }
    let lower = match len {
        2 => {
            let l = low2()[((b as usize & 0x1F) << 6) | (src[at + 1] as usize & 0x3F)];
            dst[at] = 0xC0 | (l >> 6) as u8;
            dst[at + 1] = 0x80 | (l & 0x3F) as u8;
            return;
        }
        3 => {
            let b1 = src[at + 1];
            // U+A800~U+AFFF(가~꿿 포함)에는 소문자 짝이 없다. 한글에서 가장 흔한 경우라 먼저 거른다.
            if b == 0xEA && b1 >= 0xA0 && mode == Fold::Lower {
                return;
            }
            let cp = ((b as u32 & 0x0F) << 12) | ((b1 as u32 & 0x3F) << 6) | (src[at + 2] as u32 & 0x3F);
            if (0xAC00..=0xD7A3).contains(&cp) {
                if mode == Fold::Chosung {
                    CHOSUNG[((cp - 0xAC00) / 588) as usize].encode_utf8(&mut dst[at..at + 3]);
                }
                return;
            }
            // 길이를 부풀려 적은(잘못된) 글자는 건드리지 않는다
            char::from_u32(cp).filter(|c| c.len_utf8() == 3).and_then(same_len_lower)
        }
        _ => {
            let cp = ((b as u32 & 0x07) << 18) | ((src[at + 1] as u32 & 0x3F) << 12) | ((src[at + 2] as u32 & 0x3F) << 6) | (src[at + 3] as u32 & 0x3F);
            char::from_u32(cp).filter(|c| c.len_utf8() == 4).and_then(same_len_lower)
        }
    };
    if let Some(l) = lower {
        l.encode_utf8(&mut dst[at..at + len]);
    }
}

/// `src`를 접어 `dst`에 쓴다(길이가 같아야 한다). 올바르지 않은 UTF-8 바이트는 그대로 옮긴다.
pub fn fold_into(src: &[u8], dst: &mut [u8], mode: Fold) {
    assert_eq!(src.len(), dst.len());
    // 1) 영문 대문자만 소문자로, 나머지 바이트는 그대로: 분기가 없어 컴파일러가 SIMD로 바꾼다
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = lower_ascii(s);
    }
    // 2) ASCII가 아닌 글자 가운데 바꿀 것이 있을 만한 곳만 찾아 고친다(한글·한자뿐이면 거의 건너뛴다)
    let chosung = mode == Fold::Chosung;
    let n = src.len();
    let mut i = 0;
    while i + 16 <= n {
        let block: &[u8; 16] = src[i..i + 16].try_into().unwrap();
        if block.iter().fold(false, |any, &b| any | maybe_cased(b, chosung)) {
            for at in i..i + 16 {
                if maybe_cased(src[at], chosung) {
                    fold_wide(src, dst, at, mode);
                }
            }
        }
        i += 16;
    }
    for at in i..n {
        if maybe_cased(src[at], chosung) {
            fold_wide(src, dst, at, mode);
        }
    }
}

pub fn fold_vec(src: &[u8], mode: Fold) -> Vec<u8> {
    let mut out = vec![0u8; src.len()];
    fold_into(src, &mut out, mode);
    out
}

/// 대소문자가 있는 글자가 하나라도 있는지. 없으면(숫자·한글·기호뿐이면) 접지 않고 찾아도 결과가 같다.
pub fn has_case(s: &str) -> bool {
    s.chars().any(|c| !c.to_lowercase().eq([c]) || !c.to_uppercase().eq([c]))
}

fn is_syllable(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

/// 첫소리 자모(ㄱ ㄲ ㄴ …)면 그 번호(0~18).
pub fn chosung_index(c: char) -> Option<u32> {
    CHOSUNG.iter().position(|&x| x == c).map(|i| i as u32)
}

/// 초성 검색으로 볼 검색어인지: 첫소리 자모가 하나 이상 있고 완성된 한글 음절은 없다(예: `ㅎㄱ`, `ㅂㄱㅅ.hwp`).
pub fn is_chosung_query(s: &str) -> bool {
    s.chars().any(|c| CHOSUNG.contains(&c)) && !s.chars().any(is_syllable)
}

/// 숫자 덩어리를 수로 견주는 순서("그림2" < "그림10"). 접은 이름끼리 견준다.
pub fn natural_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (x, y) = (a[i], b[j]);
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let (si, sj) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let trim = |s: &[u8]| s.iter().position(|&c| c != b'0').unwrap_or(s.len());
            let (ra, rb) = (&a[si + trim(&a[si..i])..i], &b[sj + trim(&b[sj..j])..j]);
            let ord = ra.len().cmp(&rb.len()).then_with(|| ra.cmp(rb));
            if ord != Ordering::Equal {
                return ord;
            }
        } else if x != y {
            return x.cmp(&y);
        } else {
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lower(s: &str) -> String {
        String::from_utf8(fold_vec(s.as_bytes(), Fold::Lower)).unwrap()
    }

    fn cho(s: &str) -> String {
        String::from_utf8(fold_vec(s.as_bytes(), Fold::Chosung)).unwrap()
    }

    #[test]
    fn folding_lowers_letters_and_keeps_length() {
        assert_eq!(lower("Hello WORLD.TXT"), "hello world.txt");
        assert_eq!(lower("보고서 최종 Final(2).HWP"), "보고서 최종 final(2).hwp");
        assert_eq!(lower("ÀÉÎÕÜ Ñandú ΑΒΓ ДОМ"), "àéîõü ñandú αβγ дом");
        assert_eq!(lower("ＡＢＣ Ⅻ Ａ"), "ａｂｃ ⅻ ａ");
        // 길이가 달라지는 글자는 그대로
        for s in ["İstanbul", "STRAẞE", "K"] {
            assert_eq!(lower(s).len(), s.len());
        }
        assert_eq!(lower("İ"), "İ");
        // 긴 글(블록 경계)도 std와 같은 결과
        let long: String = (0..2000).map(|i| ["A", "b", "가", "É", "Ж", "𝒜", "_", "9", "Ω", "ａ"][i * 7 % 10]).collect();
        let want: String = long.chars().map(|c| same_len_lower(c).unwrap_or(c)).collect();
        assert_eq!(lower(&long), want);
        assert_eq!(lower(&long).len(), long.len());
    }

    #[test]
    fn every_char_folds_like_the_standard_library() {
        // 표·빠른 길(한글·한자 건너뛰기)이 std의 소문자 규칙과 어긋나지 않는지 모든 글자로 확인
        let mut buf = [0u8; 4];
        let mut out = [0u8; 4];
        for cp in 0..=0x10FFFFu32 {
            let Some(c) = char::from_u32(cp) else { continue };
            let s = c.encode_utf8(&mut buf).as_bytes();
            let o = &mut out[..s.len()];
            fold_into(s, o, Fold::Lower);
            let want = same_len_lower(c).unwrap_or(c);
            assert_eq!(std::str::from_utf8(o).unwrap().chars().next(), Some(want), "U+{cp:04X}");
        }
    }

    /// 앞에서부터 한 글자씩 보는 뻔한 방법.
    fn plain(src: &[u8], mode: Fold) -> Vec<u8> {
        let mut out = vec![];
        let mut i = 0;
        while i < src.len() {
            let b = src[i];
            let len = match b {
                0..=0x7F => 1,
                0xC2..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF4 => 4,
                _ => 0,
            };
            let c = (len > 0 && i + len <= src.len()).then(|| std::str::from_utf8(&src[i..i + len]).ok()).flatten().and_then(|s| s.chars().next());
            match c {
                Some(c) => {
                    let mapped = if mode == Fold::Chosung && is_syllable(c) { CHOSUNG[((c as u32 - 0xAC00) / 588) as usize] } else { same_len_lower(c).unwrap_or(c) };
                    out.extend_from_slice(mapped.encode_utf8(&mut [0; 4]).as_bytes());
                    i += len;
                }
                None => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        out
    }

    #[test]
    fn random_bytes_fold_like_the_plain_way() {
        let mut seed = 0x1234_5678_9ABC_DEF1u64;
        let mut rnd = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let chars = ["A", "z", "0", "É", "é", "Ж", "가", "꿿", "나", "힣", "Ａ", "Ꙁ", "Ꭰ", "ẞ", "İ", "𐐀", "𝒜", "漢", "ㄱ", "\u{E000}", " ", "."];
        let junk: [&[u8]; 8] = [&[0xFF], &[0xC3], &[0xE3, 0x81], &[0xED, 0xA0, 0x80], &[0xF0, 0x9F], &[0x80], &[0xE0, 0x81, 0x81], &[0xEA]];
        for _ in 0..3000 {
            let mut s = vec![];
            for _ in 0..rnd(40) {
                if rnd(8) == 0 {
                    s.extend_from_slice(junk[rnd(junk.len())]);
                } else {
                    s.extend_from_slice(chars[rnd(chars.len())].as_bytes());
                }
            }
            for mode in [Fold::Lower, Fold::Chosung] {
                assert_eq!(fold_vec(&s, mode), plain(&s, mode), "{s:02X?}");
            }
        }
    }

    #[test]
    fn broken_bytes_pass_through() {
        let src = [b'A', 0xFF, 0xC3, b'B', 0xE3, 0x81, 0xED, 0xA0, 0x80, 0xF0, 0x9F, b'Z', 0x80, 0xC3];
        let out = fold_vec(&src, Fold::Lower);
        assert_eq!(out, [b'a', 0xFF, 0xC3, b'b', 0xE3, 0x81, 0xED, 0xA0, 0x80, 0xF0, 0x9F, b'z', 0x80, 0xC3]);
        // 길이를 부풀려 적은 'A'(E0 81 81, F0 80 81 81)도 바이트 그대로
        for bad in [&[0xE0u8, 0x81, 0x81][..], &[0xF0, 0x80, 0x81, 0x81], &[0xE0, 0x83, 0x80]] {
            assert_eq!(fold_vec(bad, Fold::Lower), bad);
            assert_eq!(fold_vec(bad, Fold::Chosung), bad);
        }
    }

    #[test]
    fn chosung_folding() {
        assert_eq!(cho("한글 문서.HWP"), "ㅎㄱ ㅁㅅ.hwp");
        assert_eq!(cho("까치와 뻐꾸기"), "ㄲㅊㅇ ㅃㄲㄱ");
        assert_eq!(cho("가힣"), "ㄱㅎ");
        assert_eq!(cho("ㅎㄱ abc"), "ㅎㄱ abc");
        assert_eq!(cho("한글").len(), "한글".len());
        assert!(is_chosung_query("ㅎㄱ"));
        assert!(is_chosung_query("ㅂㄱㅅ.hwp"));
        assert!(!is_chosung_query("한ㄱ"));
        assert!(!is_chosung_query("abc"));
        assert!(!is_chosung_query("ㅏㅑ"));
    }

    #[test]
    fn case_detection() {
        assert!(has_case("a"));
        assert!(has_case("보고서 Final"));
        assert!(has_case("ß"));
        assert!(!has_case("보고서 2024-05 (최종)"));
        assert!(!has_case("ㅎㄱ_123.~"));
    }

    #[test]
    fn natural_order() {
        let mut v: Vec<&str> = vec!["그림10.png", "그림2.png", "a", "A1", "a01", "a1b", "", "그림2", "10", "9", "010"];
        v.sort_by(|a, b| natural_cmp(a.as_bytes(), b.as_bytes()).then_with(|| a.cmp(b)));
        assert_eq!(v, ["", "9", "010", "10", "A1", "a", "a01", "a1b", "그림2", "그림2.png", "그림10.png"]);
    }
}
