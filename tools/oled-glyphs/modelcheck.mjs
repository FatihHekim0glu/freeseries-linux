// Independent check of overlap.mjs: draws random lines twice with the canvas model (full 8-bit coverage of every glyph
// versus what the tables keep: strong pixels as 255 plus the kept weak pixels) and counts pixels whose threshold differs.
// overlap.mjs claims 0. A negative control drops one kept weak pixel per font and must find differences, which shows
// the check can see the error it looks for.
// usage: node modelcheck.mjs <fonts-raw.json> [lines per font, default 300000]
import { readFileSync } from "node:fs";
import { relevantWeak, over } from "./overlap.mjs";

const F = JSON.parse(readFileSync(process.argv[2], "utf8"));
const LINES = Number(process.argv[3] ?? 300000);
let seed = 0x5eed1234;
const rnd = () => ((seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 4294967296);
let failed = false;
for (const [id, f] of Object.entries(F).filter(([, v]) => v && v.glyphs)) {
  const rel = relevantWeak(f);
  const G = new Map(f.glyphs.map((g) => [g.ch, g]));
  const K = new Map(f.kern.map(([a, b, k]) => [a * 65536 + b, k]));
  const chars = f.glyphs.map((g) => g.ch);
  // Narrow glyphs and glyphs that kern or overhang are drawn more often: that is where overlaps are.
  const narrow = chars.filter((c) => G.get(c).adv * f.size / 2048 < 4 || f.kern.some(([a, b]) => a === c || b === c));
  const W = 400, H = 80;
  const full = new Uint8Array(W * H), kept = new Uint8Array(W * H);
  function run(dropped) {
    let diff = 0, lit = 0;
    for (let n = 0; n < LINES; n++) {
      full.fill(0); kept.fill(0);
      const len = 2 + Math.floor(rnd() * 12);
      let pen = Math.floor(rnd() * 2048 * 4), prev = null; // fine units (1/2048 px), random start fraction
      let minX = W, maxX = 0;
      for (let i = 0; i < len; i++) {
        const pool = rnd() < 0.6 ? narrow : chars;
        const c = pool[Math.floor(rnd() * pool.length)];
        const breakKern = rnd() < 0.15; // a zero-width character that breaks kerning sits before c
        if (prev !== null && !breakKern) pen += (K.get(prev * 65536 + c) ?? 0) * f.size;
        const q = Math.floor((4 * pen + 1024) / 2048), ph = ((q % 4) + 4) % 4, x0 = Math.floor(q / 4) + 20, y0 = 20;
        const s = G.get(c).shapes[ph], keep = rel.get(c)[ph];
        for (let k = 0; k < s.cov.length; k++) {
          const v = s.cov[k];
          if (!v) continue;
          const p = (y0 + s.y + Math.floor(k / s.w)) * W + x0 + s.x + (k % s.w);
          full[p] = over(full[p], v);
          const kv = v > 127 ? 255 : keep.has(k) && !(dropped && dropped.c === c && dropped.p === ph && dropped.k === k) ? v : 0;
          if (kv) kept[p] = over(kept[p], kv);
          minX = Math.min(minX, x0 + s.x); maxX = Math.max(maxX, x0 + s.x + s.w);
        }
        pen += G.get(c).adv * f.size;
        prev = c;
        if (pen / 2048 > W - 60) break;
      }
      for (let p = 0; p < W * H; p++) { const a = full[p] > 127, b = kept[p] > 127; lit += a; diff += a !== b; }
    }
    return { diff, lit };
  }
  const t = Date.now();
  const r = run(null);
  // Negative control: drop the kept weak pixel that is most often critical (the first one of the font's largest set).
  let dropped = null, best = 0;
  for (const [c, sets] of rel) for (let p = 0; p < 4; p++) if (sets[p].size > best) { best = sets[p].size; dropped = { c, p, k: [...sets[p]][0] }; }
  const saved = seed;
  const neg = dropped ? run(dropped) : { diff: -1 };
  seed = saved;
  console.log(`${id}: ${LINES} random lines, ${r.lit} lit px, ${r.diff} differing px (claim: 0); negative control without weak px ${JSON.stringify(dropped)}: ${neg.diff} differing px; ${Date.now() - t} ms`);
  if (r.diff !== 0) failed = true;
}
process.exit(failed ? 1 : 0);
