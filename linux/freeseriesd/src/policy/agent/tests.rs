//! The agent against the captured transcripts of the original agent.ts (plan §17.1, WP25).

//! Wire compatibility with the ORIGINAL app/src/agent.ts: every transcript line was produced by
//! running it under Node (node/capture.mjs). Each request is replayed against the Rust port with
//! a host built from the same scenario, and the whole line, response bytes and host call log
//! included, must come out identical.

use super::fake::FakeHost;
use super::js::{self, Js, W};
use super::tools::{Agent, INSTRUCTIONS_JSON, TOOL_NAMES, TOOLS_JSON};
use crate::mcp::{Handler, Reply, Step};

/// FIXTURES=<dir> replays another capture (a bigger fuzz run, or agent.ts after WP18's changes).
fn fixture(name: &str) -> String {
    let dir = std::env::var("FIXTURES")
        .unwrap_or_else(|_| format!("{}/tests/fixtures/policy/agent", env!("CARGO_MANIFEST_DIR")));
    // The Linux copy table is what the daemon ships; scenarios and numbers are platform-free.
    let file = if matches!(name, "scenarios.json" | "numbers.jsonl") {
        name.to_string()
    } else {
        format!("linux/{name}")
    };
    std::fs::read_to_string(format!("{dir}/{file}")).unwrap()
}

/// Replays one captured line and writes it again from what the Rust side did.
fn replay(line: &str, scenarios: &Js, pending: u32) -> String {
    let entry = js::parse(line).expect("fixture line");
    let scenario = entry.get("scenario").and_then(Js::as_str).unwrap();
    let request = entry.get("request").and_then(Js::as_str).unwrap();
    let host = FakeHost::from_scenario(scenarios.get(scenario).unwrap()).with_pending(pending);
    let mut agent = Agent::new(host, "0.3.0");
    let mut now = 1_000_000u64; // the capture's fake clock starts here too
    let mut step = agent.handle(7, request.to_string(), now);
    let mut wakes = 0;
    let response = loop {
        match step {
            Step::Done(Reply::Json(json)) => break Some(json),
            Step::Done(Reply::Accepted) => break None,
            Step::Done(Reply::Unavailable) => panic!("unavailable"),
            Step::Wait(Some(at)) => {
                assert!(at > now, "a wake time in the future");
                now = at;
                step = agent.resume(7, now);
            }
            Step::Wait(None) => step = agent.resume(7, now), // Endpoint::poke after a "download"
        }
        wakes += 1;
        assert!(wakes < 1000, "a measurement ends");
    };
    assert_eq!(agent.pending(), 0, "no job left behind");
    let mut w = W::default();
    let mut o = w.obj();
    o.key("scenario").str(scenario);
    o.key("request").str(request);
    match &response {
        Some(r) => o.key("response").str(r),
        None => o.key("response").null(),
    };
    o.key("calls")
        .raw("[")
        .raw(&agent.host.calls.join(","))
        .raw("]");
    o.end();
    w.s
}

fn run(file: &str, pending: u32) -> (usize, Vec<(usize, String, String)>) {
    let scenarios = js::parse(&fixture("scenarios.json")).unwrap();
    let text = fixture(file);
    let mut bad = Vec::new();
    let mut n = 0;
    for (i, line) in text.lines().enumerate() {
        n += 1;
        let ours = replay(line, &scenarios, pending);
        if ours != line {
            bad.push((i + 1, line.to_string(), ours));
        }
    }
    (n, bad)
}

