//! JSON the way JavaScript does it, so the daemon's answers are byte-identical to `agent.ts`'s:
//! `JSON.parse` (insertion order, last duplicate wins in the first one's place, `1e400` is
//! Infinity) and `JSON.stringify` (integer-like keys first, `Number#toString` text, non-finite
//! numbers as null), plus the handful of JS operations the tools use on values: `String(x)`,
//! `trim`, `slice` in UTF-16 units, `Math.round` and `Number(x.toFixed(2))`.
//!
//! Known, documented differences from V8 (none reachable by a well-formed MCP client):
//! - a lone surrogate (`"\ud800"`) becomes U+FFFD: Rust strings cannot hold one;
//! - nesting deeper than `MAX_DEPTH` is a parse error (V8 throws a RangeError far deeper, which
//!   `agent.ts` also reports as a parse error);
//! - `slice(0, 80)` never splits a surrogate pair (V8 would leave half of it).

use std::fmt::Write as _;

/// A parsed JSON value. Objects keep their keys in insertion order; `get` finds the last value
/// of a duplicate key because duplicates are collapsed while parsing, as `JSON.parse` does.
#[derive(Clone, Debug, PartialEq)]
pub enum Js {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Js>),
    Obj(Vec<(String, Js)>),
}

impl Js {
    /// `value[key]` on a parsed value: only objects have own properties (strings and arrays
    /// have none that the tools read), so everything else is `undefined`, here `None`.
    pub fn get(&self, key: &str) -> Option<&Js> {
        match self {
            Js::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Js::Str(s) = self { Some(s) } else { None }
    }
    /// A number that `Number.isFinite` accepts.
    pub fn finite(&self) -> Option<f64> {
        match self {
            Js::Num(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }
}

/// Deeper than this is a parse error. Each level is one small stack frame.
pub const MAX_DEPTH: usize = 512;

/// Not JSON. No detail: `agent.ts` answers every failure the same way.
#[derive(Debug, PartialEq)]
pub struct ParseError;

/// `JSON.parse`.
pub fn parse(text: &str) -> Result<Js, ParseError> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    p.ws();
    let v = p.value(0).map_err(|()| ParseError)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(ParseError);
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.s.get(self.i) {
            self.i += 1;
        }
    }
    fn eat(&mut self, lit: &[u8]) -> Result<(), ()> {
        if self.s[self.i..].starts_with(lit) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(())
        }
    }
    fn value(&mut self, depth: usize) -> Result<Js, ()> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        match *self.s.get(self.i).ok_or(())? {
            b'n' => self.eat(b"null").map(|_| Js::Null),
            b't' => self.eat(b"true").map(|_| Js::Bool(true)),
            b'f' => self.eat(b"false").map(|_| Js::Bool(false)),
            b'"' => self.string().map(Js::Str),
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Js::Arr(items));
                }
                loop {
                    self.ws();
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Js::Arr(items));
                        }
                        _ => return Err(()),
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut pairs: Vec<(String, Js)> = Vec::new();
                // Duplicate keys: the last value wins, in the first one's place. A big object gets
                // an index so a hostile body of 100k keys stays linear.
                let mut index: Option<std::collections::HashMap<String, usize>> = None;
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Js::Obj(pairs));
                }
                loop {
                    self.ws();
                    if self.s.get(self.i) != Some(&b'"') {
                        return Err(());
                    }
                    let key = self.string()?;
                    self.ws();
                    self.eat(b":")?;
                    self.ws();
                    let value = self.value(depth + 1)?;
                    if pairs.len() == 32 && index.is_none() {
                        index = Some(
                            pairs
                                .iter()
                                .enumerate()
                                .map(|(i, (k, _))| (k.clone(), i))
                                .collect(),
                        );
                    }
                    let found = match &index {
                        Some(map) => map.get(&key).copied(),
                        None => pairs.iter().position(|(k, _)| *k == key),
                    };
                    match found {
                        Some(at) => pairs[at].1 = value,
                        None => {
                            if let Some(map) = &mut index {
                                map.insert(key.clone(), pairs.len());
                            }
                            pairs.push((key, value));
                        }
                    }
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Js::Obj(pairs));
                        }
                        _ => return Err(()),
                    }
                }
            }
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(()),
        }
    }
    fn number(&mut self) -> Result<Js, ()> {
        let start = self.i;
        let digits = |p: &mut Self| {
            let from = p.i;
            while let Some(b'0'..=b'9') = p.s.get(p.i) {
                p.i += 1;
            }
            p.i - from
        };
        if self.s.get(self.i) == Some(&b'-') {
            self.i += 1;
        }
        match self.s.get(self.i) {
            Some(b'0') => self.i += 1, // no leading zeros: "01" fails at the next token
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return Err(()),
        }
        if self.s.get(self.i) == Some(&b'.') {
            self.i += 1;
            if digits(self) == 0 {
                return Err(());
            }
        }
        if let Some(b'e' | b'E') = self.s.get(self.i) {
            self.i += 1;
            if let Some(b'+' | b'-') = self.s.get(self.i) {
                self.i += 1;
            }
            if digits(self) == 0 {
                return Err(());
            }
        }
        // std's parser is correctly rounded and gives ±inf past the range, like JSON.parse.
        let text = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| ())?;
        text.parse::<f64>().map(Js::Num).map_err(|_| ())
    }
    fn hex4(&mut self) -> Result<u32, ()> {
        let h = self.s.get(self.i..self.i + 4).ok_or(())?;
        let h = std::str::from_utf8(h).map_err(|_| ())?;
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(());
        }
        self.i += 4;
        u32::from_str_radix(h, 16).map_err(|_| ())
    }
    fn string(&mut self) -> Result<String, ()> {
        self.i += 1; // the opening quote
        let mut out = String::new();
        loop {
            let start = self.i;
            while let Some(&b) = self.s.get(self.i) {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.i += 1;
            }
            // The body is UTF-8 (the edge checked it), and we only split at ASCII bytes.
            out.push_str(std::str::from_utf8(&self.s[start..self.i]).map_err(|_| ())?);
            match *self.s.get(self.i).ok_or(())? {
                b'"' => {
                    self.i += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.i += 1;
                    let e = *self.s.get(self.i).ok_or(())?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let c = if (0xD800..0xDC00).contains(&hi)
                                && self.s[self.i..].starts_with(b"\\u")
                            {
                                let save = self.i;
                                self.i += 2;
                                let lo = self.hex4()?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    char::from_u32(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00))
                                } else {
                                    self.i = save; // a lone high surrogate, then another escape
                                    None
                                }
                            } else {
                                char::from_u32(hi)
                            };
                            out.push(c.unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(()),
                    }
                }
                _ => return Err(()), // a raw control character
            }
        }
    }
}

