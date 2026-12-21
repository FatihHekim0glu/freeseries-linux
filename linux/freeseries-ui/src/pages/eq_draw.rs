//! Pixel drawing of the EQ graph into two RGBA layers (no allocation per frame: every buffer is kept and reused).
//! Layer "curve": grid, the band in hand, the correction curve, the response, the handles. Layer "spectrum": the live
//! analyser, drawn over the plot area only. Both are `SharedPixelBuffer`s shown by Slint `Image`s; EqGraph.tsx is the
//! reference for every colour, width and formula. Coordinates are logical pixels times `scale`.
use super::eq_math::*;
use slint::{Rgba8Pixel, SharedPixelBuffer};

pub const PAD_L: f64 = 36.0;
pub const PAD_R: f64 = 14.0;
pub const PAD_T: f64 = 14.0;
pub const PAD_B: f64 = 24.0;
pub const FREQ_POINTS: usize = 240;
const INK: [u8; 3] = [237, 237, 238];
const SURFACE: [u8; 3] = [0x17, 0x18, 0x1b];
const FAINT: [u8; 3] = [0x85, 0x87, 0x8d];

const TILT_DB_PER_OCTAVE: f64 = 4.5;
const ANALYSER_TOP_DB: f64 = -12.0;
const ANALYSER_BOTTOM_DB: f64 = -84.0;
pub const RELEASE_DB_PER_S: f64 = 27.0;

pub struct Layer {
    pub w: u32,
    pub h: u32,
    pub buf: SharedPixelBuffer<Rgba8Pixel>,
}
impl Layer {
    pub fn new(w: u32, h: u32) -> Layer {
        Layer { w, h, buf: SharedPixelBuffer::new(w.max(1), h.max(1)) }
    }
    pub fn image(&self) -> slint::Image {
        slint::Image::from_rgba8(self.buf.clone())
    }
}

/// Geometry of the graph in logical pixels.
#[derive(Clone, Copy, Default)]
pub struct Geo {
    pub w: f64,
    pub h: f64,
}
impl Geo {
    pub fn plot_w(&self) -> f64 {
        (self.w - PAD_L - PAD_R).max(1.0)
    }
    pub fn plot_h(&self) -> f64 {
        (self.h - PAD_T - PAD_B).max(1.0)
    }
    pub fn x(&self, hz: f64) -> f64 {
        PAD_L + (hz / F_MIN).ln() / (F_MAX / F_MIN).ln() * self.plot_w()
    }
    pub fn y(&self, db: f64) -> f64 {
        PAD_T + (0.5 - clamp(db, -DB_RANGE, DB_RANGE) / (2.0 * DB_RANGE)) * self.plot_h()
    }
    pub fn hz_at(&self, px: f64) -> f64 {
        F_MIN * (F_MAX / F_MIN).powf(clamp((px - PAD_L) / self.plot_w(), 0.0, 1.0))
    }
    pub fn db_at(&self, py: f64) -> f64 {
        (0.5 - clamp((py - PAD_T) / self.plot_h(), 0.0, 1.0)) * 2.0 * DB_RANGE
    }
}

/// Reused memory of the drawing code.
#[derive(Default)]
pub struct Scratch {
    freqs: Vec<(f64, f64, f64)>, // hz, cos w, cos 2w
    verts: Vec<(f32, f32)>,
    cols: Vec<f32>,
    gains: Vec<f64>,
    pts: Vec<(f32, f32)>,
    tops: Vec<f32>,
}
impl Scratch {
    fn ensure_freqs(&mut self) {
        if self.freqs.is_empty() {
            self.freqs = frequencies(FREQ_POINTS).into_iter().map(|hz| (hz, cos_pair(hz).0, cos_pair(hz).1)).collect();
        }
    }
}

