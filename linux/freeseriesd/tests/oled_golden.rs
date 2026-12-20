//! `policy::screen` against frames drawn by the ORIGINAL `app/src/screen.ts` in headless Chromium's 2D canvas
//! (fixtures/*.tsv and fixtures/golden/*.pbm, written by tools/oled-glyphs/fixtures.mjs), plus the feature reports
//! against the real `freeseries::headset` code and the Nova Pro model, the zero-allocation promise, and the tables.
//!
//! Every claim in NOTES.md that is not about tooling is one of these tests. Bounds for the inexact classes are the
//! measured worst cases rounded up a little; the run prints the measured values.
use freeseriesd::policy::oled_font::{BOLD_11, BOLD_13, BOLD_30, Font, REG_11};
use freeseriesd::policy::screen::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- a counting allocator (per thread: tests run in parallel)
thread_local! { static ALLOCS: Cell<usize> = const { Cell::new(0) }; }
struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static A: Counting = Counting;
fn allocs() -> usize {
    ALLOCS.with(|c| c.get())
}

// ---------------------------------------------------------------- fixtures
fn here(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(p)
}
fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}
fn text(s: &str) -> String {
    if s == "-" {
        String::new()
    } else {
        String::from_utf8(unhex(s)).unwrap()
    }
}
/// FNV-1a 64, as fixtures.mjs writes it for frames of class "exact".
fn fnv64(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| {
        (h ^ x as u64).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[derive(Debug, Clone)]
enum Input {
    Idle {
        h: u8,
        m: u8,
        battery: Option<f64>,
        offset: (i32, i32),
        sound: String,
    },
    Volume(f64),
    Balance {
        balance: f64,
        left: String,
        right: String,
    },
}
enum Want {
    Frame(Vec<u8>),
    Hash(u64),
}
struct Case {
    class: String,
    gold: String,
    input: Input,
    want: Want,
}

fn load(path: &Path) -> Vec<Case> {
    let raw = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    raw.lines()
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let (input, want) = match f[0] {
                "idle" => (
                    Input::Idle {
                        h: f[3].parse().unwrap(),
                        m: f[4].parse().unwrap(),
                        battery: if f[5] == "null" {
                            None
                        } else {
                            Some(f[5].parse().unwrap())
                        },
                        offset: (f[6].parse().unwrap(), f[7].parse().unwrap()),
                        sound: text(f[8]),
                    },
                    f[9],
                ),
                "volume" => (Input::Volume(f[3].parse().unwrap()), f[4]),
                _ => (
                    Input::Balance {
                        balance: f[3].parse().unwrap(),
                        left: text(f[4]),
                        right: text(f[5]),
                    },
                    f[6],
                ),
            };
            let want = match want.strip_prefix('#') {
                Some(h) => Want::Hash(u64::from_str_radix(h, 16).unwrap()),
                None => Want::Frame(unhex(want)),
            };
            Case {
                class: f[1].to_string(),
                gold: f[2].to_string(),
                input,
                want,
            }
        })
        .collect()
}

fn render(i: &Input, f: &mut Frame) {
    match i {
        Input::Idle {
            h,
            m,
            battery,
            offset,
            sound,
        } => idle_frame(f, *h, *m, *battery, sound, *offset),
        Input::Volume(v) => volume_frame(f, *v),
        Input::Balance {
            balance,
            left,
            right,
        } => balance_frame(f, *balance, left, right),
    }
}

/// Rows a font's ink can reach, relative to the `y` passed to fillText.
fn rows(font: &Font) -> (i32, i32) {
    let mut r = (i32::MAX, i32::MIN);
    for g in font.glyphs {
        for s in g.shapes.iter().filter(|s| s.w > 0) {
            r = (r.0.min(s.y as i32), r.1.max(s.y as i32 + s.h as i32 - 1));
        }
    }
    for w in font.weak {
        r = (r.0.min(w.3 as i32), r.1.max(w.3 as i32));
    }
    r
}
/// The rows where a case's text that can be inexact lives: the idle line, or the two balance names.
fn text_rows(i: &Input) -> (i32, i32) {
    match i {
        Input::Idle { offset, .. } => {
            let (a, b) = rows(&REG_11);
            (46 + offset.1 + a, 46 + offset.1 + b)
        }
        Input::Balance { .. } => {
            let (a, b) = rows(&BOLD_13);
            (6 + a, 6 + b)
        }
        Input::Volume(_) => (i32::MAX, i32::MIN),
    }
}