/// `JSON.stringify` building blocks. Objects are written field by field in the order the TS
/// object literal has them, so no map and no sorting is involved.
#[derive(Default)]
pub struct W {
    pub s: String,
}

impl W {
    pub fn with_capacity(n: usize) -> W {
        W {
            s: String::with_capacity(n),
        }
    }
    pub fn raw(&mut self, text: &str) -> &mut W {
        self.s.push_str(text);
        self
    }
    pub fn null(&mut self) -> &mut W {
        self.raw("null")
    }
    pub fn bool(&mut self, b: bool) -> &mut W {
        self.raw(if b { "true" } else { "false" })
    }
    /// A number as JSON.stringify writes it: `Number#toString`, or null when not finite.
    pub fn num(&mut self, x: f64) -> &mut W {
        if x.is_finite() {
            number(x, &mut self.s);
        } else {
            self.s.push_str("null");
        }
        self
    }
    pub fn str(&mut self, text: &str) -> &mut W {
        quote(text, &mut self.s);
        self
    }
    pub fn opt_str(&mut self, text: Option<&str>) -> &mut W {
        match text {
            Some(t) => self.str(t),
            None => self.null(),
        }
    }
    pub fn obj(&mut self) -> Obj<'_> {
        self.s.push('{');
        Obj {
            w: self,
            first: true,
        }
    }
    pub fn arr(&mut self) -> Arr<'_> {
        self.s.push('[');
        Arr {
            w: self,
            first: true,
        }
    }
    /// A string-keyed record that came from data (settings, the host), with JS's property order:
    /// array-index keys ascending first, then the rest in insertion order.
    pub fn record<'a, I>(&mut self, pairs: I) -> &mut W
    where
        I: IntoIterator<Item = (&'a str, &'a str)> + Clone,
    {
        let mut o = self.obj();
        let mut ints: Vec<(u32, &str)> = pairs
            .clone()
            .into_iter()
            .filter_map(|(k, v)| array_index(k).map(|i| (i, v)))
            .collect();
        ints.sort_by_key(|(i, _)| *i);
        for (i, v) in ints {
            o.key(&i.to_string()).str(v);
        }
        for (k, v) in pairs {
            if array_index(k).is_none() {
                o.key(k).str(v);
            }
        }
        o.end();
        self
    }
    /// Any parsed value, as JSON.stringify would write it back.
    pub fn value(&mut self, v: &Js) -> &mut W {
        match v {
            Js::Null => self.null(),
            Js::Bool(b) => self.bool(*b),
            Js::Num(n) => self.num(*n),
            Js::Str(s) => self.str(s),
            Js::Arr(items) => {
                let mut a = self.arr();
                for item in items {
                    a.item().value(item);
                }
                a.end();
                self
            }
            Js::Obj(pairs) => {
                let mut o = self.obj();
                let mut ints: Vec<(u32, &Js)> = pairs
                    .iter()
                    .filter_map(|(k, v)| array_index(k).map(|i| (i, v)))
                    .collect();
                ints.sort_by_key(|(i, _)| *i);
                for (i, v) in ints {
                    o.key(&i.to_string()).value(v);
                }
                for (k, v) in pairs.iter().filter(|(k, _)| array_index(k).is_none()) {
                    o.key(k).value(v);
                }
                o.end();
                self
            }
        }
    }
}