struct Surf<'a> {
    px: &'a mut [Rgba8Pixel],
    w: i32,
    h: i32,
}
impl Surf<'_> {
    #[inline]
    fn put(&mut self, x: i32, y: i32, c: [u8; 3], a: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[(y * self.w + x) as usize];
        if p.a == 0 {
            *p = Rgba8Pixel { r: c[0], g: c[1], b: c[2], a: (a * 255.0 + 0.5) as u8 };
            return;
        }
        let da = p.a as f32 / 255.0;
        let oa = a + da * (1.0 - a);
        let m = |s: u8, d: u8| ((s as f32 * a + d as f32 * da * (1.0 - a)) / oa + 0.5) as u8;
        *p = Rgba8Pixel { r: m(c[0], p.r), g: m(c[1], p.g), b: m(c[2], p.b), a: (oa * 255.0 + 0.5) as u8 };
    }
    fn vline(&mut self, x: i32, y0: i32, y1: i32, wpx: i32, c: [u8; 3], a: f32) {
        for xx in x..x + wpx {
            for y in y0..y1 {
                self.put(xx, y, c, a);
            }
        }
    }
    fn hline(&mut self, y: i32, x0: i32, x1: i32, hpx: i32, c: [u8; 3], a: f32) {
        for yy in y..y + hpx {
            for x in x0..x1 {
                self.put(x, yy, c, a);
            }
        }
    }
}

/// y of the polyline `verts` (x increasing) at x0, x0+1, ..., x0+n-1 into `out`.
fn sample(verts: &[(f32, f32)], x0: i32, n: usize, out: &mut Vec<f32>) {
    out.clear();
    let mut j = 0;
    for i in 0..n {
        let x = (x0 + i as i32) as f32;
        while j + 2 < verts.len() && verts[j + 1].0 < x {
            j += 1;
        }
        let ((xa, ya), (xb, yb)) = (verts[j], verts[j + 1]);
        let t = if xb > xa { ((x - xa) / (xb - xa)).clamp(0.0, 1.0) } else { 0.0 };
        out.push(ya + (yb - ya) * t);
    }
}

/// A line of `thick` device pixels along the sampled curve, optionally dashed (on, off in device pixels).
fn stroke(s: &mut Surf, ys: &[f32], x0: i32, thick: f32, dash: Option<(f32, f32)>, c: [u8; 3], alpha: f32) {
    let hw = thick / 2.0;
    let mut len = 0.0f32;
    for i in 0..ys.len().saturating_sub(1) {
        let (ya, yb) = (ys[i], ys[i + 1]);
        len += (1.0 + (yb - ya) * (yb - ya)).sqrt();
        if let Some((on, off)) = dash
            && len % (on + off) >= on
        {
            continue;
        }
        let (lo, hi) = (ya.min(yb) - hw, ya.max(yb) + hw);
        for r in lo.floor() as i32..hi.ceil() as i32 {
            let cov = ((r + 1) as f32).min(hi) - (r as f32).max(lo);
            s.put(x0 + i as i32, r, c, alpha * cov.clamp(0.0, 1.0));
        }
    }
}

/// Fills between the curve (centre of each column) and the horizontal line `yref`.
fn fill_to(s: &mut Surf, ys: &[f32], x0: i32, yref: f32, c: [u8; 3], alpha: f32) {
    for i in 0..ys.len().saturating_sub(1) {
        let yc = (ys[i] + ys[i + 1]) / 2.0;
        let (lo, hi) = (yc.min(yref), yc.max(yref));
        for r in lo.floor() as i32..hi.ceil() as i32 {
            let cov = ((r + 1) as f32).min(hi) - (r as f32).max(lo);
            s.put(x0 + i as i32, r, c, alpha * cov.clamp(0.0, 1.0));
        }
    }
}