#[derive(Default)]
struct Tally {
    n: usize,
    identical: usize,
    diff: usize,
    lit: usize,
    worst: usize,
    text_diff: usize,
    text_lit: usize,
    outside: usize,
}

/// Renders every case of one fixture file. Exact-class frames must be identical. Every other class may differ only
/// in the rows of its own text (the time, the bar and the knob stay exact) and, if asked, within the given bounds.
fn check(path: &Path, bounds: &[(&str, usize, f64)]) -> BTreeMap<String, Tally> {
    let cases = load(path);
    let mut f = Frame::default();
    let mut tally: BTreeMap<String, Tally> = BTreeMap::new();
    let mut bad = Vec::new();
    for (n, c) in cases.iter().enumerate() {
        render(&c.input, &mut f);
        let kind = format!(
            "{}/{}",
            match c.input {
                Input::Idle { .. } => "idle",
                Input::Volume(_) => "volume",
                _ => "balance",
            },
            c.class
        );
        let t = tally.entry(kind.clone()).or_default();
        t.n += 1;
        match &c.want {
            Want::Hash(h) => {
                assert_eq!(c.class, "exact", "only exact frames are stored as hashes");
                if fnv64(&f.0) == *h {
                    t.identical += 1;
                } else {
                    bad.push(format!("case {n} {kind} {:?}: hash differs", c.input));
                }
            }
            Want::Frame(want) => {
                let (r0, r1) = text_rows(&c.input);
                let (mut diff, mut lit) = (0, 0);
                for y in 0..HEIGHT {
                    for x in 0..WIDTH {
                        let k = y * WIDTH + x;
                        let w = want[k >> 3] & (0x80 >> (k & 7)) != 0;
                        let d = w != f.get(x, y);
                        let inside = (r0..=r1).contains(&(y as i32));
                        diff += d as usize;
                        lit += w as usize;
                        if inside {
                            t.text_diff += d as usize;
                            t.text_lit += w as usize;
                        } else if d {
                            t.outside += 1;
                        }
                    }
                }
                t.identical += (diff == 0) as usize;
                t.diff += diff;
                t.lit += lit;
                t.worst = t.worst.max(diff);
                if c.class == "exact" && diff != 0 {
                    bad.push(format!("case {n} {kind} {:?}: {diff} px differ", c.input));
                }
            }
        }
    }
    println!("{}: {} cases", path.display(), cases.len());
    for b in bad.iter().take(25) {
        println!("  EXACT-CLASS MISMATCH {b}");
    }
    for (k, t) in &tally {
        print!("  {k:17} n={:5} identical={:5}", t.n, t.identical);
        if t.lit > 0 {
            print!(
                "  differing px={:5} = {:.3} % of the frames' lit px; worst frame {:3} px = {:.2} % of 8192; in the text's rows {} of {} lit = {:.1} %; outside them {}",
                t.diff,
                100.0 * t.diff as f64 / t.lit as f64,
                t.worst,
                100.0 * t.worst as f64 / 8192.0,
                t.text_diff,
                t.text_lit,
                100.0 * t.text_diff as f64 / t.text_lit.max(1) as f64,
                t.outside
            );
        }
        println!();
    }
    assert!(
        bad.is_empty(),
        "{}: {} frames of class exact differ",
        path.display(),
        bad.len()
    );
    for (k, t) in &tally {
        assert_eq!(
            t.outside, 0,
            "{k}: an inexact text changed pixels outside its own rows"
        );
        for &(class, worst, ratio) in bounds {
            if k.ends_with(class) {
                assert!(
                    t.worst <= worst,
                    "{k}: worst frame {} px > bound {worst}",
                    t.worst
                );
                assert!(
                    t.text_diff as f64 <= ratio * t.text_lit as f64,
                    "{k}: {} of {} text px differ (> {ratio})",
                    t.text_diff,
                    t.text_lit
                );
            }
        }
    }
    tally
}

