//! 메모 속 계산기.
//!
//! `12,000원 * 3 + 2500 =`처럼 `=`로 끝나는 줄을 계산해 준다. 메모에 흔히 쓰는 표기를 그대로 읽는다:
//! 쉼표로 끊은 수, `×`·`÷`, 퍼센트(`20000 - 15%`는 15%를 뺀 값), `3억 5천만` 같은 우리말 단위, `원`·`₩`.

use std::fmt::Write;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Op(char),
    LParen,
    RParen,
    Comma,
    Percent,
    Bang,
}

fn unit_of(c: char) -> Option<f64> {
    Some(match c {
        '십' => 1e1,
        '백' => 1e2,
        '천' => 1e3,
        '만' => 1e4,
        '억' => 1e8,
        '조' => 1e12,
        _ => return None,
    })
}

/// 수 하나를 읽는다: `1,234.5`, `.5`, `2e3`, 그리고 바로 붙은 우리말 단위(`5천만`, `1.5억`).
fn number(chars: &[char], at: &mut usize) -> Option<f64> {
    let start = *at;
    let mut text = String::new();
    let mut seen_dot = false;
    while let Some(&c) = chars.get(*at) {
        match c {
            '0'..='9' => text.push(c),
            // 쉼표는 양옆이 숫자일 때만 자릿수 구분으로 본다(함수 인자 구분과 헷갈리지 않게 뒤에 세 자리가 와야 한다)
            ',' if !seen_dot && !text.is_empty() && (1..=3).all(|k| chars.get(*at + k).is_some_and(char::is_ascii_digit)) && !chars.get(*at + 4).is_some_and(char::is_ascii_digit) => {}
            '.' if !seen_dot && chars.get(*at + 1).is_some_and(char::is_ascii_digit) => {
                seen_dot = true;
                text.push(c);
            }
            'e' | 'E' if !text.is_empty() => {
                // 지수: e 뒤에 (부호와) 숫자가 와야 한다. 아니면 상수 e나 다른 이름이다
                let sign = matches!(chars.get(*at + 1), Some('+' | '-')) as usize;
                if !chars.get(*at + 1 + sign).is_some_and(char::is_ascii_digit) {
                    break;
                }
                text.push('e');
                if sign == 1 {
                    text.push(chars[*at + 1]);
                }
                *at += 1 + sign;
                while let Some(d) = chars.get(*at).filter(|d| d.is_ascii_digit()) {
                    text.push(*d);
                    *at += 1;
                }
                break;
            }
            _ => break,
        }
        *at += 1;
    }
    if text.is_empty() {
        *at = start;
        return None;
    }
    let mut value: f64 = text.parse().ok()?;
    // 바로 붙은 단위는 곱한다: 5천만 = 5 × 1000 × 10000
    while let Some(u) = chars.get(*at).copied().and_then(unit_of) {
        value *= u;
        *at += 1;
    }
    Some(value)
}

