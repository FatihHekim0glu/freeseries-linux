//! The headset display frames: a one-to-one port of the drawing half of `app/src/screen.ts`
//! (`balanceFrame`, `volumeFrame`, `idleFrame`). The timing half (`useScreen`: 2 s overlays, 10 s
//! hands-on, minute orbit, away) is the policy loop's and only calls these.
//!
//! Text is not rasterised at run time. `oled_font.rs` holds what headless Chromium's 2D canvas drew
//! for Noto Sans (`sans-serif` here) at the sizes `screen.ts` uses: per glyph four quarter-pixel
//! phases, advances and pair kerning in 1/2048 em. A line is laid out in exact integer arithmetic
//! (1/4096 px) and each glyph lands on `floor(4 x + 1/2)` quarter pixels, Skia's subpixel rule.
//! (Why exact arithmetic can match the canvas: at these sizes HarfBuzz's 16.16 advances are whole
//! numbers, `units * size * 32`, and their float32 sums stay below 2^24. The evidence is the fixtures.) Pixels are composited as the canvas does (Skia's 8-bit src-over,
//! `src + ((dst * (256 - src)) >> 8)`) in a scratch coverage buffer and thresholded at > 127, like
//! `screen.ts`. No heap, no locks, no syscalls: the 8 KiB scratch and the 1 KiB `Frame` live on the
//! caller's stack, the tables are `static`.
//!
//! Exact (pixel-identical to the canvas) for: every frame whose text is made of the tables'
//! characters (printable Latin-1, the Windows-1252 additions, the Turkish letters ğĞıİşŞ, ASCII
//! whitespace, and the zero-width characters in `item`), whose idle line fits `maxWidth`, and whose
//! two balance names do not share an inked pixel. Not exact, with measured bounds in NOTES.md:
//! a squeezed idle line (the canvas narrows the glyph shapes, tables only move them), colliding
//! balance names (their partly covered edge pixels composite), other characters (drawn as `?`,
//! where the canvas uses a fallback font), and a presentation selector U+FE0E/U+FE0F right after
//! one of `# * 0-9 © ® ™` (the canvas then draws that character from an emoji or symbol font; we
//! ignore the selector).
//!
//! A frame is `WIDTH * HEIGHT` bits, row by row, most significant bit first: the bytes `screen.ts`
//! hands to `HeadsetApi.draw` and `display_draw` unpacks. `Frame::strip_report` turns it into the
//! feature reports `headset::frames` builds, without allocating.

use super::oled_font::{BOLD_11, BOLD_13, BOLD_30, Font, Glyph, REG_11};
use core::fmt::Write as _;

pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 64;
pub const BYTES: usize = WIDTH * HEIGHT / 8;

/// The same ORBIT `screen.ts` steps through once a minute.
pub const ORBIT: [(i32, i32); 8] = [
    (0, 0),
    (1, 0),
    (2, 1),
    (2, 2),
    (1, 2),
    (0, 2),
    (-1, 1),
    (-1, 0),
];

/// One frame, 1 bit per pixel. `Frame::default()` is the dark frame `screen.ts` sends while away.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame(pub [u8; BYTES]);

impl Default for Frame {
    fn default() -> Self {
        Frame([0; BYTES])
    }
}

impl Frame {
    pub fn as_bytes(&self) -> &[u8; BYTES] {
        &self.0
    }
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.0[(y * WIDTH + x) >> 3] & (0x80 >> (x & 7)) != 0
    }
    /// Binary PBM (P4): the golden-frame format, openable in any image viewer.
    pub fn write_pbm(&self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        write!(out, "P4\n{WIDTH} {HEIGHT}\n")?;
        out.write_all(&self.0)
    }
    /// One feature report of this frame, byte for byte what `headset::frames(oled, pixels)` builds
    /// from the unpacked pixels for `strip_width = oled.strip`, `draw = oled.draw` and
    /// `report.len() = oled.report_length`: `draw`, then x, 0, w, h, then the strip's columns, each
    /// least significant bit first. No allocation; `report` is zeroed first. `strip` counts from 0
    /// (the Nova Pro has 2: `WIDTH.div_ceil(strip_width)`). Panics if `report` is too short for the
    /// strip, as `frames` does.
    pub fn strip_report(&self, strip: usize, strip_width: usize, draw: &[u8], report: &mut [u8]) {
        report.fill(0);
        let x0 = strip * strip_width;
        let w = strip_width.min(WIDTH.saturating_sub(x0));
        report[..draw.len()].copy_from_slice(draw);
        let at = draw.len();
        report[at..at + 4].copy_from_slice(&[x0 as u8, 0, w as u8, HEIGHT as u8]);
        for x in 0..w {
            for y in 0..HEIGHT {
                if self.get(x0 + x, y) {
                    let bit = x * HEIGHT + y;
                    report[at + 4 + bit / 8] |= 1 << (bit % 8);
                }
            }
        }
    }
}

/// The canvas: white on black, 8 bit coverage, composited source-over like Skia.
struct Canvas([u8; WIDTH * HEIGHT]);

