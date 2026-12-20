//! owned by WP20: JS number formatting and parsing for byte-equal settings (pre-work policy-settings-tray `jsnum.rs`).
//!
//! JavaScript number and string semantics the TypeScript relies on, so Rust output is byte-equal.
//!
//! * [`JsFormatter`]: a `serde_json` formatter that prints floats like `JSON.stringify`
//!   (`1` not `1.0`, `-0` as `0`, `1e-7`, `1e+21`).
//! * [`to_fixed`]: `Number.prototype.toFixed` (exact decimal value, ties round up in magnitude).
//! * [`round`]: `Math.round` (ties toward +infinity).
//! * [`encode_uri_component`] is `encodeURIComponent`.

use serde::Serialize;
use std::io;

/// `String(x)` for a Number, ECMA-262 Number::toString(10).
pub fn number_string(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v == 0.0 {
        return "0".into();
    }
    if v.is_infinite() {
        return if v < 0.0 {
            "-Infinity".into()
        } else {
            "Infinity".into()
        };
    }
    let (neg, a) = (v < 0.0, v.abs());
    // Rust's `{:e}` prints the shortest digits that round-trip, like JS: "d.ddde-7".
    let sci = format!("{a:e}");
    let (mant, exp) = sci.split_once('e').unwrap();
    let e: i32 = exp.parse().unwrap();
    let mut digits: String = mant.chars().filter(|c| *c != '.').collect();
    tie_to_even(a, e, &mut digits);
    let k = digits.len() as i32;
    let n = e + 1; // position of the decimal point relative to the digits
    let mut s = String::new();
    if neg {
        s.push('-');
    }
    if k <= n && n <= 21 {
        s.push_str(&digits);
        s.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        s.push_str(&digits[..n as usize]);
        s.push('.');
        s.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        s.push_str("0.");
        s.extend(std::iter::repeat_n('0', (-n) as usize));
        s.push_str(&digits);
    } else {
        let x = n - 1;
        s.push_str(&digits[..1]);
        if k > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        s.push('e');
        s.push(if x < 0 { '-' } else { '+' });
        s.push_str(&x.abs().to_string());
    }
    s
}

/// ECMA-262 Number::toString step 5: when two shortest digit strings are equally close to `a`, take the
/// even one. Rust's shortest formatting takes the upper one (e.g. 1371607341405783.25 prints as "...783.3",
/// JS "...783.2"). Only an odd last digit can be wrong, and only when `a` lies exactly halfway, so the exact
/// expansion (at most 767 significant digits for an f64) is computed only for those.
fn tie_to_even(a: f64, e: i32, digits: &mut String) {
    let k = digits.len();
    let last = digits.as_bytes()[k - 1];
    if last.is_multiple_of(2) {
        return;
    }
    // Cheap filter: a tie's k+2 digit rounding reads "...50" (an exact "5000..." can round to nothing else).
    let pre = format!("{a:.*e}", k + 1);
    let pre: Vec<u8> = pre
        .split_once('e')
        .unwrap()
        .0
        .bytes()
        .filter(|c| *c != b'.')
        .collect();
    if pre[k] != b'5' || pre[k + 1] != b'0' {
        return;
    }
    let exact = format!("{a:.800e}");
    let (m, x) = exact.split_once('e').unwrap();
    if x.parse::<i32>().ok() != Some(e) {
        return;
    }
    let ed: Vec<u8> = m.bytes().filter(|c| *c != b'.').collect();
    if ed[k] != b'5' || ed[k + 1..].iter().any(|c| *c != b'0') {
        return; // not a tie
    }
    // Rust picked one neighbour of the midpoint; the other differs by one in the last digit.
    let chose_upper = digits.as_bytes()[..k] != ed[..k];
    let other = if chose_upper { last - 1 } else { last + 1 };
    if other == b'0' || other > b'9' {
        return; // would end in 0 or carry: then it is not a k-digit candidate
    }
    let mut alt = digits.clone().into_bytes();
    alt[k - 1] = other;
    let alt = String::from_utf8(alt).unwrap();
    let text = format!("{}.{}e{e}", &alt[..1], &alt[1..]);
    if text.parse::<f64>().ok() == Some(a) {
        *digits = alt;
    }
}

/// `x.toFixed(digits)` for `digits` in 0..=20 and |x| < 1e21 (JS returns String(x) beyond that).
pub fn to_fixed(x: f64, digits: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.abs() >= 1e21 {
        return number_string(x);
    }
    // JS: if x < 0 then the sign is set aside (so -0.04.toFixed(1) is "-0.0" but -0 is "0.0").
    let (neg, a) = (x < 0.0, x.abs());
    // Exact expansion with 40 digits: far beyond what a tie needs for sane magnitudes.
    let s = format!("{a:.*}", digits + 40);
    let (int, frac) = s.split_once('.').unwrap();
    let mut d: Vec<u8> = int.bytes().chain(frac.bytes().take(digits)).collect();
    let round_up = frac.as_bytes()[digits] >= b'5'; // half rounds up (larger n)
    if round_up {
        let mut i = d.len();
        loop {
            if i == 0 {
                d.insert(0, b'1');
                break;
            }
            i -= 1;
            if d[i] == b'9' {
                d[i] = b'0';
            } else {
                d[i] += 1;
                break;
            }
        }
    }
    let int_len = d.len() - digits;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(std::str::from_utf8(&d[..int_len]).unwrap());
    if digits > 0 {
        out.push('.');
        out.push_str(std::str::from_utf8(&d[int_len..]).unwrap());
    }
    out
}

/// `Math.round(x)`: nearest integer, ties toward +infinity. (`-0` is returned as 0 for printing.)
pub fn round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    if r == 0.0 { 0.0 } else { r }
}

/// `encodeURIComponent`.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// JS `\s` (WhiteSpace and LineTerminator of ECMA-262).
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `serde_json` formatter whose only difference from the default is how f64 is written.
pub struct JsFormatter;

impl serde_json::ser::Formatter for JsFormatter {
    fn write_f64<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        w.write_all(number_string(value).as_bytes())
    }
    fn write_f32<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f32) -> io::Result<()> {
        w.write_all(number_string(value as f64).as_bytes())
    }
}

/// `JSON.stringify(value)`, byte for byte (compact, JS number formatting). NaN and infinities are `null` as in JS.
pub fn to_js_string<T: Serialize + ?Sized>(value: &T) -> String {
    let mut buf = Vec::with_capacity(512);
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, JsFormatter);
    value
        .serialize(&mut ser)
        .expect("serialising settings cannot fail");
    String::from_utf8(buf).expect("serde_json writes UTF-8")
}