fn tokenize(src: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = vec![];
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if c.is_whitespace() || matches!(c, '₩' | '$' | '원') {
            at += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && chars.get(at + 1).is_some_and(char::is_ascii_digit)) {
            let mut value = number(&chars, &mut at)?;
            // "3억 5천만 2천"처럼 띄어 쓴 단위 수는 더한다(앞의 수가 단위로 끝났고, 뒤의 수가 더 작은 단위일 때만)
            let ended_with_unit = chars.get(at.wrapping_sub(1)).copied().and_then(unit_of).is_some();
            if ended_with_unit {
                loop {
                    let mut next = at;
                    while chars.get(next).is_some_and(|c| *c == ' ') {
                        next += 1;
                    }
                    let begin = next;
                    let Some(more) = chars.get(next).filter(|c| c.is_ascii_digit()).and_then(|_| number(&chars, &mut next)) else { break };
                    let has_unit = chars.get(next.wrapping_sub(1)).copied().and_then(unit_of).is_some();
                    if next == begin || more >= value || !(has_unit || more < 1e4) {
                        break;
                    }
                    value += more;
                    at = next;
                }
            }
            out.push(Tok::Num(value));
            continue;
        }
        at += 1;
        out.push(match c {
            '+' => Tok::Op('+'),
            '-' | '−' | '–' => Tok::Op('-'),
            '*' | '×' | '·' | '✕' => Tok::Op('*'),
            'x' | 'X' if matches!(out.last(), Some(Tok::Num(_) | Tok::RParen)) && chars.get(at).is_some_and(|n| n.is_ascii_digit() || *n == ' ' || *n == '(') => Tok::Op('*'),
            '/' | '÷' => Tok::Op('/'),
            '^' => Tok::Op('^'),
            '(' => Tok::LParen,
            ')' => Tok::RParen,
            ',' => Tok::Comma,
            '%' => Tok::Percent,
            '!' => Tok::Bang,
            'π' => Tok::Ident("pi".into()),
            '√' => Tok::Ident("sqrt".into()),
            c if c.is_alphabetic() => {
                let mut name = c.to_string();
                while let Some(n) = chars.get(at).filter(|n| n.is_alphanumeric()) {
                    name.push(*n);
                    at += 1;
                }
                Tok::Ident(name.to_lowercase())
            }
            _ => return None,
        });
    }
    Some(out)
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
}