// Measured worst cases (see NOTES.md) with a little headroom. "squeezed": the canvas narrows a line wider than
// maxWidth, the tables only move its glyphs closer. "collide": two balance names share pixels whose partial
// coverage composites; the tables keep only the partial pixels that matter within one line.
// Measured (fixtures of 2026-12-19): realistic squeezed worst 172 px, 24-25 % of the line's lit px; collide worst
// 11 px (golden), 0.1-0.3 %. Dense narrow strings: squeezed worst 335 px, 36.5 %. Extreme inputs: see below.
const REALISTIC: &[(&str, usize, f64)] = &[("squeezed", 200, 0.30), ("collide", 16, 0.005)];
const ADVERSARIAL: &[(&str, usize, f64)] = &[("squeezed", 360, 0.45), ("collide", 32, 0.03)];

#[test]
fn random_inputs_seed_1() {
    check(&here("tests/fixtures/oled/random.tsv"), REALISTIC);
}
#[test]
fn every_time_of_day() {
    let t = check(&here("tests/fixtures/oled/times.tsv"), &[]);
    assert_eq!(t.values().map(|t| t.n).sum::<usize>(), 1440);
    assert!(t.keys().all(|k| k == "idle/exact"));
}
#[test]
fn every_glyph_pair_regular_11() {
    check(&here("tests/fixtures/oled/pairs-reg.tsv"), &[]);
}
#[test]
fn every_glyph_pair_bold_13() {
    check(&here("tests/fixtures/oled/pairs-b13.tsv"), ADVERSARIAL);
}
#[test]
fn every_character_upper_cased_in_balance_names() {
    let t = check(&here("tests/fixtures/oled/upper.tsv"), &[]);
    assert!(t.keys().all(|k| k == "balance/exact"));
}
#[test]
fn zero_width_characters() {
    let t = check(&here("tests/fixtures/oled/zerowidth.tsv"), &[]);
    assert!(
        t.keys()
            .all(|k| k.ends_with("/exact") || k.ends_with("/special"))
    );
    // Every table character before and after every zero-width character is claimed exact, except a presentation
    // selector right after a character with an emoji form (the canvas then switches that character's font).
    let emoji_form = |c: char| "#*0123456789\u{a9}\u{ae}\u{2122}".contains(c);
    for c in load(&here("tests/fixtures/oled/zerowidth.tsv")) {
        let texts = match &c.input {
            Input::Idle { sound, .. } => vec![sound.clone()],
            Input::Balance { left, right, .. } => vec![left.to_uppercase(), right.to_uppercase()],
            Input::Volume(_) => vec![],
        };
        let selector_after_emoji_form = texts.iter().any(|t| {
            t.chars()
                .zip(t.chars().skip(1))
                .any(|(a, b)| emoji_form(a) && matches!(b, '\u{fe0e}' | '\u{fe0f}'))
        });
        assert_eq!(
            c.class != "exact",
            selector_after_emoji_form,
            "{:?}",
            c.input
        );
    }
}
#[test]
fn characters_without_tables_are_contained() {
    // Not exact (drawn as `?`): only reported, and checked to stay inside their own text's rows.
    check(&here("tests/fixtures/oled/special.tsv"), &[]);
}
/// Names far wider than maxWidth and names that overlap almost entirely: no bound but their own rows, which caps a
/// frame's difference at those rows times the width (printed).
#[test]
fn extreme_inputs_stay_in_their_text_rows() {
    let t = check(&here("tests/fixtures/oled/extreme.tsv"), &[]);
    let (a, b) = rows(&REG_11);
    let (c, d) = rows(&BOLD_13);
    println!(
        "  cap by rows: idle line {} px ({:.1} % of 8192), balance names {} px",
        (b - a + 1) * 128,
        100.0 * ((b - a + 1) * 128) as f64 / 8192.0,
        (d - c + 1) * 128
    );
    assert!(
        t.keys()
            .all(|k| k.ends_with("/squeezed") || k.ends_with("/collide"))
    );
}
/// Added by the verifier: claimed-exact cases no other fixture had. ASCII whitespace controls (drawn as spaces), a name
/// running off either edge with the other side empty (negative pen positions), the ligature candidates ff fi fl ffi ffl
/// (Noto Sans has these ligatures; Chromium's canvas does not form them), kerning-heavy lines just under maxWidth,
/// Math.round ties of the bar and the knob, zero-width characters at the ends, and the case mapping of the extras.
#[test]
fn whitespace_edges_ligature_candidates_and_ties() {
    let t = check(&here("tests/fixtures/oled/edges.tsv"), &[]);
    assert!(
        t.keys()
            .all(|k| k.ends_with("/exact") || k.ends_with("/special"))
    );
    let (mut ws, mut lig, mut off_edge) = (0, 0, 0);
    for c in load(&here("tests/fixtures/oled/edges.tsv")) {
        let texts = match &c.input {
            Input::Idle { sound, .. } => vec![sound.clone()],
            Input::Balance { left, right, .. } => vec![left.to_uppercase(), right.to_uppercase()],
            Input::Volume(_) => vec![],
        };
        // Only ﬁ (an idle line; upper-cased in a name it is "FI") and ‟ are outside the tables.
        let foreign = texts.iter().any(|t| t.contains(['\u{fb01}', '\u{201f}']));
        assert_eq!(c.class != "exact", foreign, "{:?}", c.input);
        ws += texts
            .iter()
            .any(|t| t.contains(['\t', '\n', '\u{b}', '\u{c}', '\r'])) as usize;
        lig += texts
            .iter()
            .any(|t| t.contains("ffi") || t.contains("ffl") || t.contains("FFI"))
            as usize;
        if let Input::Balance { left, right, .. } = &c.input {
            off_edge += ((left.is_empty() || right.is_empty())
                && left.chars().count() + right.chars().count() > 14)
                as usize;
        }
    }
    println!(
        "  exact: {ws} frames with whitespace controls, {lig} with ffi/ffl, {off_edge} with one long name and the other side empty"
    );
    assert!(
        ws == 15 && lig >= 2 && off_edge >= 50,
        "the set covers what it is for"
    );
}
/// Added by the verifier: every ordered triple over 37 overhanging/kerning REG_11 glyphs and 28 BOLD_13 glyphs.
#[test]
fn every_triple_of_overhanging_and_kerning_glyphs() {
    let t = check(&here("tests/fixtures/oled/triples.tsv"), &[]);
    assert!(t.keys().all(|k| k.ends_with("/exact")));
    assert_eq!(t.values().map(|t| t.n).sum::<usize>(), 3633);
}
/// Extra fixture files (absolute paths, `:`-separated in `OLED_FIXTURES`), e.g. a fresh `SEED=… SCALE=…` random set.
#[test]
fn extra_fixtures_from_env() {
    for p in std::env::var("OLED_FIXTURES")
        .unwrap_or_default()
        .split(':')
        .filter(|p| !p.is_empty())
    {
        check(Path::new(p), ADVERSARIAL);
    }
}