fn report(file: &str, n: usize, bad: &[(usize, String, String)]) {
    for (line, theirs, ours) in bad.iter().take(5) {
        let at = theirs
            .bytes()
            .zip(ours.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or(theirs.len().min(ours.len()));
        let from = at.saturating_sub(120);
        eprintln!(
            "{file}:{line} differs at byte {at}\n  ts:   …{}\n  rust: …{}",
            &theirs[from..(at + 120).min(theirs.len())],
            &ours[from..(at + 120).min(ours.len())]
        );
    }
    eprintln!("{file}: {} of {n} lines identical", n - bad.len());
}

#[test]
fn hand_written_transcripts_are_byte_identical() {
    let (n, bad) = run("transcripts.jsonl", 0);
    report("transcripts.jsonl", n, &bad);
    assert!(n > 25 && bad.is_empty());
}

#[test]
fn transcripts_are_identical_when_autoeq_answers_late() {
    let (n, bad) = run("transcripts.jsonl", 2);
    report("transcripts.jsonl (AutoEq pending twice)", n, &bad);
    assert!(bad.is_empty());
}

#[test]
fn fuzzed_curves_are_byte_identical() {
    let (n, bad) = run("fuzz.jsonl", 0);
    report("fuzz.jsonl", n, &bad);
    assert!(n >= 300 && bad.is_empty());
}

#[test]
fn tools_list_is_the_ts_export_and_names_match() {
    let tools = js::parse(TOOLS_JSON).unwrap();
    let Js::Arr(tools) = tools else { panic!() };
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t.get("name").and_then(Js::as_str).unwrap())
        .collect();
    assert_eq!(names, TOOL_NAMES);
    let mut w = W::default();
    w.value(&js::parse(TOOLS_JSON).unwrap());
    assert_eq!(
        w.s, TOOLS_JSON,
        "parse + stringify round-trips the TS bytes"
    );
}

#[test]
fn instructions_are_the_ts_export() {
    let mut w = W::default();
    w.value(&js::parse(INSTRUCTIONS_JSON).unwrap());
    assert_eq!(w.s, INSTRUCTIONS_JSON);
    assert_eq!(INSTRUCTIONS_JSON, fixture("instructions.json").trim_end());
    assert_eq!(TOOLS_JSON, fixture("tools_list.json").trim_end());
}

mod numbers {
    // JS number text and rounding, bit for bit against V8 (fixtures/numbers.jsonl from node/capture.mjs).

    use super::super::js;

    fn bits(s: &str) -> f64 {
        f64::from_bits(u64::from_str_radix(s, 16).unwrap())
    }

    #[test]
    fn number_text_fixed2_and_rounding_match_v8() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/policy/agent/numbers.jsonl"
        ))
        .unwrap();
        let (mut n, mut bad) = (0, [0usize; 4]);
        for line in text.lines() {
            let js::Js::Arr(v) = js::parse(line).unwrap() else {
                panic!()
            };
            let s = |i: usize| v[i].as_str().unwrap();
            let x = bits(s(0));
            n += 1;
            if js::number_string(x) != s(1) {
                if bad[0] < 5 {
                    eprintln!("String({x:e}): v8 {} rust {}", s(1), js::number_string(x));
                }
                bad[0] += 1;
            }
            if js::fixed2(x).to_bits() != bits(s(2)).to_bits() {
                if bad[1] < 5 {
                    eprintln!(
                        "Number(({x:e}).toFixed(2)): v8 {:e} rust {:e}",
                        bits(s(2)),
                        js::fixed2(x)
                    );
                }
                bad[1] += 1;
            }
            if js::math_round(x).to_bits() != bits(s(3)).to_bits() {
                bad[2] += 1;
            }
            if js::round_step(x).to_bits() != bits(s(4)).to_bits() {
                bad[3] += 1;
            }
        }
        eprintln!(
            "{n} numbers: String {} / toFixed(2) {} / Math.round {} / round(x, 0.1) {} mismatches",
            bad[0], bad[1], bad[2], bad[3]
        );
        assert!(n > 5_000 && bad == [0; 4]);
    }
}

/// `toPreset` against agent.ts's own answers (413 cases: every error, clamps, the automatic preamp).
#[test]
fn to_preset_matches_the_ts() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/policy/agent/to-preset.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let mut n = 0;
    for line in text.lines() {
        n += 1;
        let entry = js::parse(line).unwrap();
        let args = entry.get("args").unwrap();
        let ours = super::tools::to_preset(args);
        if let Some(error) = entry.get("error").and_then(Js::as_str) {
            assert_eq!(ours.err().as_deref(), Some(error), "{line}");
        } else {
            let preset = ours.unwrap_or_else(|e| panic!("{line}: {e}"));
            let (_, tail) = line.split_once(r#","preset":"#).unwrap();
            let want = tail.strip_suffix('}').unwrap();
            assert_eq!(crate::policy::jsnum::to_js_string(&preset), want, "{line}");
        }
    }
    assert!(n > 300);
}
