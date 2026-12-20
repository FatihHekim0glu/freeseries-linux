// Which weak pixels (coverage 1..127) the tables must keep, found by exhaustive search instead of sampling.
//
// Model (the one screen.rs implements, verified against Chromium by the fixtures): one fillText draws glyphs at pen
// positions x_i = start + D_i, where D_i is a sum of advances and kerns (exact multiples of size/2048 px). Each glyph
// lands on q_i = floor(4 x_i + 1/2) quarter pixels and is composited in line order with Skia's
// over(d, s) = s + ((d * (256 - s)) >> 8); a pixel is lit when the result is > 127.
//
// Facts used (each checked in screen.rs's tests or below):
//  - over() is non-decreasing in both arguments, so leaving a contribution out can only lower a pixel.
//  - once a pixel is > 127 it stays > 127 under over(); and a strong source (> 127) makes it > 127.
//    So strong pixels can be stored as 255, and a pixel can only come out wrong if every contribution to it is weak,
//    the full composite is > 127, and some contribution was dropped.
//  - every pixel's contributions come from a contiguous run g_0..g_m of one line whose first and last glyphs both
//    cover it (the glyphs in between may or may not).
// So: enumerate every run g_0..g_m (any glyphs of the font, every kerning choice: applied, or broken by a zero-width
// character) whose ends can share a pixel, and every start position (the configuration only changes at finitely many
// breakpoints of the start's fraction, which are enumerated exactly), composite the weak contributions at each pixel
// that g_0 and g_m both cover weakly, and keep every member of every set whose composite is > 127. With all those
// kept, a frame drawn from the tables equals the canvas for any text of one line made of the table's characters.
// (Different fillText calls that overlap, i.e. balance names that collide, are not covered: class "collide".)
export const over = (d, s) => s + ((d * (256 - s)) >> 8);

