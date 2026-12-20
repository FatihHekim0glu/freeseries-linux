// Dev-only: runs the ORIGINAL app/src/screen.ts frame functions (types stripped, text otherwise verbatim) in headless
// Chromium (a real 2D canvas) over fixed and seeded inputs, and writes the frames as fixtures for tests/oled_golden.rs.
//
// usage: node fixtures.mjs <freeseries repo> <fonts-raw.json> <outdir> [set ...]     (default: every set)
// sets:  golden     named frames, also written as <outdir>/golden/<name>.pbm (WP24: balance, volume, idle and time)
//        random     seeded random inputs (SEED, default 0x1234abcd; SCALE, default 1: 1500 idle, 800 volume, 1200 balance)
//        random2    the same with seed 2 and scale 2
//        times      all 1440 HH:MM, with and without battery and sound, over the orbit
//        pairs-reg  every ordered pair of the REG_11 glyphs (an Eulerian walk cut into idle lines), three cuts
//        pairs-b13  every ordered pair of the BOLD_13 glyphs, as balance names, two cuts
//        narrow     dense strings of narrow and overhanging glyphs (overlaps of 3 and more glyphs)
//        zerowidth  every character screen.rs draws with no width, before and after every table character
//        upper      every REG_11 character in balance names (upper-cased by the canvas)
//        extreme    names far wider than maxWidth, balance names that overlap almost entirely (bounds of inexact classes)
//        special    characters the tables do not hold (fallback fonts, C1 controls, bidi): drawn as `?`, not exact
//        edges      (added by the verifier) ASCII whitespace controls, names running off either edge with the other
//                   side empty, ligature candidates (the font has ff fi fl ffi ffl; the canvas does not use them),
//                   kerning-heavy lines just under maxWidth, Math.round ties, zero-width at the ends, case mapping
//        triples    (added by the verifier) every ordered triple over 37 overhanging/kerning REG_11 glyphs and 28
//                   BOLD_13 glyphs (de Bruijn sequences of order 3 cut into lines that overlap by two glyphs)
//
// TSV, one frame per line: kind, class, golden name or -, the inputs (strings as UTF-8 hex, "-" if empty), and the
// frame: 2048 hex digits, or for class "exact" only "#" + its FNV-1a 64 (FULL=1 writes every frame in full).
// The class is measured on the canvas itself: fillText is wrapped so every call is also drawn alone; then
//   special  = a fillText string holds a character the tables do not claim to draw exactly (needs <fonts-raw.json>),
//              or a presentation selector U+FE0E/U+FE0F right after one of # * 0-9 © ® ™
//   squeezed = a fillText call had a maxWidth below the text's width (the canvas narrows the glyphs)
//   collide  = two fillText calls of one frame put ink (coverage > 0) on a common pixel
//   exact    = none of these: the port must be pixel-identical.
import { execFile } from "node:child_process";
import { writeFileSync, mkdtempSync, readFileSync, mkdirSync, rmSync } from "node:fs";
import { tmpdir, availableParallelism } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { stripTypeScriptTypes } from "node:module";
import { promisify } from "node:util";

const [repo, rawPath, outDir, ...wanted] = process.argv.slice(2);
if (!outDir) throw new Error("usage: node fixtures.mjs <repo> <fonts-raw.json> <outdir> [set ...]");
const here = dirname(fileURLToPath(import.meta.url));
const src = readFileSync(join(repo, "app/src/screen.ts"), "utf8");
const body = stripTypeScriptTypes(src.slice(src.indexOf("type Size = "), src.indexOf("const same = ")).replace(/^export /gm, ""));
const RAW = JSON.parse(readFileSync(rawPath, "utf8"));
const FULL = process.env.FULL === "1";

// What the port claims to draw exactly, per canvas font (screen.rs `item`).
const ZERO_WIDTH = [0x00, 0x01, 0x7f, 0xad, 0x200b, 0xfeff, 0xfffc, 0x34f, 0x200c, 0x200d, 0x2060, 0x2061, 0x2062, 0x2063, 0x2064, ...Array.from({ length: 16 }, (_, i) => 0xfe00 + i)];
const claimed = {};
for (const [id, css] of [["BOLD_30", "bold 30px sans-serif"], ["BOLD_13", "bold 13px sans-serif"], ["BOLD_11", "bold 11px sans-serif"], ["REG_11", "11px sans-serif"]])
  claimed[css] = new Set([...RAW[id].glyphs.map((g) => g.ch), 0x09, 0x0a, 0x0b, 0x0c, 0x0d, ...ZERO_WIDTH]);