impl Canvas {
    fn new() -> Canvas {
        Canvas([0; WIDTH * HEIGHT])
    }
    /// Skia's A8-mask blend of opaque white (`SkBlendARGB32`): `src + (dst * (256 - src)) >> 8`.
    /// Measured in Chromium 159 on 34,043 distinct (dst, src) glyph overlaps: 0 mismatches. A rounded
    /// `dst * (255 - src) / 255` is wrong in 9,068 of them and 26 flip the > 127 threshold.
    fn over(&mut self, x: i32, y: i32, src: u8) {
        if (0..WIDTH as i32).contains(&x) && (0..HEIGHT as i32).contains(&y) {
            let d = &mut self.0[y as usize * WIDTH + x as usize];
            *d = over(*d, src);
        }
    }
    /// `fillRect` with integer coordinates (a negative size extends the other way).
    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let (x0, x1) = if w < 0 {
            (x.saturating_add(w), x)
        } else {
            (x, x.saturating_add(w))
        };
        let (y0, y1) = if h < 0 {
            (y.saturating_add(h), y)
        } else {
            (y, y.saturating_add(h))
        };
        for yy in y0.max(0)..y1.min(HEIGHT as i32) {
            for xx in x0.max(0)..x1.min(WIDTH as i32) {
                self.over(xx, yy, 255);
            }
        }
    }
    /// `screen.ts`: `rgba[i * 4] > 127`, packed row by row, most significant bit first.
    fn threshold(&self, f: &mut Frame) {
        f.0.fill(0);
        for (i, &v) in self.0.iter().enumerate() {
            if v > 127 {
                f.0[i >> 3] |= 0x80 >> (i & 7);
            }
        }
    }
}

/// Skia's src-over of an opaque white source with coverage `src` onto `dst`.
pub(crate) fn over(dst: u8, src: u8) -> u8 {
    (src as u32 + ((dst as u32 * (256 - src as u32)) >> 8)) as u8
}

/// JavaScript `Math.round` (ties toward +infinity; NaN and infinities pass through). Not
/// `(v + 0.5).floor()`: that gives 1 for 0.49999999999999994, where `v + 0.5` rounds up to 1.0.
fn js_round(v: f64) -> f64 {
    let f = v.floor();
    if v - f >= 0.5 { f + 1.0 } else { f }
}

/// Fixed-capacity text for the numbers (no `String`).
struct Buf {
    b: [u8; 24],
    n: usize,
}
impl Buf {
    fn new() -> Buf {
        Buf { b: [0; 24], n: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.b[..self.n]).unwrap_or("")
    }
}
impl core::fmt::Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        if self.n + bytes.len() > self.b.len() {
            return Err(core::fmt::Error);
        }
        self.b[self.n..self.n + bytes.len()].copy_from_slice(bytes);
        self.n += bytes.len();
        Ok(())
    }
}

/// `String(Math.round(v))` for what the frames show (whole numbers well below 1e21). Out of range
/// values saturate instead of overflowing; NaN shows as 0 (the canvas would draw "NaN").
fn write_rounded(b: &mut Buf, v: f64) {
    let _ = write!(b, "{}", js_round(v) as i64);
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
    Right,
}