pub struct Obj<'a> {
    w: &'a mut W,
    first: bool,
}

impl Obj<'_> {
    pub fn key(&mut self, k: &str) -> &mut W {
        if !self.first {
            self.w.s.push(',');
        }
        self.first = false;
        quote(k, &mut self.w.s);
        self.w.s.push(':');
        self.w
    }
    pub fn end(self) {
        self.w.s.push('}');
    }
}

pub struct Arr<'a> {
    w: &'a mut W,
    first: bool,
}

impl Arr<'_> {
    pub fn item(&mut self) -> &mut W {
        if !self.first {
            self.w.s.push(',');
        }
        self.first = false;
        self.w
    }
    pub fn end(self) {
        self.w.s.push(']');
    }
}

/// A canonical array index ("0", "7", "42"; not "01", "-1" or 2^32-1): JS enumerates those first.
fn array_index(k: &str) -> Option<u32> {
    if k.is_empty() || (k.len() > 1 && k.starts_with('0')) || !k.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    k.parse::<u32>().ok().filter(|&i| i != u32::MAX)
}

/// JSON.stringify's string quoting (ES2019 well-formed: lone surrogates cannot occur here).
pub fn quote(text: &str, out: &mut String) {
    out.push('"');
    let mut from = 0;
    for (i, b) in text.bytes().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0C => "\\f",
            0..=0x1F => "",
            _ => continue,
        };
        out.push_str(&text[from..i]);
        if esc.is_empty() {
            let _ = write!(out, "\\u{b:04x}");
        } else {
            out.push_str(esc);
        }
        from = i + 1;
    }
    out.push_str(&text[from..]);
    out.push('"');
}

