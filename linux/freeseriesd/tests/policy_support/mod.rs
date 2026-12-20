//! Fixture plumbing: JS-exact JSON text, tolerant structural comparison, statistics.

#![allow(dead_code)]

use std::path::PathBuf;

use freeseriesd::policy::eqmath::js;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub fn fixtures() -> PathBuf {
    std::env::var_os("FIXTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/policy/plan"
            ))
        })
}

pub fn load(name: &str) -> Value {
    let path = fixtures().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e} (run app/scripts/export-fixtures.ts first)",
            path.display()
        )
    });
    serde_json::from_str(&text).unwrap()
}

/// Typed straight from the file's text, so `JsMap`s keep the objects' key order.
pub fn load_typed<T: DeserializeOwned>(name: &str) -> T {
    let path = fixtures().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e} (run app/scripts/export-fixtures.ts first)",
            path.display()
        )
    });
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

pub fn from<T: DeserializeOwned>(v: &Value) -> T {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{e}: {v}"))
}

/// A number from a fixture: the exporter writes NaN and ±Infinity as strings.
pub fn f(v: &Value) -> f64 {
    match v {
        Value::String(s) if s == "NaN" => f64::NAN,
        Value::String(s) if s == "Infinity" => f64::INFINITY,
        Value::String(s) if s == "-Infinity" => f64::NEG_INFINITY,
        _ => v.as_f64().unwrap_or_else(|| panic!("not a number: {v}")),
    }
}