/// What one character of a `fillText` string becomes in Chromium (probe: evidence/special-chars-probe.txt;
/// every case here is also checked against the canvas in fixtures/zerowidth.tsv).
enum Item {
    Glyph(&'static Glyph),
    /// No width, no ink, and the glyphs either side are not kerned together (as if a zero-width
    /// space stood there).
    Break,
    /// No width, no ink, and invisible to kerning.
    Ignore,
}

fn item(font: &'static Font, c: char) -> Item {
    match c as u32 {
        // The canvas replaces ASCII whitespace (and VT) with spaces.
        0x09..=0x0d => Item::Glyph(find(font, 0x20)),
        0x00 | 0x01 | 0x7f | 0xad | 0x200b | 0xfeff | 0xfffc => Item::Break,
        0x34f | 0x200c | 0x200d | 0x2060..=0x2064 | 0xfe00..=0xfe0f => Item::Ignore,
        // Anything the tables do not hold is drawn as `?`: other C0 and C1 controls (the canvas
        // draws an 8.25 px box), bidi controls, and characters the canvas takes from a fallback font.
        code => Item::Glyph(if code > 0xffff {
            find(font, 0x3f)
        } else {
            find(font, code as u16)
        }),
    }
}

/// The glyph for `code`, else `?` (every font has it; checked by a test).
fn find(font: &'static Font, code: u16) -> &'static Glyph {
    let at = |code: u16| font.glyphs.binary_search_by_key(&code, |g| g.ch).ok();
    &font.glyphs[at(code).or_else(|| at(0x3f)).unwrap_or(0)]
}

fn kern(font: &Font, a: u16, b: u16) -> i64 {
    font.kern
        .binary_search_by_key(&(a, b), |&(x, y, _)| (x, y))
        .map(|i| font.kern[i].2 as i64)
        .unwrap_or(0)
}

/// `toUpperCase()` when asked (one char may become several: 'ß' is "SS"), else unchanged.
fn cased<I: Iterator<Item = char> + Clone>(
    chars: I,
    upper: bool,
) -> impl Iterator<Item = char> + Clone {
    chars.flat_map(move |c| {
        let (a, b) = if upper {
            (Some(c.to_uppercase()), None)
        } else {
            (None, Some(c))
        };
        a.into_iter().flatten().chain(b)
    })
}

/// `fillText` in white with `textBaseline = "top"`: the line's top at `y`, anchored at `x` by
/// `align`, and `maxWidth` honoured by moving the glyphs closer (the canvas also squashes them,
/// which tables cannot do: text wider than `max_width` is not exact). `(dx, dy)` is the canvas
/// translation.
#[allow(clippy::too_many_arguments)]
fn text<I: Iterator<Item = char> + Clone>(
    cv: &mut Canvas,
    font: &'static Font,
    chars: I,
    upper: bool,
    x: i32,
    y: i32,
    align: Align,
    max_width: Option<i32>,
    (dx, dy): (i32, i32),
) {
    let size = font.size as i64;
    let chars = cased(chars, upper);
    // Pass 1: the width in 1/2048 px (units * size).
    let mut total: i64 = 0;
    let mut prev: Option<u16> = None;
    for c in chars.clone() {
        match item(font, c) {
            Item::Glyph(g) => {
                if let Some(p) = prev {
                    total += kern(font, p, g.ch) * size;
                }
                total += g.adv as i64 * size;
                prev = Some(g.ch);
            }
            Item::Break => prev = None,
            Item::Ignore => {}
        }
    }
    let squeeze = max_width
        .filter(|&m| total > m as i64 * 2048)
        .map(|m| m as f64 * 2048.0 / total as f64);
    let shown = max_width
        .filter(|_| squeeze.is_some())
        .map_or(total, |m| m as i64 * 2048);
    // The pen start in 1/4096 px.
    let start: i64 = match align {
        Align::Left => x as i64 * 4096,
        Align::Center => x as i64 * 4096 - shown,
        Align::Right => x as i64 * 4096 - 2 * shown,
    };
    let mut pen: i64 = 0; // 1/2048 px from the line's own start
    let mut prev: Option<u16> = None;
    for c in chars {
        let g = match item(font, c) {
            Item::Glyph(g) => g,
            Item::Break => {
                prev = None;
                continue;
            }
            Item::Ignore => continue,
        };
        if let Some(p) = prev {
            pen += kern(font, p, g.ch) * size;
        }
        let pos = match squeeze {
            None => start + 2 * pen,
            Some(s) => start + (2.0 * pen as f64 * s).round() as i64,
        };
        let q = (pos + 512).div_euclid(1024); // quarter pixels: Skia's subpixel rounding
        let phase = (q & 3) as usize;
        let (ix, iy) = ((q >> 2) as i32 + dx, y + dy);
        let shape = &g.shapes[phase];
        for i in 0..shape.w as usize * shape.h as usize {
            if font.bits[shape.off as usize + (i >> 3)] & (0x80 >> (i & 7)) != 0 {
                cv.over(
                    ix + shape.x as i32 + (i % shape.w as usize) as i32,
                    iy + shape.y as i32 + (i / shape.w as usize) as i32,
                    255,
                );
            }
        }
        let first = font
            .weak
            .partition_point(|w| (w.0, w.1) < (g.ch, phase as u8));
        for w in font.weak[first..]
            .iter()
            .take_while(|w| (w.0, w.1) == (g.ch, phase as u8))
        {
            cv.over(ix + w.2 as i32, iy + w.3 as i32, w.4);
        }
        pen += g.adv as i64 * size;
        prev = Some(g.ch);
    }
}

/// The two names, a track, and a knob where the dial stands. `balance` runs -1..1.
/// (Names that together are wider than the display overlap, as they do in the canvas.)
pub fn balance_frame(f: &mut Frame, balance: f64, left: &str, right: &str) {
    let mut cv = Canvas::new();
    let (w, h) = (WIDTH as i32, HEIGHT as i32);
    text(
        &mut cv,
        &BOLD_13,
        left.chars(),
        true,
        2,
        6,
        Align::Left,
        None,
        (0, 0),
    );
    text(
        &mut cv,
        &BOLD_13,
        right.chars(),
        true,
        w - 2,
        6,
        Align::Right,
        None,
        (0, 0),
    );
    let (track, y) = (w - 16, js_round(h as f64 * 0.62) as i32);
    cv.fill_rect(8, y, track, 2);
    cv.fill_rect(8 + track / 2 - 1, y - 5, 2, 12); // the middle
    let knob = js_round(8.0 + ((balance + 1.0) / 2.0) * track as f64);
    if knob.is_finite() {
        // the canvas ignores a fillRect with a non-finite argument
        cv.fill_rect((knob as i32).saturating_sub(4), y - 9, 8, 20);
    }
    cv.threshold(f);
}

/// The volume as a number and a bar. `volume` runs 0..1.
pub fn volume_frame(f: &mut Frame, volume: f64) {
    let mut cv = Canvas::new();
    let (w, h) = (WIDTH as i32, HEIGHT as i32);
    text(
        &mut cv,
        &BOLD_11,
        "VOLUME".chars(),
        false,
        4,
        4,
        Align::Left,
        None,
        (0, 0),
    );
    let mut n = Buf::new();
    write_rounded(&mut n, volume * 100.0);
    text(
        &mut cv,
        &BOLD_30,
        n.as_str().chars(),
        false,
        w - 4,
        2,
        Align::Right,
        None,
        (0, 0),
    );
    // strokeRect(4.5, h - 18.5, w - 9, 12): a 1 px outline on columns 4 and w-5, rows h-19 and h-7.
    let (x0, x1, y0, y1) = (4, 4 + (w - 9), h - 19, h - 19 + 12);
    cv.fill_rect(x0, y0, w - 9 + 1, 1);
    cv.fill_rect(x0, y1, w - 9 + 1, 1);
    cv.fill_rect(x0, y0, 1, 13);
    cv.fill_rect(x1, y0, 1, 13);
    let bar = js_round((w - 14) as f64 * volume);
    if bar.is_finite() {
        cv.fill_rect(7, h - 16, bar as i32, 7);
    }
    cv.threshold(f);
}

/// The time, and underneath what the headset and the main channel are up to. `offset` is the
/// burn-in orbit step (`ORBIT`); everything stays 3 px clear of the edges so it can move.
/// `hour`/`minute` are local time, drawn `HH:MM` (what `toLocaleTimeString([], {hour: "2-digit",
/// minute: "2-digit", hour12: false})` gives in an English locale: "00:05" at midnight).
/// `battery` is `Some` only while the headset is online, as in `screen.ts`.
pub fn idle_frame(
    f: &mut Frame,
    hour: u8,
    minute: u8,
    battery: Option<f64>,
    sound: &str,
    offset: (i32, i32),
) {
    let mut cv = Canvas::new();
    let w = WIDTH as i32;
    let mut t = Buf::new();
    let _ = write!(t, "{:02}:{:02}", hour, minute);
    text(
        &mut cv,
        &BOLD_30,
        t.as_str().chars(),
        false,
        w / 2,
        6,
        Align::Center,
        None,
        offset,
    );
    let mut b = Buf::new();
    if let Some(v) = battery {
        write_rounded(&mut b, v * 100.0);
        let _ = b.write_str("%");
    }
    let sep = if battery.is_some() && !sound.is_empty() {
        "  "
    } else {
        ""
    };
    let line = b.as_str().chars().chain(sep.chars()).chain(sound.chars());
    text(
        &mut cv,
        &REG_11,
        line,
        false,
        w / 2,
        46,
        Align::Center,
        Some(w - 8),
        offset,
    );
    cv.threshold(f);
}

// ---------------------------------------------------------------------------------------------------
// The timing half: `useScreen` of app/src/screen.ts (plan §10, §15 area `screen`).
//
// `Machine` is the pure part, driven by a clock the caller passes in (tests use a fake one). It is the
// React effect and its timer in one: `step` runs the effect when one of its dependencies changed, and
// otherwise the timer when it is due, and says what the display should get. The daemon glue is below it.

use super::dial::Overlay;
use super::settings::ScreenMode;

/// The overlay (balance or volume) stays this long after the knob stopped (`OVERLAY_MS`).
pub const OVERLAY_MS: i64 = 2000;
/// Someone is in the device's own menu: it keeps its screen this long (`HANDS_ON_MS`).
pub const HANDS_ON_MS: i64 = 10_000;

/// Now, for one `step`. `ms` is a monotonic clock (the overlays, the hands-on time and the timer are
/// counted on it, so a step of the system clock cannot stretch them; `CLOCK_BOOTTIME` in the daemon).
/// `wall_ms` is the epoch time: the orbit step and the minute edge are counted on it, and the local
/// hour and minute the idle frame draws come with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    pub ms: u64,
    pub wall_ms: u64,
    pub hour: u8,
    pub minute: u8,
}

/// What `useScreen` reads (its props, with `state` unpacked).
#[derive(Debug, Clone)]
pub struct Inputs<'a> {
    /// The headset has a display of ours and we may write to it (`features?.display`, and owner access).
    pub live: bool,
    pub mode: ScreenMode,
    pub shift: bool,
    /// `settings.idleMinutes`; 0 (or less) never goes dark.
    pub idle_minutes: f64,
    pub dial: Option<(f32, f32)>,
    pub activity: u32,
    pub volume: Option<f32>,
    pub battery: Option<f32>,
    pub online: bool,
    /// `dialOn && displayOn && second ? { value: balance, left: "Game", right: second } : null`.
    pub balance: Option<Overlay<'a>>,
    /// The main channel's preset name.
    pub sound: &'a str,
    /// No input for `idle_minutes` (the daemon asks `idle.rs`; the UI polled every 30 s instead).
    pub away: bool,
}