// ---------------------------------------------------------------- goldens (WP24: balance, volume, idle and time)
#[test]
fn goldens_are_the_canvas_frames() {
    let mut f = Frame::default();
    let mut names = Vec::new();
    for c in load(&here("tests/fixtures/oled/golden.tsv")) {
        let want =
            std::fs::read(here(&format!("tests/fixtures/oled/golden/{}.pbm", c.gold))).unwrap();
        let Want::Frame(frame) = &c.want else {
            panic!("goldens are stored in full")
        };
        assert_eq!(
            &want[10..],
            &frame[..],
            "{}.pbm is the canvas frame of its fixtures row",
            c.gold
        );
        render(&c.input, &mut f);
        let mut pbm = Vec::new();
        f.write_pbm(&mut pbm).unwrap();
        assert_eq!(pbm.len(), 1034);
        let diff: usize = pbm
            .iter()
            .zip(&want)
            .skip(10)
            .map(|(a, b)| (a ^ b).count_ones() as usize)
            .sum();
        println!("golden {:22} {:9} {diff} px differ", c.gold, c.class);
        match c.class.as_str() {
            "exact" => assert!(pbm == want, "golden {} differs in {diff} px", c.gold),
            "squeezed" => assert!(diff <= 200, "golden {}: {diff} px", c.gold),
            "collide" => assert!(diff <= 16, "golden {}: {diff} px", c.gold),
            other => panic!("golden {} of class {other}", c.gold),
        }
        names.push(c.gold);
    }
    for kind in ["balance_", "volume_", "idle_", "idle_time_only"] {
        assert!(
            names.iter().any(|n| n.starts_with(kind)),
            "a golden for {kind}"
        );
    }
    let on_disk = std::fs::read_dir(here("tests/fixtures/oled/golden"))
        .unwrap()
        .count();
    assert_eq!(
        on_disk,
        names.len(),
        "every PBM in fixtures/golden is checked"
    );
}