/// `Number#toString()` (radix 10) for a finite number. Rust's `{:e}` gives the same shortest
/// round-trip digits as V8; only the layout rules differ.
pub fn number(x: f64, out: &mut String) {
    if x == 0.0 {
        out.push('0'); // -0 too
        return;
    }
    if x < 0.0 {
        out.push('-');
    }
    let (digits, exp) = shortest(x.abs());
    let k = digits.len() as i32;
    let n = exp + 1;
    if k <= n && n <= 21 {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if n > 0 { '+' } else { '-' });
        let _ = write!(out, "{}", (n - 1).abs());
    }
}

fn split_exp(text: &str) -> (String, i32) {
    let (mantissa, exp) = text.split_once('e').expect("{:e} has an exponent");
    (
        mantissa.chars().filter(|c| *c != '.').collect(),
        exp.parse().expect("{:e} exponent"),
    )
}

/// The shortest digits that round-trip, and the decimal exponent of the first one. Rust's `{:e}`
/// finds them; when two candidates are equally near (x sits exactly halfway, which happens for
/// 15+ digit values such as 611328827217221.25) it takes the upper one, while ECMAScript
/// (Number::toString step 5) takes the even one. That case is redone exactly here.
fn shortest(a: f64) -> (String, i32) {
    let (digits, exp) = split_exp(&format!("{a:e}"));
    if digits.len() < 15 {
        return (digits, exp);
    }
    // Exact expansion: no double needs more than 767 significant digits.
    let (exact, exp2) = split_exp(&format!("{a:.800e}"));
    let exact = exact.trim_end_matches('0');
    if exact.len() != digits.len() + 1 || !exact.ends_with('5') {
        return (digits, exp);
    }
    let lower = &exact[..digits.len()];
    if (lower.as_bytes()[lower.len() - 1] - b'0').is_multiple_of(2) {
        let text = format!("{}.{}e{exp2}", &lower[..1], &lower[1..]);
        if text.parse::<f64>() == Ok(a) {
            return (lower.trim_end_matches('0').to_string(), exp2);
        }
    }
    (digits, exp) // the upper one is already even, or the lower one does not round-trip
}

/// `String(x)` for a number, including the non-finite ones.
pub fn number_string(x: f64) -> String {
    let mut s = String::new();
    if x.is_nan() {
        s.push_str("NaN");
    } else if x.is_infinite() {
        s.push_str(if x > 0.0 { "Infinity" } else { "-Infinity" });
    } else {
        number(x, &mut s);
    }
    s
}

/// `String(value)`, as a template literal shows an argument; `None` is `undefined`.
pub fn to_string(v: Option<&Js>) -> String {
    let mut s = String::new();
    string_into(v, &mut s);
    s
}

fn string_into(v: Option<&Js>, out: &mut String) {
    match v {
        None => out.push_str("undefined"),
        Some(Js::Null) => out.push_str("null"),
        Some(Js::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
        Some(Js::Num(n)) => out.push_str(&number_string(*n)),
        Some(Js::Str(s)) => out.push_str(s),
        Some(Js::Obj(_)) => out.push_str("[object Object]"),
        Some(Js::Arr(items)) => {
            // Array#join(","): null and undefined elements are empty.
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if !matches!(item, Js::Null) {
                    string_into(Some(item), out);
                }
            }
        }
    }
}

/// ECMAScript WhiteSpace and LineTerminator, what `trim` and `\s` remove. Not Rust's
/// `char::is_whitespace`: that has U+0085 and lacks U+FEFF.
pub fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub fn trim(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `s.slice(0, units)` counted in UTF-16 code units, never splitting a surrogate pair.
pub fn slice_utf16(s: &str, units: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices() {
        used += c.len_utf16();
        if used > units {
            return &s[..i];
        }
    }
    s
}

/// `Math.round`: halves go up (toward +Infinity), and it keeps -0.
pub fn math_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let f = x.floor();
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
}