/// What the display should do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Out {
    Nothing,
    /// Give the display back to the device (`releaseDisplay`).
    Release,
    /// Show the frame that `step` wrote into the caller's buffer (`draw`).
    Draw,
}

/// The effect's dependency list: React runs the effect when one of these changed.
#[derive(Debug, Clone, PartialEq)]
struct Deps {
    live: bool,
    mode: ScreenMode,
    shift: bool,
    idle_minutes: u64,
    dial: Option<(u32, u32)>,
    activity: u32,
    volume: Option<u32>,
    balance: Option<u64>,
    sound: String,
    battery: Option<u32>,
    online: bool,
    away: bool,
}

impl Deps {
    fn of(i: &Inputs) -> Deps {
        Deps {
            live: i.live,
            mode: i.mode,
            shift: i.shift,
            idle_minutes: i.idle_minutes.to_bits(),
            dial: i.dial.map(|(a, b)| (a.to_bits(), b.to_bits())),
            activity: i.activity,
            volume: i.volume.map(f32::to_bits),
            balance: i.balance.as_ref().map(|b| b.value.to_bits()),
            sound: i.sound.to_owned(),
            battery: i.battery.map(f32::to_bits),
            online: i.online,
            away: i.away,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Released,
    Frame,
}

/// A time long before any `Clock::ms` (the daemon's clock starts at boot, so 0 is not "long ago").
const NEVER: i64 = i64::MIN / 2;

/// `useScreen`'s `seen` ref and its timer.
pub struct Machine {
    deps: Option<Deps>,
    /// `seen.dial`: `None` is the initial "" (the first value is not a change).
    dial: Option<Option<(u32, u32)>>,
    volume: Option<u32>,
    activity: u32,
    dial_at: i64,
    volume_at: i64,
    hands_on_at: i64,
    sent: Option<Sent>,
    /// The frame last sent (`seen.sent`), to skip a repeat.
    last: Option<Frame>,
    /// When `step` wants to run again (`Clock::ms`).
    timer: Option<u64>,
}

impl Default for Machine {
    fn default() -> Machine {
        Machine {
            deps: None,
            dial: None,
            volume: None,
            activity: 0,
            dial_at: NEVER,
            volume_at: NEVER,
            hands_on_at: NEVER,
            sent: None,
            last: None,
            timer: None,
        }
    }
}

impl Machine {
    pub fn new() -> Machine {
        Machine::default()
    }

    /// When the next timer look is due (`Clock::ms`); `None`: nothing to wait for.
    pub fn deadline(&self) -> Option<u64> {
        self.timer
    }

    /// The last send failed: send again at the next look even if nothing changed (`s.sent = undefined`).
    pub fn failed(&mut self) {
        self.sent = None;
        self.last = None;
    }

    /// Runs the effect if a dependency changed, else the timer if it is due; draws into `frame` when it
    /// returns `Out::Draw`.
    pub fn step(&mut self, c: Clock, i: &Inputs, frame: &mut Frame) -> Out {
        let deps = Deps::of(i);
        let changed = self.deps.as_ref() != Some(&deps);
        let due = self.timer.is_some_and(|t| c.ms >= t);
        self.deps = Some(deps);
        if !i.live {
            // `if (!size) return`: the cleanup stopped the timer. A headset that comes back (or another
            // one) gets what it needs again, even a frame equal to the last one.
            self.timer = None;
            self.sent = None;
            self.last = None;
            return Out::Nothing;
        }
        if !changed && !due {
            return Out::Nothing;
        }
        let now = c.ms as i64;
        if changed {
            let dial = i.dial.map(|(a, b)| (a.to_bits(), b.to_bits()));
            if self.dial.is_some_and(|d| d != dial) {
                self.dial_at = now;
            }
            self.dial = Some(dial);
            let volume = i.volume.map(f32::to_bits);
            if volume != self.volume && volume.is_some() {
                self.volume_at = now;
            }
            self.volume = volume;
            if i.activity != self.activity {
                self.hands_on_at = now;
            }
            self.activity = i.activity;
        }
        self.render(c, i, frame)
    }

    fn render(&mut self, c: Clock, i: &Inputs, frame: &mut Frame) -> Out {
        let at = c.ms as i64;
        let stock = i.mode == ScreenMode::Stock;
        enum Want<'a> {
            Balance(&'a Overlay<'a>),
            Volume(f32),
            Released,
            Dark,
            Idle,
        }
        let want = if let Some(b) = i.balance.as_ref()
            && at - self.dial_at < OVERLAY_MS
            && self.dial_at >= self.volume_at
        {
            Want::Balance(b)
        } else if let Some(v) = i.volume
            && !stock
            && at - self.volume_at < OVERLAY_MS
        {
            Want::Volume(v) // in its own mode the device shows its own
        } else if stock || at - self.hands_on_at < HANDS_ON_MS {
            Want::Released
        } else if i.mode == ScreenMode::Off || i.away {
            Want::Dark
        } else {
            Want::Idle
        };
        let idle = matches!(want, Want::Idle);
        let out = match want {
            Want::Released if self.sent == Some(Sent::Released) => Out::Nothing,
            Want::Released => {
                self.sent = Some(Sent::Released);
                self.last = None;
                Out::Release
            }
            other => {
                match other {
                    Want::Balance(b) => balance_frame(frame, b.value, b.left, b.right),
                    Want::Volume(v) => volume_frame(frame, v as f64),
                    Want::Dark => *frame = Frame::default(),
                    _ => {
                        let orbit = if i.shift {
                            ORBIT[((c.wall_ms / 60_000) % ORBIT.len() as u64) as usize]
                        } else {
                            (0, 0)
                        };
                        let battery = if i.online {
                            i.battery.map(f64::from)
                        } else {
                            None
                        };
                        idle_frame(frame, c.hour, c.minute, battery, i.sound, orbit);
                    }
                }
                if self.sent == Some(Sent::Frame) && self.last.as_ref() == Some(&*frame) {
                    Out::Nothing
                } else {
                    self.sent = Some(Sent::Frame);
                    self.last = Some(frame.clone());
                    Out::Draw
                }
            }
        };
        // Next look: when an overlay or the hands-on time runs out, and at the next minute while our idle
        // screen is up (it moves one orbit step a minute). The UI also looked every 30 s for "away"; the
        // daemon hears of it (`Inputs::away` is a dependency) and need not.
        let mut wait = i64::MAX;
        let mut take = |ms: i64| {
            if ms > 0 {
                wait = wait.min(ms);
            }
        };
        if idle {
            take(60_000 - (c.wall_ms % 60_000) as i64 + 50);
        }
        take(OVERLAY_MS - (at - self.dial_at));
        take(OVERLAY_MS - (at - self.volume_at));
        take(HANDS_ON_MS - (at - self.hands_on_at));
        self.timer = (wait != i64::MAX).then(|| (at + wait) as u64);
        out
    }
}

// ---------------------------------------------------------------------------------------------------
// The daemon side.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::plan;
use super::settings;
use crate::daemon::{Daemon, try_cx};
use crate::hid::Access;
use crate::pw::loopguard;
use crate::pw::registry::lock;

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
///
/// Stays false like `dial::OWNED`: the window still runs `useScreen` until the integrator moves the
/// areas together. While false, [`start`] does nothing unless [`FORCE_ENV`] is set.
pub const OWNED: bool = false;

/// Environment switch that runs the area in the daemon although [`OWNED`] is false (sandbox tests).
pub const FORCE_ENV: &str = "FREESERIES_SCREEN_FORCE";

fn enabled() -> bool {
    OWNED || std::env::var_os(FORCE_ENV).is_some()
}

struct Runtime {
    machine: Machine,
    /// The model whose display size `live` was last decided for.
    model: Option<&'static str>,
    /// That model's display is the 128x64 one this renderer draws.
    has_display: bool,
    /// `channels[1].label`, kept up to date by graph and settings changes.
    second: Option<String>,
    /// The idle watch we asked `idle.rs` for, and how often that failed.
    watch: WatchState,
    /// `live` and `away` as of the last look: a change of either is a reason to step.
    live: bool,
    away: bool,
}

/// Longest retry gap after failures of the idle watch (the same 30 s doubling to 10 min that
/// `idle::query` uses; its table is private to `idle.rs`).
const WATCH_RETRY: Duration = Duration::from_secs(30);
const WATCH_RETRY_MAX: Duration = Duration::from_secs(600);

fn watch_retry_after(failures: u32) -> Duration {
    WATCH_RETRY
        .saturating_mul(1u32 << failures.saturating_sub(1).min(5))
        .min(WATCH_RETRY_MAX)
}

/// The idle threshold to watch for: only while our own screen can go dark because the user is away
/// (`Ours`: in `Off` it is dark whatever the user does, in `Stock` it is not ours; plan 11.7 says "not
/// stock", this is the recorded deviation). A minutes value too large for a `Duration` never goes dark.
pub fn want_watch(live: bool, mode: settings::ScreenMode, minutes: f64) -> Option<Duration> {
    if !(live && mode == settings::ScreenMode::Ours && minutes > 0.0) {
        return None;
    }
    Duration::try_from_secs_f64(minutes * 60.0).ok()
}

/// What to do with the idle watch at this look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchAct {
    Keep,
    Disarm,
    Arm(Duration),
}