// ---------------------------------------------------------------- the bytes that go to the base station
/// `display_draw` (app/src-tauri/src/lib.rs) verbatim: the frame unpacked to one bool per pixel.
fn unpack(bits: &[u8]) -> Vec<bool> {
    bits.iter()
        .flat_map(|byte| (0..8).map(move |i| byte & (0x80 >> i) != 0))
        .collect()
}
fn nova_pro() -> &'static freeseries::headset::Model {
    let m = freeseries::headsets::ALL
        .iter()
        .copied()
        .find(|m| m.name == "Arctis Nova Pro Wireless")
        .unwrap();
    let o = m.oled.as_ref().unwrap();
    assert_eq!((o.width, o.height), (WIDTH, HEIGHT));
    m
}
fn some_frames() -> Vec<Frame> {
    let mut v = Vec::new();
    for c in load(&here("tests/fixtures/oled/golden.tsv")) {
        let mut f = Frame::default();
        render(&c.input, &mut f);
        v.push(f);
    }
    let mut checker = Frame::default();
    for (i, b) in checker.0.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(37) ^ 0x5a;
    }
    v.push(checker);
    v.push(Frame([0xff; BYTES]));
    v.push(Frame::default());
    v
}

#[test]
fn strip_reports_equal_the_real_headset_frames() {
    let oled = nova_pro().oled.as_ref().unwrap();
    for f in some_frames() {
        let want = freeseries::headset::frames(oled, &unpack(&f.0));
        assert_eq!(want.len(), WIDTH.div_ceil(oled.strip));
        let mut report = vec![0u8; oled.report_length];
        for (s, w) in want.iter().enumerate() {
            f.strip_report(s, oled.strip, oled.draw, &mut report);
            assert!(report == *w, "strip {s}");
        }
    }
}

/// End to end through the real `Headset` worker (`draw` → its order queue → `HidLink::feature`) with the real
/// Nova Pro model and a fake link: the reports the station would get are the ones `strip_report` makes.
#[test]
fn nova_pro_gets_exactly_these_feature_reports() {
    use freeseries::headset::{Headset, HidLink, HidTransport, Model};
    use std::sync::mpsc;
    use std::time::Duration;
    struct Link(mpsc::Sender<Vec<u8>>, bool);
    impl HidLink for Link {
        fn write(&mut self, message: &[u8]) -> Result<(), String> {
            self.1 |= message[..2] == [0x06, 0xB0];
            Ok(())
        }
        fn feature(&mut self, report: &[u8]) -> Result<(), String> {
            self.0.send(report.to_vec()).map_err(|e| e.to_string())
        }
        fn read(&mut self, into: &mut [u8], timeout: Duration) -> Result<usize, String> {
            if std::mem::take(&mut self.1) {
                // A status reply captured from a real base station: headset online, battery 6/8.
                let on = [
                    0x06, 0xB0, 0, 0, 1, 0, 6, 0, 4, 0, 0, 0x0A, 5, 0, 0x04, 0x08,
                ];
                into[..on.len()].copy_from_slice(&on);
                return Ok(on.len());
            }
            std::thread::sleep(timeout.min(Duration::from_millis(5)));
            Ok(0)
        }
    }
    struct Usb(Option<mpsc::Sender<Vec<u8>>>);
    impl HidTransport for Usb {
        type Link = Link;
        fn open(&mut self, models: &'static [&'static Model]) -> Option<(&'static Model, Link)> {
            let m = *models
                .iter()
                .find(|m| m.name == "Arctis Nova Pro Wireless")?;
            self.0.take().map(|s| (m, Link(s, false)))
        }
    }
    let oled = nova_pro().oled.as_ref().unwrap();
    let (sent, got) = mpsc::channel();
    let (online, is_online) = mpsc::channel();
    let headset = Headset::start(Usb(Some(sent)), &freeseries::headsets::ALL, move |s| {
        if s.online == Some(true) {
            let _ = online.send(());
        }
    });
    is_online
        .recv_timeout(Duration::from_secs(5))
        .expect("the fake station comes online");
    for f in some_frames() {
        headset.draw(&unpack(&f.0)).unwrap();
        let mut report = vec![0u8; oled.report_length];
        for s in 0..WIDTH.div_ceil(oled.strip) {
            let r = got
                .recv_timeout(Duration::from_secs(5))
                .expect("a feature report");
            f.strip_report(s, oled.strip, oled.draw, &mut report);
            assert_eq!(r.len(), 1024);
            assert_eq!(r[..6], [0x06, 0x93, (s * 64) as u8, 0, 64, 64]);
            assert!(r == report, "strip {s}");
        }
    }
    headset.stop();
}