// A text or emoji presentation selector right after a character that has an emoji form: the canvas draws that
// character from another font (fixtures/zerowidth.tsv found exactly these), so it is not claimed exact.
const PRESENTATION = /[#*0-9\u00a9\u00ae\u2122][\ufe0e\ufe0f]/u;
const REG = RAW.REG_11.glyphs.map((g) => g.ch), B13 = RAW.BOLD_13.glyphs.map((g) => g.ch);

let seed = 0;
const rnd = () => ((seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 4294967296);
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const ORBIT = [[0, 0], [1, 0], [2, 1], [2, 2], [1, 2], [0, 2], [-1, 1], [-1, 0]];
const idle = (h, m, battery, sound, offset) => ({ kind: "idle", h, m, battery, sound, offset });
const balance = (b, left, right) => ({ kind: "balance", balance: b, left, right });

// Width of a string in px from the raw tables (advances and kerning only; good enough to cut lines below maxWidth).
const widthOf = (font) => { const a = new Map(font.glyphs.map((g) => [g.ch, g.adv])); const k = new Map(font.kern.map(([x, y, v]) => [x * 65536 + y, v]));
  return (s) => { let t = 0, p = null; for (const ch of s) { const c = ch.codePointAt(0); t += (a.get(c) ?? 2048) + (p !== null ? k.get(p * 65536 + c) ?? 0 : 0); p = c; } return (t * font.size) / 2048; }; };
const wReg = widthOf(RAW.REG_11), wB13 = widthOf(RAW.BOLD_13);
// Eulerian circuit of the complete digraph with loops over `chars`: every ordered pair exactly once.
function euler(chars) {
  const next = new Map(chars.map((c) => [c, 0])); const stack = [chars[0]], out = [];
  while (stack.length) { const v = stack[stack.length - 1]; const i = next.get(v); if (i < chars.length) { next.set(v, i + 1); stack.push(chars[i]); } else out.push(stack.pop()); }
  return out.reverse().map((c) => String.fromCodePoint(c)).join("");
}
// Cut `s` into pieces no wider than `max` px; consecutive pieces share one character so no pair is lost.
function cut(s, width, max, first = 0) {
  const cs = [...s], out = []; let i = first;
  while (i < cs.length - 1) { let j = i + 1; while (j < cs.length && width(cs.slice(i, j + 1).join("")) <= max) j++; out.push(cs.slice(i, j).join("")); i = j - 1; if (j >= cs.length) break; }
  return out;
}

const SETS = {
  golden() {
    return [
      ["balance_center", balance(0, "Game", "Chat")],
      ["balance_left", balance(-0.73, "Game", "Media")],
      ["balance_right", balance(1, "Game", "Aux")],
      ["balance_turkish", balance(0.25, "Oyun", "Şarkı")],
      ["balance_collide", balance(-0.2, "Late night listening", "Voice clarity")],
      ["volume_half", { kind: "volume", volume: 0.5 }],
      ["volume_full", { kind: "volume", volume: 1 }],
      ["volume_zero", { kind: "volume", volume: 0 }],
      ["volume_37", { kind: "volume", volume: 0.375 }],
      ["idle_0941", idle(9, 41, 0.87, "Flat", [0, 0])],
      ["idle_2359_orbit", idle(23, 59, null, "Bass Boost", [2, 2])],
      ["idle_midnight_nosound", idle(0, 5, 0.5, "", [-1, 1])],
      ["idle_time_only", idle(13, 37, null, "", [2, 1])],
      ["idle_accents", idle(12, 30, 1, "Café Ünïcode", [1, 0])],
      ["idle_turkish", idle(18, 4, 0.75, "Konuşma Işığı", [0, 2])],
      ["idle_punctuation", idle(6, 58, 0.25, "“Live” – Bass…", [-1, 0])],
      ["idle_zero_width", idle(20, 20, 0.62, "Co\u00adop A\u200bV T\u200do", [1, 2])],
      ["idle_squeezed", idle(7, 3, 0.42, "Treble Boost (edited)", [0, 2])],
    ].map(([gold, c]) => ({ ...c, gold }));
  },
  random(s = Number(process.env.SEED ?? 0x1234abcd), scale = Number(process.env.SCALE ?? 1)) {
    seed = s;
    const latin = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 .-_()[]+&'/!?%#@:;,éèÉÖüÜçñÅåøÆßÿµ°©ğşıİĞŞ–’“”…€";
    const word = (min, max) => { let s = ""; const n = min + Math.floor(rnd() * (max - min + 1)); for (let i = 0; i < n; i++) s += latin[Math.floor(rnd() * latin.length)]; return s; };
    const presets = ["Flat", "Bass Boost", "FPS Footsteps", "Movies", "Music", "Voice Clarity", "Game", "Chat", "Media", "Aux", "Mic", "Main", "Treble Boost (edited)", "Jazz", "Late night listening", "", "AV", "Te Ty To Wa We", "Footprints Fiji", "Müzik", "Konuşma", "Oyun (düzenlendi)"];
    const out = [];
    for (let i = 0; i < 1500 * scale; i++) {
      const sound = rnd() < 0.5 ? pick(presets) : word(0, 14);
      const battery = rnd() < 0.2 ? null : rnd() < 0.5 ? pick([0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1]) : Math.round(rnd() * 100) / 100;
      out.push(idle(i < 48 ? i % 24 : Math.floor(rnd() * 24), i < 48 ? (i < 24 ? 0 : 59) : Math.floor(rnd() * 60), battery, sound, pick(ORBIT)));
    }
    for (let i = 0; i < 800 * scale; i++) {
      const v = i < 100 ? i / 100 : rnd() < 0.5 ? Math.floor(rnd() * 57) / 56 : Math.round(rnd() * 1000) / 1000;
      out.push({ kind: "volume", volume: i === 0 ? 0 : i === 1 ? 1 : v });
    }
    for (let i = 0; i < 1200 * scale; i++) {
      const b = i < 201 ? (i - 100) / 100 : Math.round((rnd() * 2 - 1) * 100) / 100;
      out.push(balance(b, rnd() < 0.5 ? "Game" : word(1, 8), rnd() < 0.5 ? pick(["Chat", "Media", "Aux", "Mic", "Main"]) : word(1, 9)));
    }
    return out;
  },
  random2() { return SETS.random(2, 2); },
  times() {
    const out = [];
    for (let t = 0; t < 1440; t++) out.push(idle(Math.floor(t / 60), t % 60, t % 3 === 0 ? null : (t % 101) / 100, t % 2 ? "" : "Flat", ORBIT[t % 8]));
    return out;
  },
  "pairs-reg"() {
    const s = euler(REG), out = [];
    for (const p of cut(s, wReg, 112)) out.push(idle(10, 10, null, p, [0, 0]));
    for (const p of cut(s, (t) => wReg("57%  " + t), 116, 3)) out.push(idle(10, 10, 0.57, p, [1, 0]));
    for (const p of cut(s, wReg, 101, 7)) out.push(idle(11, 11, null, p, [-1, 1]));
    return out;
  },
  "pairs-b13"() {
    seed = 13;
    const s = euler(B13), out = [];
    for (const pass of [58, 47]) { const ps = cut(s, wB13, pass, pass === 47 ? 5 : 0); for (let i = 0; i + 1 < ps.length; i += 2) out.push(balance(Math.round((rnd() * 2 - 1) * 100) / 100, ps[i], ps[i + 1])); }
    return out;
  },
  narrow() {
    seed = 77;
    const narrow = "fjirlt.,:;'`´¸·¹²³ºª°|¦!()[]{}/\\-_\"yvwxkAVWTYLPF1 ıİ‚„’‘";
    const out = [];
    for (let i = 0; i < 2000; i++) {
      let s = ""; const n = 3 + Math.floor(rnd() * 22); for (let k = 0; k < n; k++) s += narrow[Math.floor(rnd() * narrow.length)];
      if (i % 2) out.push(idle(12, 0, rnd() < 0.5 ? null : 1, s, ORBIT[i % 8]));
      else out.push(balance(0, s.slice(0, 7), s.slice(7, 14)));
    }
    return out;
  },
  zerowidth() {
    seed = 5;
    const kerned = RAW.REG_11.kern.map(([a, b]) => [a, b]).filter((_, i) => i % 3 === 0);
    const out = [];
    for (const z of ZERO_WIDTH) {
      const zc = String.fromCodePoint(z);
      for (let i = 0; i < 6; i++) {
        const [a, b] = kerned[(z + i * 7) % kerned.length];
        const w = [...Array(4)].map(() => String.fromCodePoint(pick(REG))).join("");
        out.push(idle(8, z % 60, i % 2 ? 0.5 : null, String.fromCodePoint(a) + zc + String.fromCodePoint(b) + " " + w + zc + w, ORBIT[i % 8]));
      }
      const [a, b] = RAW.BOLD_13.kern[z % RAW.BOLD_13.kern.length];
      out.push(balance(0.1, String.fromCodePoint(a) + zc + String.fromCodePoint(b), "x" + zc + "AV" + zc));
    }
    out.push(idle(9, 9, null, "Co\u00adop\u00ad A\u200bV T\u200do W\u2060A \u00ad\u00ad", [0, 0]));
    // Exhaustive: every table character directly before and after every zero-width character (a variation selector
    // or joiner changes how some characters are drawn), six characters per line, idle lines and balance names.
    const chunks = (xs, n) => { const r = []; for (let i = 0; i < xs.length; i += n) r.push(xs.slice(i, i + n)); return r; };
    for (const z of ZERO_WIDTH) {
      const zc = String.fromCodePoint(z);
      chunks(REG, 6).forEach((cs, i) => out.push(idle(14, i % 60, null, cs.map((c) => String.fromCodePoint(c) + zc + String.fromCodePoint(c)).join(" "), ORBIT[i % 8])));
      chunks(B13, 6).forEach((cs, i) => out.push(balance(0, cs.slice(0, 3).map((c) => String.fromCodePoint(c) + zc).join(""), cs.slice(3).map((c) => zc + String.fromCodePoint(c)).join(""))));
    }
    return out;
  },
  upper() {
    // Every REG_11 character in a balance name, which the canvas upper-cases (JS toUpperCase vs Rust to_uppercase,
    // 'ß' becomes "SS", 'ı' and 'i' become 'I', 'ÿ' 'Ÿ', 'µ' 'Μ', 'ƒ' 'Ƒ').
    const out = [];
    for (let i = 0; i < REG.length; i += 8) {
      const cs = REG.slice(i, i + 8).map((c) => String.fromCodePoint(c));
      out.push(balance(-0.5, cs.slice(0, 4).join(""), cs.slice(4).join("")));
    }
    return out;
  },
  extreme() {
    // How far the inexact classes can go: names far wider than maxWidth (the canvas squeezes them to a fraction),
    // and balance names that overlap almost entirely.
    seed = 99;
    const latin = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 .-()";
    const word = (n) => { let s = ""; for (let i = 0; i < n; i++) s += latin[Math.floor(rnd() * latin.length)]; return s; };
    const out = [];
    for (const n of [24, 30, 40, 60, 100, 200]) for (let i = 0; i < 4; i++) out.push(idle(12, 34, i % 2 ? 0.9 : null, word(n), ORBIT[i]));
    for (const s of ["W".repeat(40), "i".repeat(120), ". ".repeat(60), "Mmmmmmmmmmmmmmmmmmmmmmmmmmmmmm", "Late night listening at a quiet volume (edited)"]) out.push(idle(3, 3, 0.5, s, [0, 0]));
    for (const [l, r] of [["x".repeat(60), "x".repeat(60)], ["Late night listening", "Voice clarity boost"], [word(30), word(30)], ["WWWWWWWWWWWW", "MMMMMMMMMMMM"], ["Game", "A very long chat name"]]) out.push(balance(0, l, r));
    return out;
  },
  special() {
    const ss = ["a\u0080b\u0085c\u009fd", "a\u0002b\u001fc", "e\u0301 a\u0308", "\u{1F600} smile", "\u4e2d\u6587", "\u03a9\u03bc\u03ad\u03b3\u03b1", "\u041f\u0440\u0438\u0432\u0435\u0442",
      "\u0141\u00f3d\u017a \u010ce\u0161tina \u0150", "\u202eabc\u202c", "A\u200eV", "\u2192 \u2713 \u266b", "\u0149n", "Stra\u00dfe \u1e9e", "\u00a0\u2009\u2002x"];
    const out = [];
    for (const s of ss) { out.push(idle(8, 8, null, s, [0, 0])); out.push(balance(0, s.slice(0, 6), "x" + s.slice(6, 12))); }
    return out;
  },
  edges() {
    // Added by the verifier: claimed-exact cases no other set had.
    seed = 4242;
    const out = [];
    // ASCII whitespace controls (screen.rs draws them as spaces), next to kerning pairs
    for (const w of ["\t", "\n", "\u000b", "\u000c", "\r"]) {
      out.push(idle(10, 1, 0.5, "A" + w + "V T" + w + "o" + w + w + "AV", [0, 0]));
      out.push(idle(10, 2, null, w + "Flat" + w, [1, 2]));
      out.push(balance(0.3, "A" + w + "V", "T" + w + "Y" + w));
    }
    // a right-aligned name running off the left edge (negative x), a left name off the right edge, other side empty
    const longs = ["A very long chat name that is wider", "WAVY TOTALLY AVATAR LTYPE", "fjord jiffy ïìíî ,.;:'", "ÆŒŽŠŸ€‰…–—™ ĞŞİ", "1111111111111111111111111"];
    for (const [i, s] of longs.entries()) {
      for (const b of [-1, -0.37, 0, 0.51, 1]) { out.push(balance(b, "", s)); out.push(balance(b, s, "")); }
      out.push(balance(0, "", s.slice(i))); out.push(balance(0, s.slice(i), ""));
    }
    // ligature and contextual candidates (Noto Sans has liga ff fi fl ffi ffl; ﬁ and ‟ are not table characters)
    for (const s of ["office waffle", "ffi ffl fff fj", "fjord fi fl ft", "Th tt ff", "ﬁ", "AVA WAW TYT", "L'Y’T", "„Quote‟", "f.f,f;f:"]) {
      out.push(idle(12, 12, 0.99, s, [0, 0]));
      out.push(balance(0, s.slice(0, 6), s.slice(6, 12)));
    }
    // kerning-heavy lines just under maxWidth
    const kernish = "AVTYWLPFoaeyv.,'’";
    for (let i = 0; i < 300; i++) {
      let s = "";
      while (true) { const t = s + kernish[Math.floor(rnd() * kernish.length)]; if (wReg((i % 2 ? "100%  " : "") + t) > 119.6) break; s = t; }
      out.push(idle(i % 24, i % 60, i % 2 ? 1 : null, s, ORBIT[i % 8]));
    }
    // odd but finite numbers (Math.round ties, float noise), every bar tie and every knob tie
    for (const v of [0.005, 0.015, 0.285, 0.575, 0.145, 0.29, 0.57, 0.995, 0.994999, 1e-9, 0.125, 0.875, 0.4999999999999999, 1.0049, 0.0049])
      { out.push({ kind: "volume", volume: v }); out.push(idle(1, 1, v, "x", [0, 0])); }
    for (let k = 0; k < 114; k++) out.push({ kind: "volume", volume: (k + 0.5) / 114 });
    for (let k = 0; k < 112; k++) out.push(balance((k + 0.5) / 56 - 1, "L", "R"));
    // zero-width at the ends, doubled, between kerning pairs that the canvas upper-cases
    for (const z of ["\u200b", "\u00ad", "\u200d", "\ufe0f", "\u2060", "\u0000", "\ufeff"]) {
      out.push(idle(5, 5, 0.5, z + "AV" + z + z + "To" + z, [0, 0]));
      out.push(balance(0, z + "av" + z, z + z + "ty" + z));
    }
    // Windows-1252 and Turkish extras in lower case in balance names (upper-cased by the canvas)
    for (const s of ["šœžƒÿµ", "ışık iğne", "İstanbul", "œuvre", "straße", "‚„…†‡ˆ‰‹›•–—˜™"]) { out.push(balance(0, s.slice(0, 7), s.slice(7))); out.push(idle(6, 6, 0.33, s, [2, 1])); }
    return out;
  },
  triples() {
    // Added by the verifier: every ordered triple over overhanging and kerning glyphs (3-glyph overlaps, ffi/ffl).
    const deBruijn = (alpha, n) => { const k = alpha.length, a = new Array(k * n).fill(0), seq = [];
      const db = (t, p) => { if (t > n) { if (n % p === 0) for (let j = 1; j <= p; j++) seq.push(a[j]); } else { a[t] = a[t - p]; db(t + 1, p); for (let j = a[t - p] + 1; j < k; j++) { a[t] = j; db(t + 1, t); } } };
      db(1, 1); const s = seq.map((i) => alpha[i]); return [...s, ...s.slice(0, n - 1)]; };
    // lines no wider than `max` px; consecutive lines share two glyphs so no triple is lost
    const cut3 = (cs, width, max) => { const out = []; let i = 0; while (i < cs.length - 2) { let j = i + 1; while (j < cs.length && width(cs.slice(i, j + 1).join("")) <= max) j++; out.push(cs.slice(i, j).join("")); if (j >= cs.length) break; i = j - 2; } return out; };
    const out = [];
    const reg = [..."fjirltAVWTYLPF1.,'\"ıİ‚„’‘yvwxk/\\_-”“"];
    cut3(deBruijn(reg, 3), wReg, 112).forEach((p, i) => out.push(idle(10, i % 60, null, p, ORBIT[i % 8])));
    const b13 = [..."FJIRLTAVWYP1.,'\"İ‚„’‘XK/\\_-Ł"].filter((c) => B13.includes(c.codePointAt(0)));
    const ps = cut3(deBruijn(b13, 3), wB13, 58);
    for (let i = 0; i + 1 < ps.length; i += 2) out.push(balance(0, ps[i], ps[i + 1]));
    return out;
  },
};

// The page: the original functions, fillText wrapped to record every call (font, text, maxWidth use, its own ink).
const page = (batch) => `<!DOCTYPE html><meta charset=utf-8><pre id=o></pre><script>
${body}
const cases=${JSON.stringify(batch)};
const b64=(u)=>{let s='';for(const x of u)s+=String.fromCharCode(x);return btoa(s)};
const P=CanvasRenderingContext2D.prototype, fillText=P.fillText;
const scratch=document.createElement('canvas');scratch.width=128;scratch.height=64;const sg=scratch.getContext('2d',{willReadFrequently:true});
let calls=null;
P.fillText=function(text,x,y,maxWidth){
  if(calls&&this.canvas!==scratch){
    sg.setTransform(1,0,0,1,0,0);sg.fillStyle='#000';sg.fillRect(0,0,128,64);sg.fillStyle='#fff';
    sg.font=this.font;sg.textAlign=this.textAlign;sg.textBaseline=this.textBaseline;sg.setTransform(this.getTransform());
    fillText.apply(sg,arguments);
    const d=sg.getImageData(0,0,128,64).data, ink=[];for(let i=0;i<128*64;i++)if(d[i*4])ink.push(i);
    sg.setTransform(1,0,0,1,0,0);
    calls.push({font:this.font,text:String(text),squeezed:maxWidth!==undefined&&this.measureText(text).width>maxWidth,ink});
  }
  return fillText.apply(this,arguments);
};
for(const c of cases){
  calls=[];let f;
  if(c.kind==='idle'){const d=new Date(2026,0,15,c.h,c.m);f=idleFrame([128,64],d,c.battery,c.sound,c.offset);c.time=d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false })}
  else if(c.kind==='volume')f=volumeFrame([128,64],c.volume);
  else f=balanceFrame([128,64],c.balance,c.left,c.right);
  c.frame=b64(f);
  let collide=false;
  for(let i=0;i<calls.length;i++)for(let j=i+1;j<calls.length;j++){const s=new Set(calls[i].ink);if(calls[j].ink.some((p)=>s.has(p)))collide=true}
  c.calls=calls.map(({font,text,squeezed})=>({font,text,squeezed}));c.collide=collide;
}
calls=null;
// base64 of the UTF-8 JSON: names contain '@@', '&', '<' or NBSP, which --dump-dom would split on or escape.
{const u=new TextEncoder().encode(JSON.stringify(cases));let s='';for(const x of u)s+=String.fromCharCode(x);document.getElementById('o').textContent='@@'+btoa(s)+'@@';}
</script>`;

const fnv = (buf) => { let h = 0xcbf29ce484222325n; for (const b of buf) h = BigInt.asUintN(64, (h ^ BigInt(b)) * 0x100000001b3n); return h.toString(16).padStart(16, "0"); };
const hex = (s) => Buffer.from(s ?? "", "utf8").toString("hex") || "-";
const pad = (n) => String(n).padStart(2, "0");
const run = promisify(execFile);
const tmp = mkdtempSync(join(tmpdir(), "oled-fx-"));
process.on("exit", () => rmSync(tmp, { recursive: true, force: true })); // also when a batch fails
const BATCH = 1000, PAR = Math.max(1, Math.min(6, availableParallelism() - 2));
mkdirSync(outDir, { recursive: true });
const names = wanted.length ? wanted : Object.keys(SETS);
const summary = {};
for (const name of names) {
  if (!SETS[name]) throw new Error("unknown set " + name);
  const cases = SETS[name]();
  const batches = [];
  for (let b = 0; b * BATCH < cases.length; b++) batches.push(cases.slice(b * BATCH, (b + 1) * BATCH));
  const results = new Array(batches.length);
  let next = 0;
  await Promise.all(Array.from({ length: PAR }, async () => {
    while (next < batches.length) {
      const b = next++;
      const html = join(tmp, `${name}-${b}.html`), out = join(tmp, `${name}-${b}.out`);
      writeFileSync(html, page(batches[b]));
      // Through a file, not a pipe: --dump-dom into a pipe was seen cut short with several Chromiums at once.
      await run("sh", ["-c", '"$0" "$1" > "$2"', join(here, "chromium-run.sh"), html, out], { maxBuffer: 1 << 20 });
      const parts = readFileSync(out, "utf8").split("@@");
      if (parts.length < 3) throw new Error(`${name} batch ${b}: no output`);
      const got = JSON.parse(Buffer.from(parts[1], "base64").toString("utf8"));
      if (got.length !== batches[b].length) throw new Error(`${name} batch ${b}: truncated`);
      results[b] = got;
    }
  }));
  const counts = {};
  const lines = results.flat().map((c) => {
    if (c.kind === "idle" && c.time !== `${pad(c.h)}:${pad(c.m)}`) throw new Error(`time string ${JSON.stringify(c.time)} for ${c.h}:${c.m}`);
    const special = c.calls.some((k) => { const set = claimed[k.font]; if (!set) throw new Error("font " + k.font); return [...k.text].some((ch) => !set.has(ch.codePointAt(0))) || PRESENTATION.test(k.text); });
    c.class = special ? "special" : c.calls.some((k) => k.squeezed) ? "squeezed" : c.collide ? "collide" : "exact";
    counts[c.class] = (counts[c.class] ?? 0) + 1;
    const frame = Buffer.from(c.frame, "base64");
    const f = [c.kind, c.class, c.gold ?? "-"];
    if (c.kind === "idle") f.push(c.h, c.m, c.battery === null ? "null" : c.battery, c.offset[0], c.offset[1], hex(c.sound));
    else if (c.kind === "volume") f.push(c.volume);
    else f.push(c.balance, hex(c.left), hex(c.right));
    f.push(FULL || c.class !== "exact" || c.gold ? frame.toString("hex") : "#" + fnv(frame));
    if (c.gold) {
      mkdirSync(join(outDir, "golden"), { recursive: true });
      writeFileSync(join(outDir, "golden", c.gold + ".pbm"), Buffer.concat([Buffer.from("P4\n128 64\n"), frame]));
    }
    return f.join("\t");
  });
  writeFileSync(join(outDir, name + ".tsv"), lines.join("\n") + "\n");
  summary[name] = { cases: cases.length, ...counts };
}
console.log(JSON.stringify(summary));