/// The watch we last got `idle.rs` to arm, and the failures since.
#[derive(Debug, Default)]
pub struct WatchState {
    armed: Option<Duration>,
    failures: u32,
    failed_at: Option<Instant>,
}

impl WatchState {
    /// Decides from `idle::watching()` (not from what we asked for last time: `idle.rs` retires a watch
    /// whose connection broke) and the retry backoff.
    pub fn act(&self, want: Option<Duration>, active: bool, now: Instant) -> WatchAct {
        match want {
            None if self.armed.is_some() => WatchAct::Disarm,
            None => WatchAct::Keep,
            Some(t) if self.armed == Some(t) && active => WatchAct::Keep,
            Some(t) if self.retry_at().is_none_or(|at| now >= at) => WatchAct::Arm(t),
            Some(_) => WatchAct::Keep,
        }
    }

    /// `act`'s answer was carried out; `Err` means `idle::set_watch` failed. Returns whether this is the
    /// first failure of a streak.
    pub fn done(&mut self, act: WatchAct, ok: bool, now: Instant) -> bool {
        if ok {
            self.armed = match act {
                WatchAct::Arm(t) => Some(t),
                _ => None,
            };
            self.failures = 0;
            self.failed_at = None;
            return false;
        }
        self.failed_at = Some(now);
        self.failures = self.failures.saturating_add(1);
        self.failures == 1
    }