// ---------------------------------------------------------------- no heap per frame
#[test]
fn renders_without_allocating() {
    let long = "Treble Boost (edited) with a much longer name ÀÉÎ Konuşma “x” – … ";
    let inputs = [
        ("Game", "Chat \u{e9}\u{df}", "Flat"),
        ("stra\u{df}e \u{ff}\u{b5}", "\u{149}n \u{130}\u{131}", long),
        (
            "\u{4e2d}\u{1f600}\u{202e}x",
            "A\u{ad}V\u{200d}\u{fe0f}",
            "a\u{0}b\u{7f}c\u{85}d\u{9}e",
        ),
        ("", "", ""),
    ];
    let mut f = Frame::default();
    let mut r = [0u8; 1024];
    // The counter itself must see an allocation, or a 0 below proves nothing.
    let probe = allocs();
    drop(std::hint::black_box(Box::new([0u8; 64])));
    assert!(allocs() > probe, "the counting allocator does not count");
    let before = allocs();
    for i in 0..600u32 {
        let (l, rt, s) = inputs[i as usize % inputs.len()];
        idle_frame(
            &mut f,
            (i % 24) as u8,
            (i % 60) as u8,
            if i % 5 == 0 {
                None
            } else {
                Some(i as f64 / 600.0)
            },
            s,
            ORBIT[i as usize % 8],
        );
        volume_frame(&mut f, i as f64 / 600.0);
        balance_frame(&mut f, (i as f64 / 300.0) - 1.0, l, rt);
        f.strip_report(0, 64, &[0x06, 0x93], &mut r);
        f.strip_report(1, 64, &[0x06, 0x93], &mut r);
        std::hint::black_box((&f, &r));
    }
    assert_eq!(allocs() - before, 0, "rendering allocated");
}

// ---------------------------------------------------------------- tables
#[test]
fn tables_fit_32_kib_of_rodata() {
    let size = |f: &Font| {
        f.bits.len()
            + std::mem::size_of_val(f.glyphs)
            + std::mem::size_of_val(f.kern)
            + std::mem::size_of_val(f.weak)
    };
    let each: Vec<usize> = [&BOLD_30, &BOLD_13, &BOLD_11, &REG_11]
        .iter()
        .map(|f| size(f))
        .collect();
    let total: usize = each.iter().sum();
    println!(
        "glyph tables: BOLD_30 {} B, BOLD_13 {} B, BOLD_11 {} B, REG_11 {} B, total {total} B",
        each[0], each[1], each[2], each[3]
    );
    assert!(total <= 32 * 1024);
}

#[test]
fn tables_are_sorted_and_complete() {
    for (name, font) in [
        ("BOLD_30", &BOLD_30),
        ("BOLD_13", &BOLD_13),
        ("BOLD_11", &BOLD_11),
        ("REG_11", &REG_11),
    ] {
        assert!(
            font.glyphs.windows(2).all(|w| w[0].ch < w[1].ch),
            "{name}: glyphs sorted (binary search)"
        );
        assert!(
            font.kern
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)),
            "{name}: kerning sorted"
        );
        assert!(
            font.weak
                .windows(2)
                .all(|w| (w[0].0, w[0].1) <= (w[1].0, w[1].1)),
            "{name}: weak pixels grouped"
        );
        assert!(
            font.glyphs.iter().any(|g| g.ch == b'?' as u16),
            "{name}: has '?' for what it lacks"
        );
        assert!(font.glyphs.iter().all(|g| g.adv > 0));
        for g in font.glyphs {
            for s in &g.shapes {
                assert!(
                    s.off as usize + (s.w as usize * s.h as usize).div_ceil(8) <= font.bits.len(),
                    "{name}: mask in range"
                );
            }
        }
    }
    let has = |f: &Font, s: &str| s.chars().all(|c| f.glyphs.iter().any(|g| g.ch == c as u16));
    assert!(has(&BOLD_30, "0123456789:"));
    assert!(has(&BOLD_11, "VOLUME"));
    let latin1: String = (0x20u8..=0xff)
        .filter(|&c| c < 0x7f || (c >= 0xa0 && c != 0xad))
        .map(char::from)
        .collect();
    assert!(has(&REG_11, &latin1));
    assert!(has(&BOLD_13, &latin1.to_uppercase()));
}