/// Signed distance to a rounded box of half size `hs` and corner radius `r` around the origin.
#[inline]
fn rbox(px: f32, py: f32, hs: f32, r: f32) -> f32 {
    let (qx, qy) = (px.abs() - (hs - r), py.abs() - (hs - r));
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

/// A rounded square (SVG rect with rx) of `size` x `size` logical px at (cx, cy): fill and a centred stroke.
#[allow(clippy::too_many_arguments)]
fn square(s: &mut Surf, cx: f32, cy: f32, size: f32, rx: f32, fill: Option<([u8; 3], f32)>, line: Option<([u8; 3], f32, f32)>, sc: f32) {
    let (hs, r) = (size / 2.0 * sc, rx * sc);
    let reach = hs + 2.0 * sc + 1.0;
    for y in (cy - reach).floor() as i32..(cy + reach).ceil() as i32 {
        for x in (cx - reach).floor() as i32..(cx + reach).ceil() as i32 {
            let d = rbox(x as f32 + 0.5 - cx, y as f32 + 0.5 - cy, hs, r);
            if let Some((c, a)) = fill {
                s.put(x, y, c, a * (0.5 - d).clamp(0.0, 1.0));
            }
            if let Some((c, a, w)) = line {
                s.put(x, y, c, a * (0.5 - (d.abs() - w * sc / 2.0)).clamp(0.0, 1.0));
            }
        }
    }
}

pub struct View<'a> {
    pub geo: Geo,
    pub scale: f32,
    pub preset: &'a Preset,
    pub base: Option<&'a Preset>,
    pub selected: Option<usize>,
    pub bypass: bool,
    pub accent: [u8; 3],
}

/// Draws the grid, curves and handles into `layer` (cleared first).
pub fn draw_curve(layer: &mut Layer, sc: &mut Scratch, v: &View) {
    sc.ensure_freqs();
    let (w, h) = (layer.w as i32, layer.h as i32);
    let px = layer.buf.make_mut_slice();
    px.fill(Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 });
    let mut s = Surf { px, w, h };
    let k = v.scale;
    let kd = k as f64;
    let geo = v.geo;
    let (left, right) = ((PAD_L * kd) as i32, ((PAD_L + geo.plot_w()) * kd).round() as i32);
    let (top, bottom) = ((PAD_T * kd).round() as i32, ((PAD_T + geo.plot_h()) * kd).round() as i32);
    let line_w = k.round().max(1.0) as i32;

    // Grid: every leading-digit step, decades emphasised; then the dB lines.
    for d in 1..=4 {
        for n in 1..=9 {
            let hz = n as f64 * 10f64.powi(d);
            if hz <= F_MIN || hz >= F_MAX {
                continue;
            }
            let x = (geo.x(hz) * kd).round() as i32;
            let decade = matches!(hz as i64, 100 | 1000 | 10000);
            s.vline(x, top, bottom, line_w, INK, if decade { 0.08 } else { 0.035 });
        }
    }
    for db in [-12.0, -6.0, 0.0, 6.0, 12.0] {
        let y = (geo.y(db) * kd).round() as i32;
        s.hline(y, left, right, line_w, INK, if db == 0.0 { 0.22 } else { 0.08 });
    }

    let x0 = left;
    let n = (right - left).max(1) as usize + 1;
    let y0 = (geo.y(0.0) * kd) as f32;
    let dim = if v.bypass { 0.3 } else { 1.0 };

    // The band in hand: its own curve down to 0 dB.
    if let Some(b) = v.selected.and_then(|i| v.preset.bands.get(i)) {
        let coef = Coef::new(b);
        sc.verts.clear();
        for &(hz, c1, c2) in &sc.freqs {
            sc.verts.push(((geo.x(hz) * kd) as f32, (geo.y(coef.gain_db(c1, c2)) * kd) as f32));
        }
        sample(&sc.verts, x0, n, &mut sc.cols);
        fill_to(&mut s, &sc.cols, x0, y0, v.accent, if v.bypass { 0.05 } else { 0.16 });
    }
    // The correction under the sound: dashed, for reference only.
    if let Some(base) = v.base.filter(|b| !b.bands.is_empty()) {
        curve_verts(sc, base, geo, kd);
        sample(&sc.verts, x0, n, &mut sc.cols);
        stroke(&mut s, &sc.cols, x0, k, Some((3.0 * k, 4.0 * k)), FAINT, 1.0);
    }
    // The response: a wash down to 0 dB and a 2.5 px line.
    curve_verts(sc, v.preset, geo, kd);
    sample(&sc.verts, x0, n, &mut sc.cols);
    fill_to(&mut s, &sc.cols, x0, y0, v.accent, 0.08 * dim);
    if v.bypass {
        stroke(&mut s, &sc.cols, x0, 2.5 * k, Some((4.0 * k, 4.0 * k)), FAINT, 1.0);
    } else {
        stroke(&mut s, &sc.cols, x0, 2.5 * k, None, v.accent, 1.0);
    }
    // Handles, later bands on top.
    for (i, b) in v.preset.bands.iter().enumerate() {
        let (cx, cy) = ((geo.x(b.fc) * kd) as f32, (geo.y(b.gain_db) * kd) as f32);
        let sel = v.selected == Some(i);
        if sel {
            square(&mut s, cx, cy, 22.0, 6.0, Some((v.accent, 0.18 * dim)), Some((v.accent, dim, 1.0)), k);
        }
        let ink = if sel { v.accent } else { INK };
        square(&mut s, cx, cy, 12.0, 3.0, Some((if sel { v.accent } else { SURFACE }, dim)), Some((ink, dim, 1.5)), k);
    }
}