    /// When a failed arm may be tried again.
    pub fn retry_at(&self) -> Option<Instant> {
        self.failed_at.map(|t| t + watch_retry_after(self.failures))
    }
}

/// The per-look decision from what was read: the new `away` and whether the machine steps.
/// `idle_secs` is `idle::seconds()` (0 with no watch).
pub fn look(
    prev_live: bool,
    prev_away: bool,
    live: bool,
    want: Option<Duration>,
    idle_secs: u64,
    dirty: bool,
    due: bool,
) -> (bool, bool) {
    let away = want.is_some_and(|t| idle_secs >= t.as_secs());
    // Most wakeups (PipeWire events, D-Bus) change nothing we show: step only when something we read
    // changed (a state or settings change), the timer is due, or `live` or `away` flipped on their own
    // (an access change that leaves the state JSON as it was, an idle transition).
    (away, dirty || due || prev_live != live || prev_away != away)
}

thread_local! {
    static RT: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    static DIRTY: Cell<bool> = const { Cell::new(true) };
    static CHANNELS_DIRTY: Cell<bool> = const { Cell::new(true) };
}

fn mark() {
    DIRTY.with(|d| d.set(true));
}

/// Monotonic milliseconds (`CLOCK_BOOTTIME`: counts across suspend, never steps).
fn mono_ms() -> u64 {
    // SAFETY: clock_gettime only writes the timespec we pass.
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Local hour and minute of an epoch time.
fn local_hm(ms: u64) -> (u8, u8) {
    let t = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r only writes the tm we pass; an all-zero tm is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    (tm.tm_hour as u8, tm.tm_min as u8)
}

/// Start-up (plan §4 step 6, called by `policy::start`): from now on the daemon keeps the headset's
/// display showing the right thing.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    // Register first, then read (as the dial policy does): a state emitted in between reaches the
    // callback, which marks the area from the main loop.
    let main = cx.main.clone();
    crate::headset_host::on_state(move |_| {
        main.post(mark);
    });
    RT.with(|r| {
        *r.borrow_mut() = Some(Runtime {
            machine: Machine::new(),
            model: None,
            has_display: false,
            second: None,
            watch: WatchState::default(),
            live: false,
            away: false,
        })
    });
    settings::on_change(|_| {
        mark();
        CHANNELS_DIRTY.with(|d| d.set(true));
    });
    let graph = cx.pw.graph.clone();
    cx.pw.observe(move |ev| {
        if crate::pw::backend::outputs_may_have_changed(ev, &graph) {
            CHANNELS_DIRTY.with(|d| d.set(true));
            mark();
        }
    });
    cx.on_iteration(|| {
        let cx = try_cx()?;
        tick(&cx)
    });
    Ok(())
}