/// 값과, 그 값이 `15%`처럼 퍼센트로 적혔는지.
#[derive(Clone, Copy)]
struct Val {
    v: f64,
    percent: bool,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == Some(t) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    // 더하기·빼기: 오른쪽이 퍼센트면 왼쪽 값의 몇 퍼센트로 본다(20000 - 15% = 17000)
    fn sum(&mut self) -> Option<Val> {
        let mut left = self.product()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Op(c @ ('+' | '-'))) => *c,
                _ => return Some(left),
            };
            self.at += 1;
            let right = self.product()?;
            let amount = if right.percent && !left.percent { left.v * right.v } else { right.v };
            left = Val { v: if op == '+' { left.v + amount } else { left.v - amount }, percent: left.percent && right.percent };
        }
    }

    fn product(&mut self) -> Option<Val> {
        let mut left = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Op(c @ ('*' | '/'))) => *c,
                // 괄호가 바로 이어지면 곱하기: 2(3+4), (1+2)(3+4)
                Some(Tok::LParen) if matches!(self.toks.get(self.at.wrapping_sub(1)), Some(Tok::Num(_) | Tok::RParen | Tok::Percent | Tok::Bang)) => '(',
                Some(Tok::Ident(name)) if name == "mod" => 'm',
                _ => return Some(left),
            };
            if op != '(' {
                self.at += 1;
            }
            let right = self.unary()?;
            let v = match op {
                '/' => left.v / right.v,
                'm' => left.v.rem_euclid(right.v),
                _ => left.v * right.v,
            };
            left = Val { v, percent: false };
        }
    }

    fn unary(&mut self) -> Option<Val> {
        if self.eat(&Tok::Op('-')) {
            let v = self.unary()?;
            return Some(Val { v: -v.v, ..v });
        }
        if self.eat(&Tok::Op('+')) {
            return self.unary();
        }
        self.power()
    }

    fn power(&mut self) -> Option<Val> {
        let base = self.postfix()?;
        if self.eat(&Tok::Op('^')) {
            // 오른쪽부터 묶는다: 2^3^2 = 2^9
            let exp = self.unary()?;
            return Some(Val { v: base.v.powf(exp.v), percent: false });
        }
        Some(base)
    }

    fn postfix(&mut self) -> Option<Val> {
        let mut v = self.atom()?;
        loop {
            if self.eat(&Tok::Percent) {
                v = Val { v: v.v / 100.0, percent: true };
            } else if self.eat(&Tok::Bang) {
                let n = v.v;
                if n < 0.0 || n.fract() != 0.0 || n > 170.0 {
                    return None;
                }
                v = Val { v: (1..=n as u64).fold(1.0, |a, k| a * k as f64), percent: false };
            } else {
                return Some(v);
            }
        }
    }

    fn atom(&mut self) -> Option<Val> {
        let plain = |v: f64| Some(Val { v, percent: false });
        match self.toks.get(self.at)?.clone() {
            Tok::Num(v) => {
                self.at += 1;
                plain(v)
            }
            Tok::LParen => {
                self.at += 1;
                let v = self.sum()?;
                self.eat(&Tok::RParen).then_some(v)
            }
            Tok::Ident(name) => {
                self.at += 1;
                match name.as_str() {
                    "pi" => return plain(std::f64::consts::PI),
                    "e" => return plain(std::f64::consts::E),
                    _ => {}
                }
                // 함수: 괄호 안에 인자. √9 처럼 괄호 없이 수 하나가 바로 오는 것도 받는다
                let args: Vec<f64> = if self.eat(&Tok::LParen) {
                    let mut args = vec![];
                    if !self.eat(&Tok::RParen) {
                        loop {
                            args.push(self.sum()?.v);
                            if self.eat(&Tok::RParen) {
                                break;
                            }
                            if !self.eat(&Tok::Comma) {
                                return None;
                            }
                        }
                    }
                    args
                } else {
                    vec![self.unary()?.v]
                };
                let one = |f: fn(f64) -> f64| (args.len() == 1).then(|| f(args[0]));
                plain(match name.as_str() {
                    "sqrt" | "루트" => one(f64::sqrt)?,
                    "abs" => one(f64::abs)?,
                    "round" | "반올림" => match args[..] {
                        [v] => v.round(),
                        [v, digits] => {
                            let m = 10f64.powi(digits as i32);
                            (v * m).round() / m
                        }
                        _ => return None,
                    },
                    "floor" | "내림" => one(f64::floor)?,
                    "ceil" | "올림" => one(f64::ceil)?,
                    "sin" => one(f64::sin)?,
                    "cos" => one(f64::cos)?,
                    "tan" => one(f64::tan)?,
                    "asin" => one(f64::asin)?,
                    "acos" => one(f64::acos)?,
                    "atan" => one(f64::atan)?,
                    "ln" => one(f64::ln)?,
                    "log" => one(f64::log10)?,
                    "log2" => one(f64::log2)?,
                    "exp" => one(f64::exp)?,
                    "min" | "최소" if !args.is_empty() => args.iter().copied().fold(f64::INFINITY, f64::min),
                    "max" | "최대" if !args.is_empty() => args.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    "sum" | "합" | "합계" => args.iter().sum(),
                    "avg" | "평균" if !args.is_empty() => args.iter().sum::<f64>() / args.len() as f64,
                    _ => return None,
                })
            }
            _ => None,
        }
    }
}

/// 식 하나를 계산한다. 식이 아니거나 답이 수가 아니면(0으로 나누기 등) None.
pub fn eval(expr: &str) -> Option<f64> {
    let toks = tokenize(expr)?;
    // 수 하나뿐인 것은 계산이 아니다("전화 010 =" 뒤에 번호가 다시 붙는 일을 막는다)
    if !toks.iter().any(|t| matches!(t, Tok::Op(_) | Tok::Ident(_) | Tok::Bang | Tok::LParen)) {
        return None;
    }
    let mut p = Parser { toks, at: 0 };
    let v = p.sum()?;
    (p.at == p.toks.len() && v.v.is_finite()).then_some(v.v)
}