/// `JSON.stringify(v)` for a value whose fields serialise in the TS object's key order: serde_json
/// keeps struct and map order; only numbers are re-printed the JavaScript way.
pub fn js_json<T: Serialize + ?Sized>(v: &T) -> String {
    let text = serde_json::to_string(v).unwrap();
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'"' {
            let start = i;
            i += 1;
            while b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            out.push_str(&text[start..i]);
        } else if c == b'-' || c.is_ascii_digit() {
            let start = i;
            while i < b.len() && matches!(b[i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                i += 1;
            }
            let x: f64 = text[start..i].parse().unwrap();
            out.push_str(&js::to_string(x));
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Distance in units in the last place between two finite doubles.
pub fn ulps(a: f64, b: f64) -> u64 {
    let ord = |x: f64| {
        let i = x.to_bits() as i64;
        if i < 0 { i64::MIN - i } else { i }
    };
    (ord(a) as i128 - ord(b) as i128).unsigned_abs() as u64
}

pub const TOL: f64 = 1e-9;

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub cases: usize,
    pub floats: usize,
    pub floats_bit_exact: usize,
    pub max_abs: f64,
    pub max_ulps: u64,
    pub json_byte_equal: usize,
    /// Not byte-equal, but equal as JSON values with keys sorted (only the key order differs).
    pub json_key_order_only: usize,
    pub json_compared: usize,
    pub failures: Vec<String>,
}

impl Stats {
    pub fn num(&mut self, what: &str, expected: f64, actual: f64) {
        self.floats += 1;
        if expected.to_bits() == actual.to_bits()
            || (expected == actual)
            || (expected.is_nan() && actual.is_nan())
        {
            self.floats_bit_exact += 1;
            return;
        }
        let d = (expected - actual).abs();
        let scale = 1f64.max(expected.abs()).max(actual.abs());
        if d.is_finite() && d <= TOL * scale {
            self.max_abs = self.max_abs.max(d);
            if expected.signum() == actual.signum() && expected.abs() > 1e-300 {
                self.max_ulps = self.max_ulps.max(ulps(expected, actual));
            }
        } else {
            self.fail(format!("{what}: expected {expected:?}, got {actual:?}"));
        }
    }

    pub fn fail(&mut self, msg: String) {
        if self.failures.len() < 20 {
            self.failures.push(msg);
        } else if self.failures.len() == 20 {
            self.failures.push("…".into());
        }
    }

    pub fn eq<T: PartialEq + std::fmt::Debug>(&mut self, what: &str, expected: T, actual: T) {
        if expected != actual {
            self.fail(format!("{what}: expected {expected:?}, got {actual:?}"));
        }
    }

    /// Structural equality (key order ignored), numbers within TOL.
    pub fn value(&mut self, what: &str, expected: &Value, actual: &Value) {
        match (expected, actual) {
            (Value::Number(_), Value::Number(_)) => self.num(what, f(expected), f(actual)),
            (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
                for (i, (x, y)) in a.iter().zip(b).enumerate() {
                    self.value(&format!("{what}[{i}]"), x, y);
                }
            }
            (Value::Object(a), Value::Object(b))
                if a.len() == b.len() && a.keys().all(|k| b.contains_key(k)) =>
            {
                for (k, x) in a {
                    self.value(&format!("{what}.{k}"), x, &b[k]);
                }
            }
            _ if expected == actual => {}
            _ => self.fail(format!("{what}: expected {expected}, got {actual}")),
        }
    }

    pub fn same<T: Serialize>(&mut self, what: &str, expected: &Value, actual: &T) {
        self.value(what, expected, &serde_json::to_value(actual).unwrap());
    }

    /// Byte-equal JSON when possible; otherwise structurally equal within TOL (counted apart).
    /// A difference only in key order FAILS: JsMap's JS property order is part of what is
    /// tested. The one documented exception goes through [`Stats::json_any_order`].
    pub fn json<T: Serialize>(&mut self, what: &str, expected_text: &str, actual: &T) {
        self.json_cmp(what, expected_text, actual, false);
    }

    /// As [`Stats::json`], but a key-order-only difference is counted, not failed. Only for
    /// applyCorrection's outputs (`{...o, correction}` appends a new key; SavedOutput is a struct).
    pub fn json_any_order<T: Serialize>(&mut self, what: &str, expected_text: &str, actual: &T) {
        self.json_cmp(what, expected_text, actual, true);
    }

    fn json_cmp<T: Serialize>(
        &mut self,
        what: &str,
        expected_text: &str,
        actual: &T,
        any_order: bool,
    ) {
        self.json_compared += 1;
        let text = js_json(actual);
        if text == expected_text {
            self.json_byte_equal += 1;
            return;
        }
        if std::env::var_os("SHOW_JSON_DIFF").is_some() {
            eprintln!("{what}:\n  ts:   {expected_text}\n  rust: {text}");
        }
        let expected: Value = serde_json::from_str(expected_text).unwrap();
        // serde_json::Value sorts object keys (no preserve_order), so this is an exact comparison
        // that ignores key order only.
        if serde_json::from_str::<Value>(&text).unwrap() == expected {
            self.json_key_order_only += 1;
            if !any_order {
                let cut = |s: &str| s.chars().take(300).collect::<String>();
                self.fail(format!(
                    "{what}: same values, different key order\n  ts:   {}\n  rust: {}",
                    cut(expected_text),
                    cut(&text)
                ));
            }
            return;
        }
        self.same(what, &expected, actual);
    }

    pub fn finish(&self, name: &str) {
        println!(
            "{name}: {} cases; floats {} ({} bit-exact, max |Δ| {:e}, max {} ulp); JSON {}/{} byte-equal, {} key order only",
            self.cases,
            self.floats,
            self.floats_bit_exact,
            self.max_abs,
            self.max_ulps,
            self.json_byte_equal,
            self.json_compared,
            self.json_key_order_only
        );
        // An empty or truncated fixture must not pass by comparing nothing.
        assert!(self.cases > 0, "{name}: the fixture has no cases");
        assert!(
            self.failures.is_empty(),
            "{name}: {} failures:\n{}",
            self.failures.len(),
            self.failures.join("\n")
        );
        // The plan's bar is 1e-9 (TOL above); the port does better (V8's Math functions are ported
        // in fdlibm.rs), so any float that is not bit-exact is a regression. STRICT=0 relaxes it.
        if std::env::var("STRICT").as_deref() != Ok("0") {
            assert_eq!(
                self.floats_bit_exact, self.floats,
                "{name}: floats within 1e-9 but not bit-exact (STRICT=0 to allow)"
            );
        }
    }
}