/// After every loop iteration: look at the world, step the machine, send what it says.
fn tick(cx: &Rc<Daemon>) -> Option<Instant> {
    let watched = settings::with(|s| (s.screen.mode, s.screen.idle_minutes))?;
    let state = crate::headset_host::state();
    let handle = crate::headset_host::handle();
    let owner = crate::headset_host::access() == Access::Owner;
    let c_ms = mono_ms();
    let wall_ms = now_ms();
    RT.with(|r| {
        let mut r = r.borrow_mut();
        let rt = r.as_mut()?;
        // A new model: does it have a display of the size we draw?
        if rt.model != state.model {
            rt.model = state.model;
            rt.has_display = state.model.is_some()
                && handle
                    .as_ref()
                    .and_then(|h| h.features())
                    .and_then(|f| f.display)
                    == Some((WIDTH, HEIGHT));
        }
        let live = rt.has_display && owner;
        // `away` is a dependency, so it must be current at every look: keep one idle watch, with the
        // threshold, while our own screen could go dark.
        let (mode, minutes) = watched;
        let want = want_watch(live, mode, minutes);
        let now = Instant::now();
        let act = rt.watch.act(want, crate::idle::watching(), now);
        if act != WatchAct::Keep {
            let res = crate::idle::set_watch(match act {
                WatchAct::Arm(t) => Some(t),
                _ => None,
            });
            let first = rt.watch.done(act, res.is_ok(), now);
            if let Err(e) = res {
                // Only the first failure of a streak is news; the retry backs off.
                if first {
                    log::info!("screen: {e}; the display never goes dark for idling");
                } else {
                    log::debug!("screen: {e}; the display never goes dark for idling");
                }
            }
        }
        if live && CHANNELS_DIRTY.with(|d| d.replace(false)) {
            rt.second = second_label(cx);
        }
        let due = rt.machine.deadline().is_some_and(|t| c_ms >= t);
        let (away, step) = look(
            rt.live,
            rt.away,
            live,
            want,
            crate::idle::seconds(),
            DIRTY.with(|d| d.replace(false)),
            due,
        );
        rt.live = live;
        rt.away = away;
        if !step {
            return next_look(&rt.machine, &rt.watch, want, c_ms, now);
        }
        let (hour, minute) = local_hm(c_ms);
        let clock = Clock {
            ms: c_ms,
            wall_ms,
            hour,
            minute,
        };
        let mut frame = Frame::default();
        let out = settings::with(|s| {
            let balance = (s.dial && s.display)
                .then_some(rt.second.as_deref())
                .flatten()
                .map(|right| Overlay {
                    value: s.balance,
                    left: "Game",
                    right,
                });
            let sound = s
                .channels
                .get("main")
                .unwrap_or(plan::default_channel())
                .preset_name
                .as_str();
            rt.machine.step(
                clock,
                &Inputs {
                    live,
                    mode: s.screen.mode,
                    shift: s.screen.shift,
                    idle_minutes: s.screen.idle_minutes,
                    dial: state.dial,
                    activity: state.activity,
                    volume: state.volume,
                    battery: state.battery,
                    online: state.online == Some(true),
                    balance,
                    sound,
                    away: rt.away,
                },
                &mut frame,
            )
        })?;
        if let Some(h) = handle.as_ref() {
            let sent = match out {
                Out::Nothing => Ok(()),
                Out::Release => h.release_display(),
                Out::Draw => h.draw(&pixels(&frame)),
            };
            if let Err(e) = sent {
                log::debug!("screen: {e}");
                rt.machine.failed();
            }
        }
        next_look(&rt.machine, &rt.watch, want, c_ms, Instant::now())
    })
}