/// 화면에 보일 답: 세 자리마다 쉼표, 소수는 필요한 만큼만(많아야 열 자리), 아주 크거나 작으면 지수 표기.
pub fn format(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if !(1e-9..1e15).contains(&a) {
        return format!("{v:e}");
    }
    // 계산 오차(0.1 + 0.2 = 0.30000000000000004)를 감춘다: 유효 숫자 12자리까지
    let digits = (11 - a.log10().floor() as i32).clamp(0, 10) as usize;
    let fixed = format!("{a:.digits$}");
    let (int, frac) = fixed.split_once('.').unwrap_or((&fixed, ""));
    let frac = frac.trim_end_matches('0');
    let mut out = String::new();
    if v < 0.0 {
        out.push('-');
    }
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if !frac.is_empty() {
        let _ = write!(out, ".{frac}");
    }
    out
}

/// `…  =`로 끝나는 줄이면 그 답. 줄 앞에 붙은 말머리("합계: ", "- ", "식비 ")는 건너뛴다.
pub fn line_answer(line: &str) -> Option<String> {
    let body = line.trim_end().strip_suffix('=')?.trim_end();
    if body.is_empty() || body.ends_with('=') {
        return None;
    }
    // 줄 전체가 식이 아니면, 말머리 뒤(콜론이나 공백 다음)부터 다시 본다
    let starts = std::iter::once(0).chain(body.char_indices().filter(|(_, c)| matches!(c, ':' | ' ' | '\t' | '：')).map(|(i, c)| i + c.len_utf8()));
    starts.filter_map(|s| eval(&body[s..])).next().map(format)
}