export function relevantWeak(font, { breakKerning = true, stats = null } = {}) {
  const size = font.size;
  const G = new Map(font.glyphs.map((g) => [g.ch, g]));
  const K = new Map(font.kern.map(([a, b, k]) => [a * 65536 + b, k]));
  const chars = font.glyphs.map((g) => g.ch);
  const rel = new Map();
  for (const c of chars) rel.set(c, [new Set(), new Set(), new Set(), new Set()]);
  const shapes = new Map(font.glyphs.map((g) => [g.ch, g.shapes.map((s) => ({ ...s, cov: Uint8Array.from(s.cov) }))]));
  // Ink extents relative to the glyph's integer pen pixel, over all phases.
  const right = new Map(), left = new Map();
  let minLeft = Infinity;
  for (const g of font.glyphs) {
    let r = -Infinity, l = Infinity;
    for (const s of g.shapes) if (s.w) { r = Math.max(r, s.x + s.w); l = Math.min(l, s.x); }
    right.set(g.ch, r); left.set(g.ch, l); if (l < minLeft) minLeft = l;
  }
  const inked = chars.filter((c) => Number.isFinite(right.get(c)));
  // Fine units: 1/2048 px. Advance and kern of `size` px text are units * size.
  const advF = (c) => G.get(c).adv * size;
  const kernF = (a, b) => (K.get(a * 65536 + b) ?? 0) * size;
  let runs = 0, configs = 0, critical = 0;
  // Evaluate one run: glyphs seq[0..m] at fine offsets D[0..m] (D[0] = 0).
  function evaluate(seq, D) {
    const m = seq.length - 1;
    runs++;
    // Breakpoints of the start fraction f in [0, 2048): q_i changes where 4 (f + D_i) / 2048 + 1/2 is an integer,
    // i.e. f = 512 k - 256 - D_i. Between breakpoints every q_i is constant; floor is right-continuous, so the
    // breakpoints themselves are representatives of the intervals they start.
    const bps = new Set();
    for (const d of D) { const r = ((-256 - d) % 512 + 512) % 512; for (let k = 0; k < 4; k++) bps.add(r + 512 * k); }
    for (const f of bps) {
      configs++;
      const q = D.map((d) => Math.floor((4 * (f + d) + 1024) / 2048));
      const ph = q.map((v) => ((v % 4) + 4) % 4), xi = q.map((v) => Math.floor(v / 4) - Math.floor(q[0] / 4));
      const s0 = shapes.get(seq[0])[ph[0]], sm = shapes.get(seq[m])[ph[m]];
      if (!s0.w || !sm.w) continue;
      const x0 = Math.max(s0.x, xi[m] + sm.x), x1 = Math.min(s0.x + s0.w, xi[m] + sm.x + sm.w);
      const y0 = Math.max(s0.y, sm.y), y1 = Math.min(s0.y + s0.h, sm.y + sm.h);
      for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) {
        const v0 = s0.cov[(y - s0.y) * s0.w + (x - s0.x)], vm = sm.cov[(y - sm.y) * sm.w + (x - xi[m] - sm.x)];
        if (!(v0 > 0 && v0 <= 127 && vm > 0 && vm <= 127)) continue;
        let acc = 0, strong = false;
        const members = [];
        for (let i = 0; i <= m; i++) {
          const s = shapes.get(seq[i])[ph[i]];
          const cx = x - xi[i] - s.x, cy = y - s.y;
          if (!s.w || cx < 0 || cx >= s.w || cy < 0 || cy >= s.h) continue;
          const v = s.cov[cy * s.w + cx];
          if (!v) continue;
          if (v > 127) { strong = true; break; }
          acc = over(acc, v);
          members.push([seq[i], ph[i], cy * s.w + cx]);
        }
        if (strong || acc <= 127) continue;
        critical++;
        for (const [c, p, idx] of members) rel.get(c)[p].add(idx);
      }
    }
  }
  // Depth-first over runs: extend while the next glyph can still reach back to g_0's ink (2 px of rounding slack).
  const minKern = new Map(chars.map((a) => [a, Math.min(0, ...chars.map((b) => kernF(a, b)))]));
  const minAdv = Math.min(...chars.map(advF));
  function extend(seq, D, reach) {
    const last = seq[seq.length - 1];
    for (const b of chars) {
      const k = kernF(last, b);
      for (const withKern of k !== 0 && breakKerning ? [true, false] : [true]) {
        const d = D[D.length - 1] + advF(last) + (withKern ? k : 0);
        // b's ink starts at its pen + left(b) >= d/2048 - 1 + left(b); it must start before g_0's right edge.
        if (d / 2048 - 2 + (Number.isFinite(left.get(b)) ? left.get(b) : minLeft) >= reach) continue;
        seq.push(b); D.push(d);
        if (Number.isFinite(right.get(b))) evaluate(seq, D);
        // Could a glyph after b still reach g_0? Its pen is at least d + adv(b) + minKern(b).
        if ((d + advF(b) + minKern.get(b)) / 2048 - 2 + minLeft < reach) extend(seq, D, reach);
        seq.pop(); D.pop();
      }
    }
  }
  for (const a of inked) extend([a], [0], right.get(a));
  if (stats) Object.assign(stats, { runs, configs, critical, minAdvPx: minAdv / 2048 });
  return rel;
}

if (process.argv[1].endsWith("overlap.mjs") && process.argv[2]) {
  const { readFileSync } = await import("node:fs");
  const F = JSON.parse(readFileSync(process.argv[2], "utf8"));
  for (const [id, f] of Object.entries(F).filter(([, v]) => v && v.glyphs)) {
    const st = {};
    const t = Date.now();
    const rel = relevantWeak(f, { stats: st });
    let n = 0, weak = 0;
    for (const g of f.glyphs) for (const s of g.shapes) for (const v of s.cov) if (v > 0 && v <= 127) weak++;
    for (const sets of rel.values()) for (const s of sets) n += s.size;
    console.log(id, "weak px", weak, "kept", n, JSON.stringify(st), (Date.now() - t) + " ms");
  }
}