/// When the loop should come back: the machine's timer, or the retry of a failed idle watch.
fn next_look(
    m: &Machine,
    w: &WatchState,
    want: Option<Duration>,
    mono: u64,
    now: Instant,
) -> Option<Instant> {
    let timer = m
        .deadline()
        .map(|t| now + Duration::from_millis(t.saturating_sub(mono)));
    let retry = want.and(w.retry_at());
    [timer, retry].into_iter().flatten().min()
}

/// A frame as `Headset::draw` takes it: one `bool` per pixel, row by row (`display_draw` unpacks the
/// UI's bytes the same way).
fn pixels(f: &Frame) -> Vec<bool> {
    (0..WIDTH * HEIGHT)
        .map(|i| f.get(i % WIDTH, i / WIDTH))
        .collect()
}

/// `channels[1]?.label`, as `dial::overlay` reads it.
fn second_label(cx: &Daemon) -> Option<String> {
    let source = settings::with(|s| s.source.clone()).flatten();
    let devices = loopguard::outputs(&lock(&cx.pw.graph));
    plan::channels(&devices, source.as_deref())
        .get(1)
        .map(|c| c.label.clone())
        .filter(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    #[test]
    fn js_round_is_math_round() {
        // Expected values are what `Math.round` returns in Node 22 / Chromium (-0 prints as 0).
        for (v, want) in [
            (0.49999999999999994, 0.0),
            (0.5, 1.0),
            (-0.5, 0.0),
            (2.5, 3.0),
            (-2.5, -2.0),
            (28.499999999999996, 28.0),
            (99.5, 100.0),
            (-0.0, 0.0),
            (-0.4, 0.0),
        ] {
            assert_eq!(super::js_round(v), want, "Math.round({v})");
        }
        assert!(super::js_round(f64::NAN).is_nan());
        assert_eq!(super::js_round(f64::INFINITY), f64::INFINITY);
    }

    /// The facts tools/oled-glyphs/overlap.mjs relies on, over every (dst, src) pair.
    #[test]
    fn src_over_facts_the_weak_pixel_analysis_relies_on() {
        for d in 0..=255u8 {
            for s in 0..=255u8 {
                let r = super::over(d, s);
                assert!(r >= d && r >= s, "never darker than either input");
                if s < 255 {
                    assert!(super::over(d, s + 1) >= r, "non-decreasing in src");
                }
                if d < 255 {
                    assert!(super::over(d + 1, s) >= r, "non-decreasing in dst");
                }
                if d > 127 || s > 127 {
                    assert!(r > 127, "a lit pixel stays lit, a strong source lights it");
                    // so a strong source can be stored as 255 without changing any threshold
                    assert_eq!(super::over(d, if s > 127 { 255 } else { s }) > 127, r > 127);
                }
            }
        }
    }
}