/// 고른 글에서 수만 뽑아 낸다(합계·평균을 보여 주려고). 날짜·시각처럼 생긴 것은 뺀다.
pub fn numbers_in(text: &str) -> Vec<f64> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = vec![];
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        let glued = at > 0 && (chars[at - 1].is_alphanumeric() || matches!(chars[at - 1], '.' | ':' | '/' | '-') && at > 1 && chars[at - 2].is_ascii_digit());
        if c.is_ascii_digit() && !glued {
            let negative = at > 0 && matches!(chars[at - 1], '-' | '−') && (at < 2 || !chars[at - 2].is_alphanumeric());
            if let Some(v) = number(&chars, &mut at) {
                // 2026-12-13, 15:30, 1/3 같은 것은 수로 치지 않는다
                let joined = matches!(chars.get(at), Some(':' | '/' | '-')) && chars.get(at + 1).is_some_and(char::is_ascii_digit);
                if joined {
                    while chars.get(at).is_some_and(|c| c.is_ascii_digit() || matches!(c, ':' | '/' | '-' | '.')) {
                        at += 1;
                    }
                } else {
                    out.push(if negative { -v } else { v });
                }
                continue;
            }
        }
        at += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ans(line: &str) -> Option<String> {
        line_answer(line)
    }

    #[test]
    fn everyday_sums_written_the_way_people_write_them() {
        assert_eq!(ans("1200 * 3 + 500 ="), Some("4,100".into()));
        assert_eq!(ans("12,000원 × 3 ="), Some("36,000".into()));
        assert_eq!(ans("₩1,250,000 ÷ 4 ="), Some("312,500".into()));
        assert_eq!(ans("(3 + 4) * 2 − 1 ="), Some("13".into()));
        assert_eq!(ans("2(3+4) ="), Some("14".into()));
        assert_eq!(ans("3 x 4 ="), Some("12".into()));
        assert_eq!(ans("-5 + 2 ="), Some("-3".into()));
        assert_eq!(ans("2^10 ="), Some("1,024".into()));
        assert_eq!(ans("2^3^2 ="), Some("512".into()));
        assert_eq!(ans("-2^2 ="), Some("-4".into()));
        assert_eq!(ans("10 / 4 ="), Some("2.5".into()));
        assert_eq!(ans("0.1 + 0.2 ="), Some("0.3".into()));
        assert_eq!(ans("1/3 ="), Some("0.3333333333".into()));
        assert_eq!(ans("10 mod 3 ="), Some("1".into()));
        assert_eq!(ans("5! ="), Some("120".into()));
        assert_eq!(ans("1.5e3 + 1 ="), Some("1,501".into()));
    }

    #[test]
    fn percent_follows_the_pocket_calculator_rule() {
        assert_eq!(ans("20000 - 15% ="), Some("17,000".into()));
        assert_eq!(ans("20000 + 10% ="), Some("22,000".into()));
        assert_eq!(ans("20000 * 15% ="), Some("3,000".into()));
        assert_eq!(ans("50% + 25% ="), Some("0.75".into()));
        assert_eq!(ans("15% ="), None, "수 하나는 계산이 아니다");
    }

    #[test]
    fn korean_units_are_read() {
        assert_eq!(ans("3억 5천만 / 12 ="), Some("29,166,666.6667".into()));
        assert_eq!(ans("1.5억 + 2500만 ="), Some("175,000,000".into()));
        assert_eq!(ans("5천만 × 2 ="), Some("100,000,000".into()));
        assert_eq!(ans("3만 5천 + 500 ="), Some("35,500".into()));
        assert_eq!(ans("2조 / 1억 ="), Some("20,000".into()));
        // 단위 없이 띄어 쓴 두 수는 합치지 않는다(식이 아니다)
        assert_eq!(ans("3만 20000 ="), None);
    }

    #[test]
    fn functions_and_constants() {
        assert_eq!(ans("sqrt(16) + abs(-2) ="), Some("6".into()));
        assert_eq!(ans("√9 * 2 ="), Some("6".into()));
        assert_eq!(ans("round(3.14159, 2) ="), Some("3.14".into()));
        assert_eq!(ans("max(3, 9, 4) - min(3, 9, 4) ="), Some("6".into()));
        assert_eq!(ans("sum(1,000, 2,000, 3) ="), Some("3,003".into()));
        assert_eq!(ans("평균(80, 90, 100) ="), Some("90".into()));
        assert_eq!(ans("2 * pi ="), Some("6.2831853072".into()));
        assert_eq!(ans("log(1000) + ln(e) ="), Some("4".into()));
    }

    #[test]
    fn labels_before_the_sum_are_skipped_and_plain_text_is_left_alone() {
        assert_eq!(ans("합계: 1200 + 800 ="), Some("2,000".into()));
        assert_eq!(ans("- 점심 8500 + 4500 ="), Some("13,000".into()));
        assert_eq!(ans("  식비 30만 / 4 =  "), Some("75,000".into()));
        for not_a_sum in ["비밀번호 =", "x =", "1200 * 3 + 500", "a == b =", "=", "전화 010 =", "1 / 0 =", "((2+3) =", "2 + * 3 ="] {
            assert_eq!(ans(not_a_sum), None, "{not_a_sum}");
        }
    }

    #[test]
    fn answers_are_easy_to_read() {
        assert_eq!(format(1234567.0), "1,234,567");
        assert_eq!(format(-1234.5), "-1,234.5");
        assert_eq!(format(0.000125), "0.000125");
        assert_eq!(format(1e20), "1e20");
        assert_eq!(format(100.0), "100");
        assert_eq!(format(999.999999999), "999.999999999");
        assert_eq!(format(999.99999999999), "1,000", "계산 오차로 생긴 꼬리는 감춘다");
    }

    #[test]
    fn numbers_in_a_selection_are_collected_for_totals() {
        assert_eq!(numbers_in("커피 4,500원\n점심 12000\n버스 -1,250 환불\n"), vec![4500.0, 12000.0, -1250.0]);
        assert_eq!(numbers_in("2026-12-13 15:30 회의, 참석 7명, 예산 3.5억"), vec![7.0, 3.5e8]);
        assert_eq!(numbers_in("A4 용지 2묶음, v1.2 설치"), vec![2.0]);
        assert!(numbers_in("숫자 없음").is_empty());
    }
}