fn curve_verts(sc: &mut Scratch, preset: &Preset, geo: Geo, kd: f64) {
    sc.gains.clear();
    sc.gains.resize(FREQ_POINTS, 0.0);
    for b in &preset.bands {
        let coef = Coef::new(b);
        for (g, &(_, c1, c2)) in sc.gains.iter_mut().zip(&sc.freqs) {
            *g += coef.gain_db(c1, c2);
        }
    }
    sc.verts.clear();
    for (g, &(hz, _, _)) in sc.gains.iter().zip(&sc.freqs) {
        sc.verts.push(((geo.x(hz) * kd) as f32, (geo.y(*g) * kd) as f32));
    }
}

/// Analyser levels held with a release of 27 dB/s (rise at once); `dt` in seconds since the last frame.
pub fn hold(held: &mut Vec<f32>, levels: &[f32], dt: f64) {
    if held.len() != levels.len() {
        held.clear();
        held.resize(levels.len(), ANALYSER_BOTTOM_DB as f32);
    }
    let fall = (RELEASE_DB_PER_S * dt.clamp(0.0, 0.25)) as f32;
    for (h, &l) in held.iter_mut().zip(levels) {
        *h = l.max(*h - fall);
    }
}

/// Draws the analyser into `layer`, which covers the plot area exactly (`pw` x `ph` logical px). Silence draws nothing
/// and returns true.
pub fn draw_spectrum(layer: &mut Layer, sc: &mut Scratch, held: &[f32], pw: f64, ph: f64, scale: f32) -> bool {
    let (w, h) = (layer.w as i32, layer.h as i32);
    let px = layer.buf.make_mut_slice();
    px.fill(Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 });
    let n = held.len();
    if n < 2 {
        return true;
    }
    let k = scale as f64;
    sc.pts.clear();
    let mut silent = true;
    // Points of the analyser (control points of the contour), in device pixels.
    let point = |i: usize| -> (f32, f32, bool) {
        let hz = F_MIN * (F_MAX / F_MIN).powf((i as f64 + 0.5) / n as f64);
        let shown = clamp(held[i] as f64 + TILT_DB_PER_OCTAVE * (hz / 1000.0).log2(), ANALYSER_BOTTOM_DB, ANALYSER_TOP_DB);
        let y = ph - (shown - ANALYSER_BOTTOM_DB) / (ANALYSER_TOP_DB - ANALYSER_BOTTOM_DB) * ph;
        ((pw * (i as f64 + 0.5) / n as f64 * k) as f32, (y * k) as f32, y >= ph - 0.5)
    };
    let (_, y_first, _) = point(0);
    let mut cur = (0.0f32, y_first);
    sc.pts.push(cur);
    for i in 0..n - 1 {
        let (ax, ay, sa) = point(i);
        let (bx, by, sb) = point(i + 1);
        silent &= sa && sb;
        let end = ((ax + bx) / 2.0, (ay + by) / 2.0);
        // quadratic Bezier cur -> end with control (ax, ay), flattened in 4 steps
        for t in [0.25f32, 0.5, 0.75, 1.0] {
            let u = 1.0 - t;
            sc.pts.push((u * u * cur.0 + 2.0 * u * t * ax + t * t * end.0, u * u * cur.1 + 2.0 * u * t * ay + t * t * end.1));
        }
        cur = end;
    }
    let (_, ly, _) = point(n - 1);
    sc.pts.push(((pw * k) as f32, ly));
    if silent {
        return true;
    }
    let mut s = Surf { px: layer.buf.make_mut_slice(), w, h };
    let ncols = w as usize + 1;
    sample(&sc.pts, 0, ncols, &mut sc.cols);
    // A faint fill under the line (gradient 10 % to 1 % ink, top to bottom), written row by row (the layer is clear).
    let (wu, hu) = (w as usize, h as usize);
    sc.tops.clear();
    sc.tops.extend((0..wu).map(|i| (sc.cols[i] + sc.cols[i + 1]) / 2.0));
    for r in 0..hu {
        let a = ((0.10 - 0.09 * (r as f32 / h as f32)) * 255.0 + 0.5) as u8;
        let fill = Rgba8Pixel { r: INK[0], g: INK[1], b: INK[2], a };
        let row = &mut s.px[r * wu..(r + 1) * wu];
        let rf = r as f32;
        for (px, &top) in row.iter_mut().zip(&sc.tops) {
            if rf >= top.ceil() {
                *px = fill;
            } else if rf + 1.0 > top {
                // the row the line passes through: partial coverage
                *px = Rgba8Pixel { a: (a as f32 * (rf + 1.0 - top)) as u8, ..fill };
            }
        }
    }
    stroke(&mut s, &sc.cols, 0, k as f32, None, INK, 0.35);
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn draws_without_panicking_and_marks_pixels() {
        let preset = Preset { preamp_db: 0.0, bands: vec![Band { kind: Kind::Peak, fc: 1000.0, gain_db: 6.0, q: 1.41 }] };
        let geo = Geo { w: 400.0, h: 200.0 };
        let mut l = Layer::new(400, 200);
        let mut sc = Scratch::default();
        draw_curve(&mut l, &mut sc, &View { geo, scale: 1.0, preset: &preset, base: None, selected: Some(0), bypass: false, accent: [255, 106, 61] });
        assert!(l.buf.as_slice().iter().filter(|p| p.a > 0).count() > 2000);
        let mut sp = Layer::new(350, 160);
        let held = vec![-40.0f32; 96];
        draw_spectrum(&mut sp, &mut sc, &held, 350.0, 160.0, 1.0);
        assert!(sp.buf.as_slice().iter().any(|p| p.a > 0));
        draw_spectrum(&mut sp, &mut sc, &vec![-120.0f32; 96], 350.0, 160.0, 1.0);
        assert!(sp.buf.as_slice().iter().all(|p| p.a == 0), "silence draws nothing");
    }
    #[test]
    fn geometry_round_trips() {
        let g = Geo { w: 800.0, h: 360.0 };
        assert!((g.hz_at(g.x(1000.0)) - 1000.0).abs() < 0.01);
        assert!((g.db_at(g.y(6.0)) - 6.0).abs() < 0.01);
        assert!((g.x(F_MIN) - PAD_L).abs() < 1e-9);
    }
}