/// `Number(x.toFixed(2))`. Exact, like V8: ties (only possible at odd eighths) round away from
/// zero, where Rust's `{:.2}` would round them to even.
pub fn fixed2(x: f64) -> f64 {
    if !x.is_finite() {
        return x; // "NaN"/"Infinity" parse back to themselves
    }
    if x.abs() >= 1e21 {
        return x;
    }
    let negative = x < 0.0; // -0 is not < 0: it gives "0.00"
    let a = x.abs();
    let eighths = a * 8.0;
    let text =
        if eighths.fract() == 0.0 && eighths < 9007199254740992.0 && (eighths as u64) % 2 == 1 {
            // a = t/8 with t odd: a*100 = 12.5t lies exactly halfway; take the larger n = (25t+1)/2.
            let n = (25 * eighths as u128).div_ceil(2);
            format!(
                "{}{}.{:02}",
                if negative { "-" } else { "" },
                n / 100,
                n % 100
            )
        } else {
            format!("{}{:.2}", if negative { "-" } else { "" }, a)
        };
    text.parse().expect("a decimal parses")
}

/// agent.ts `round(v, 0.1)`: `Math.round(v / step) * step`, dividing by the double 0.1.
pub fn round_step(v: f64) -> f64 {
    math_round(v / 0.1) * 0.1
}

/// agent.ts `tidy`.
pub fn tidy(v: f64) -> f64 {
    fixed2(v)
}

/// `Math.min(hi, Math.max(lo, v))`.
pub fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v.is_nan() { v } else { hi.min(lo.max(v)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(x: f64) -> String {
        let mut s = String::new();
        number(x, &mut s);
        s
    }

    #[test]
    fn numbers_like_v8() {
        assert_eq!(n(-4.0), "-4");
        assert_eq!(n(1.41), "1.41");
        assert_eq!(n(1e21), "1e+21");
        assert_eq!(n(1e-7), "1e-7");
        assert_eq!(n(0.000001), "0.000001");
        assert_eq!(n(123e-20), "1.23e-18");
        assert_eq!(n(-0.0), "0");
        assert_eq!(n(1e20), "100000000000000000000");
        assert_eq!(n(5e-324), "5e-324");
    }

    #[test]
    fn fixed_and_round() {
        assert_eq!(fixed2(0.125), 0.13);
        assert_eq!(fixed2(-0.125), -0.13);
        assert_eq!(fixed2(1.005), 1.0);
        assert_eq!(math_round(-2.5), -2.0);
        assert!(math_round(-0.4).is_sign_negative());
        assert_eq!(math_round(0.49999999999999994), 0.0);
    }

    #[test]
    fn parse_like_json_parse() {
        let v = parse(r#"{"a":1,"b":2,"a":3}"#).unwrap();
        assert_eq!(
            v,
            Js::Obj(vec![("a".into(), Js::Num(3.0)), ("b".into(), Js::Num(2.0))])
        );
        assert_eq!(parse("1e400").unwrap(), Js::Num(f64::INFINITY));
        for bad in [
            "",
            "01",
            "1.",
            ".5",
            "+1",
            "[1,]",
            "{\"a\":1,}",
            "\u{feff}{}",
            "nul",
            "\"\t\"",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let mut w = W::default();
        w.value(&parse(r#"{"b":1,"2":0,"1":{},"a":"\u2028\ud83d\ude00\u0001"}"#).unwrap());
        assert_eq!(
            w.s,
            "{\"1\":{},\"2\":0,\"b\":1,\"a\":\"\u{2028}😀\\u0001\"}"
        );
    }

    #[test]
    fn strings_like_js() {
        assert_eq!(trim("\u{feff} a \u{a0}"), "a");
        assert_eq!(trim("\u{85}a"), "\u{85}a");
        assert_eq!(
            to_string(Some(&parse(r#"["a",null,["b",1.5]]"#).unwrap())),
            "a,,b,1.5"
        );
        assert_eq!(slice_utf16("ab😀c", 3), "ab");
    }
}