/// The parts of a frame never share a pixel, so only text within one fillText (or two colliding balance names)
/// can composite partial coverage: the time and the idle line, the names and the track/knob (rows 31..51).
#[test]
fn frame_parts_never_overlap() {
    let (t0, t1) = rows(&BOLD_30);
    let (l0, _) = rows(&REG_11);
    assert!(
        6 + t1 < 46 + l0,
        "time rows {}..={} vs line from row {}",
        6 + t0,
        6 + t1,
        46 + l0
    );
    let (_, n1) = rows(&BOLD_13);
    let knob_top = (HEIGHT as f64 * 0.62).round() as i32 - 9;
    assert!(
        6 + n1 < knob_top,
        "balance names end at row {} before the knob at {knob_top}",
        6 + n1
    );
    let (v0, v1) = rows(&BOLD_11);
    let (b0, b1) = rows(&BOLD_30);
    assert!(
        4 + v1 < HEIGHT as i32 - 19 && 2 + b1 < HEIGHT as i32 - 19,
        "VOLUME ({}..={}) and the number ({}..={}) end above the bar",
        4 + v0,
        4 + v1,
        2 + b0,
        2 + b1
    );
}

#[test]
fn odd_values_never_panic() {
    let mut f = Frame::default();
    let mut g = Frame::default();
    balance_frame(&mut f, f64::NAN, &"x".repeat(500), "");
    balance_frame(&mut g, 0.0, &"x".repeat(500), "");
    // JS draws no knob for NaN (fillRect ignores non-finite arguments): the frames differ only by the knob.
    assert!(f != g);
    for v in [
        -3.0,
        7.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1e300,
        -1e300,
    ] {
        volume_frame(&mut f, v);
        balance_frame(&mut f, v, "a", "b");
        idle_frame(&mut f, 99, 99, Some(v), "", (50, -50));
    }
    let mut r = [0u8; 1024];
    f.strip_report(5, 64, &[0x06, 0x93], &mut r); // past the display: header only
    assert_eq!(r[..6], [0x06, 0x93, 64, 0, 0, 64]);
}

/// Battery and volume reach the UI as serde's shortest decimal of an f32; the port gets the f32. For every value the
/// Nova Pro can report the frames are the same either way (ties of Math.round fall on exact binary fractions).
#[test]
fn f32_state_values_draw_like_their_json_decimals() {
    let mut a = Frame::default();
    let mut b = Frame::default();
    let mut values: Vec<f32> = (0..=8).map(|k| k as f32 / 8.0).collect(); // Decode::Steps(8)
    values.extend((0..=0x38u8).map(|k| (0x38 - k) as f32 / 0x38 as f32)); // Decode::StepsDown(0x38)
    for v in values {
        let json: f64 = format!("{v}").parse().unwrap();
        volume_frame(&mut a, v as f64);
        volume_frame(&mut b, json);
        assert!(a == b, "volume {v}");
        idle_frame(&mut a, 1, 2, Some(v as f64), "x", (0, 0));
        idle_frame(&mut b, 1, 2, Some(json), "x", (0, 0));
        assert!(a == b, "battery {v}");
    }
}

// ---------------------------------------------------------------- dev-only (need node ≥ 22.13 and chromium)
fn tool(args: &[&str]) -> std::process::Output {
    let out = std::process::Command::new("node")
        .arg("--no-warnings")
        .args(args)
        .current_dir(here("../.."))
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oled-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// D18/WP24: the generator is reproducible. Rasterises everything again in headless Chromium.
#[test]
#[ignore]
fn generator_is_reproducible() {
    let d = scratch("gen");
    let raw = d.join("raw.json");
    let out = tool(&[
        "tools/oled-glyphs/gen.mjs",
        "--raw-out",
        raw.to_str().unwrap(),
    ]);
    assert!(
        out.stdout == std::fs::read(here("src/policy/oled_font.rs")).unwrap(),
        "oled_font.rs differs"
    );
    assert!(
        std::fs::read(&raw).unwrap()
            == std::fs::read(here("../../tools/oled-glyphs/fonts-raw.json")).unwrap(),
        "fonts-raw.json differs"
    );
    let again = tool(&["tools/oled-glyphs/gen.mjs", "--from", raw.to_str().unwrap()]);
    assert!(
        again.stdout == out.stdout,
        "emitting from the raw file gives the same tables"
    );
    std::fs::remove_dir_all(d).unwrap();
}

/// The fixtures and goldens are byte-stable: drawn again in headless Chromium, every file is identical.
#[test]
#[ignore]
fn fixtures_are_byte_stable() {
    let d = scratch("fx");
    let repo = std::env::var("FREESERIES_REPO").unwrap_or(".".into());
    tool(&[
        "tools/oled-glyphs/fixtures.mjs",
        &repo,
        "tools/oled-glyphs/fonts-raw.json",
        d.to_str().unwrap(),
    ]);
    let mut n = 0;
    for dir in ["", "golden"] {
        for e in std::fs::read_dir(here(&format!("tests/fixtures/oled/{dir}"))).unwrap() {
            let p = e.unwrap().path();
            if p.is_file() {
                let fresh = d.join(dir).join(p.file_name().unwrap());
                assert!(
                    std::fs::read(&p).unwrap() == std::fs::read(&fresh).unwrap_or_default(),
                    "{} differs",
                    p.display()
                );
                n += 1;
            }
        }
    }
    println!("{n} fixture files byte-identical");
    std::fs::remove_dir_all(d).unwrap();
}

/// Debug aid: `OLED_SHOW=<tsv path>:<case index> cargo test --release --test oled_golden show_case -- --ignored --nocapture`
/// prints the frame: `#` lit in both, `W` lit only in the canvas (want), `M` lit only in ours. Needs a full frame
/// (FULL=1 fixtures, or a class other than exact).
#[test]
#[ignore]
fn show_case() {
    let spec = std::env::var("OLED_SHOW").expect("OLED_SHOW=<path>:<index>");
    let (path, i) = spec.rsplit_once(':').unwrap();
    let c = load(Path::new(path)).swap_remove(i.parse::<usize>().unwrap());
    let Want::Frame(want) = &c.want else {
        panic!("hash only: regenerate with FULL=1")
    };
    let mut f = Frame::default();
    render(&c.input, &mut f);
    println!("{} {:?}", c.class, c.input);
    for y in 0..HEIGHT {
        let row: String = (0..WIDTH)
            .map(|x| {
                let k = y * WIDTH + x;
                let w = want[k >> 3] & (0x80 >> (k & 7)) != 0;
                match (w, f.get(x, y)) {
                    (true, true) => '#',
                    (true, false) => 'W',
                    (false, true) => 'M',
                    _ => '.',
                }
            })
            .collect();
        if row.contains(['#', 'W', 'M']) {
            println!("{y:2} {row}");
        }
    }
}

/// Render cost: `cargo test --release --test oled_golden render_time -- --ignored --nocapture`.
#[test]
#[ignore]
fn render_time() {
    let mut f = Frame::default();
    let n = 20_000u32;
    for (name, which) in [
        ("idle", 0),
        ("idle squeezed", 1),
        ("volume", 2),
        ("balance", 3),
        ("strip_report x2", 4),
    ] {
        let t = std::time::Instant::now();
        let mut r = [0u8; 1024];
        for i in 0..n {
            match which {
                0 => idle_frame(
                    &mut f,
                    (i % 24) as u8,
                    (i % 60) as u8,
                    Some((i % 101) as f64 / 100.0),
                    "Bass Boost",
                    ORBIT[i as usize % 8],
                ),
                1 => idle_frame(
                    &mut f,
                    (i % 24) as u8,
                    (i % 60) as u8,
                    Some((i % 101) as f64 / 100.0),
                    "Treble Boost (edited)",
                    ORBIT[i as usize % 8],
                ),
                2 => volume_frame(&mut f, (i % 101) as f64 / 100.0),
                3 => balance_frame(&mut f, (i % 201) as f64 / 100.0 - 1.0, "Game", "Chat"),
                _ => {
                    f.strip_report(0, 64, &[0x06, 0x93], &mut r);
                    f.strip_report(1, 64, &[0x06, 0x93], &mut r);
                }
            }
            std::hint::black_box((&f, &r));
        }
        println!(
            "{name:16} {:7.2} us/frame",
            t.elapsed().as_secs_f64() * 1e6 / n as f64
        );
    }
}
