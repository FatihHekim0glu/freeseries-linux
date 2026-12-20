// Dev-only generator (plan tools/oled-glyphs, D18): has headless Chromium's 2D canvas rasterise every glyph the OLED
// screens can show (`sans-serif` = Noto Sans here) at the sizes screen.ts uses, in each of the 4 quarter-pixel phases
// Skia positions glyphs at, and writes src/policy/oled_font.rs.
//
// usage: node gen.mjs [--raw-out raw.json] [--from raw.json] [--extra <set,...>] > oled_font.rs
//   --raw-out  also write the raw rasterisation (every pixel's 8-bit coverage), for overlap/modelcheck/adversarial
//   --from     skip Chromium and emit from an earlier raw file (byte-identical to emitting from a fresh run)
//   --extra    characters beyond Latin-1, by name (see EXTRA below). Default "tr,w1252"; --extra "" gives the plan's
//              Latin-1-only tables (deviation 11), 25,067 B instead of 29,485 B.
import { execFileSync } from "node:child_process";
import { writeFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createHash } from "node:crypto";
import { relevantWeak } from "./overlap.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const EXTRA = {
  // Turkish letters outside Latin-1 (Windows-1254 adds exactly these six).
  tr: "ğĞıİşŞ",
  // What Windows-1252 has beyond Latin-1.
  w1252: "€‚ƒ„…†‡ˆ‰Š‹ŒŽ‘’“”•–—˜™š›œžŸ",
};
const extra = (arg("--extra") ?? "tr,w1252").split(",").filter(Boolean).flatMap((n) => { if (!(n in EXTRA)) throw new Error("unknown --extra " + n); return [...EXTRA[n]].map((s) => s.codePointAt(0)); });

// Printable Latin-1 without the soft hyphen (which the canvas draws with zero width, see screen.rs), plus Ÿ (kept from
// the first version of the tables), plus any extras.
const text = [];
for (let c = 0x20; c < 0x100; c++) if ((c < 0x7f || c >= 0xa0) && c !== 0xad) text.push(c);
text.push(0x178, ...extra);
// Balance names are drawn after toUpperCase(): every character an upper-cased name can contain ('ß' gives "SS",
// 'µ' gives 'Μ', 'ÿ' gives 'Ÿ').
const upper = [...new Set(text.flatMap((c) => [...String.fromCodePoint(c).toUpperCase()].map((s) => s.codePointAt(0))))];
const uniq = (xs) => [...new Set(xs)].sort((a, b) => a - b);
const FONTS = [
  { id: "BOLD_30", css: "bold 30px sans-serif", size: 30, chars: uniq([..."0123456789:?"].map((s) => s.codePointAt(0))) },
  { id: "BOLD_13", css: "bold 13px sans-serif", size: 13, chars: uniq([...upper, 0x3f]) },
  { id: "BOLD_11", css: "bold 11px sans-serif", size: 11, chars: uniq([..."VOLUME?"].map((s) => s.codePointAt(0))) },
  { id: "REG_11", css: "11px sans-serif", size: 11, chars: uniq(text) },
];

let json;
if (arg("--from")) json = JSON.parse(readFileSync(arg("--from"), "utf8"));
else {
  const page = `<!DOCTYPE html><meta charset=utf-8><pre id=o></pre><script>
const FONTS=${JSON.stringify(FONTS)};
const CW=64,CH=56,OX=20,OY=12;
const c=document.createElement('canvas');c.width=CW;c.height=CH;
const g=c.getContext('2d',{willReadFrequently:true});
function bitmap(css,ch,phase){
  g.setTransform(1,0,0,1,0,0);g.fillStyle='#000';g.fillRect(0,0,CW,CH);g.fillStyle='#fff';
  g.font=css;g.textBaseline='top';g.textAlign='left';g.fillText(String.fromCodePoint(ch),OX+phase/4,OY);
  const d=g.getImageData(0,0,CW,CH).data;
  let x0=CW,y0=CH,x1=-1,y1=-1;
  for(let y=0;y<CH;y++)for(let x=0;x<CW;x++)if(d[(y*CW+x)*4]>0){x0=Math.min(x0,x);x1=Math.max(x1,x);y0=Math.min(y0,y);y1=Math.max(y1,y)}
  if(x1<0)return{x:0,y:0,w:0,h:0,cov:[]};
  if(x0===0||y0===0||x1===CW-1||y1===CH-1)throw new Error('glyph '+ch+' touches the scratch canvas edge');
  const cov=[];for(let y=y0;y<=y1;y++)for(let x=x0;x<=x1;x++)cov.push(d[(y*CW+x)*4]);
  return{x:x0-OX,y:y0-OY,w:x1-x0+1,h:y1-y0+1,cov};
}
const big=document.createElement('canvas').getContext('2d');
function units(css,ch){big.font=css.replace(/\\d+px/,'2048px');return big.measureText(String.fromCodePoint(...[].concat(ch))).width}
const out={};
for(const f of FONTS){
  const glyphs=f.chars.map(ch=>({ch,adv:units(f.css,ch),shapes:[0,1,2,3].map(p=>bitmap(f.css,ch,p))}));
  const kern=[];
  for(const a of f.chars)for(const b of f.chars){const k=units(f.css,[a,b])-units(f.css,a)-units(f.css,b);if(Math.abs(k)>1e-9)kern.push([a,b,k])}
  out[f.id]={size:f.size,css:f.css,glyphs,kern};
}
document.getElementById('o').textContent='@@'+JSON.stringify(out)+'@@';
</script>`;
  const dir = mkdtempSync(join(tmpdir(), "oled-gen-"));
  let dom;
  try {
    writeFileSync(join(dir, "extract.html"), page);
    dom = execFileSync(join(here, "chromium-run.sh"), [join(dir, "extract.html")], { maxBuffer: 1 << 28 }).toString();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
  const parts = dom.split("@@");
  if (parts.length < 3) throw new Error("no output from Chromium: " + dom.slice(0, 300));
  json = JSON.parse(parts[1]);
  // Only the version string, but still with no desktop environment (no DISPLAY, Wayland or session bus).
  json.engine = execFileSync("env", ["-i", "PATH=/usr/bin:/bin", "HOME=/nonexistent", "chromium", "--version"]).toString().trim();
}
if (arg("--raw-out")) writeFileSync(arg("--raw-out"), JSON.stringify(json));
for (const f of FONTS) {
  const got = json[f.id]?.glyphs.map((g) => g.ch).join(",");
  if (got !== f.chars.join(",")) throw new Error(`${f.id}: the raw file has other characters than asked for (--extra?)`);
}

// Provenance: which font files fontconfig gives `sans-serif` (what Chromium used), and their hashes.
const fontFile = (pat) => execFileSync("fc-match", ["-f", "%{file}", pat]).toString();
const sha = (p) => createHash("sha256").update(readFileSync(p)).digest("hex").slice(0, 16);
const files = ["sans-serif", "sans-serif:bold"].map((p) => { const f = fontFile(p); return `${f.split("/").pop()} sha256 ${sha(f)}`; });

// ---- emit Rust
let o = `//! GENERATED by tools/oled-glyphs/gen.mjs. Do not edit: regenerate (see the tool's usage line).
//! Source: Noto Sans (${files.join(", ")}) as rasterised by
//! headless ${json.engine ?? "Chromium"} (2D canvas), \`sans-serif\`, grayscale anti-aliasing, 4 subpixel phases.${extra.length ? `\n//! Extra characters beyond Latin-1: ${String.fromCodePoint(...extra)}` : ""}
//!
//! Per font: a glyph table sorted by character (advance in 1/2048 em, and for each of the four quarter-pixel
//! phases the pixels whose coverage is above 127, as a bit mask over their bounding box), pair kerning in the same
//! units, and the partly covered pixels (coverage 1..127) whose exact value can decide a pixel where glyphs of one
//! line overlap (found exhaustively by tools/oled-glyphs/overlap.mjs). All other partial coverage is dropped: it can
//! never reach the threshold \`screen.ts\` applies.

#![cfg_attr(rustfmt, rustfmt::skip)]

pub struct Shape {
    pub x: i8,
    pub y: i8,
    pub w: u8,
    pub h: u8,
    /// Byte offset of the mask (rows of \`w\` bits, most significant bit first, no row padding).
    pub off: u16,
}
pub struct Glyph {
    pub ch: u16,
    pub adv: u16,
    pub shapes: [Shape; 4],
}
/// (glyph, phase, x, y, coverage): sorted by glyph, then phase.
pub type Weak = (u16, u8, i8, i8, u8);
pub struct Font {
    pub size: u32,
    pub glyphs: &'static [Glyph],
    pub kern: &'static [(u16, u16, i16)],
    pub weak: &'static [Weak],
    pub bits: &'static [u8],
}

`;
let total = 0;
const stats = [];
for (const F of FONTS) {
  const id = F.id, f = json[id];
  const rel = relevantWeak(f);
  const pool = [];
  const seen = new Map();
  const weak = [];
  const shapeOf = (gl, p) => {
    const s = gl.shapes[p];
    // strong mask over the bounding box of the pixels above 127
    let x0 = 1e9, y0 = 1e9, x1 = -1, y1 = -1;
    for (let r = 0; r < s.h; r++) for (let c = 0; c < s.w; c++) if (s.cov[r * s.w + c] > 127) { x0 = Math.min(x0, c); x1 = Math.max(x1, c); y0 = Math.min(y0, r); y1 = Math.max(y1, r); }
    for (const i of rel.get(gl.ch)[p]) weak.push([gl.ch, p, s.x + (i % s.w), s.y + Math.floor(i / s.w), s.cov[i]]);
    if (x1 < 0) return { x: 0, y: 0, w: 0, h: 0, off: 0 };
    const w = x1 - x0 + 1, h = y1 - y0 + 1;
    let bits = "";
    for (let r = y0; r <= y1; r++) for (let c = x0; c <= x1; c++) bits += s.cov[r * s.w + c] > 127 ? "1" : "0";
    const bytes = [];
    for (let i = 0; i < bits.length; i += 8) bytes.push(parseInt(bits.slice(i, i + 8).padEnd(8, "0"), 2));
    const key = w + "x" + h + ":" + bytes.join(",");
    let off = seen.get(key);
    if (off === undefined) { off = pool.length; pool.push(...bytes); seen.set(key, off); }
    return { x: s.x + x0, y: s.y + y0, w, h, off };
  };
  let g = "";
  for (const gl of f.glyphs) {
    if (!Number.isInteger(gl.adv) || gl.adv <= 0 || gl.adv > 65535) throw new Error("advance " + gl.ch + " " + gl.adv);
    if (gl.ch > 0xffff) throw new Error("only the BMP fits a u16: " + gl.ch);
    const sh = [0, 1, 2, 3].map((p) => { const s = shapeOf(gl, p); for (const v of [s.x, s.y]) if (v < -128 || v > 127) throw new Error("range"); return `Shape { x: ${s.x}, y: ${s.y}, w: ${s.w}, h: ${s.h}, off: ${s.off} }`; }).join(", ");
    g += `    Glyph { ch: ${gl.ch}, adv: ${gl.adv}, shapes: [${sh}] },\n`;
  }
  if (pool.length > 65535) throw new Error("pool too big");
  for (const k of f.kern) if (!Number.isInteger(k[2]) || Math.abs(k[2]) > 32767) throw new Error("kern " + k);
  weak.sort((a, b) => a[0] - b[0] || a[1] - b[1] || a[3] - b[3] || a[2] - b[2]);
  o += `static ${id}_BITS: [u8; ${pool.length}] = [${pool.join(",")}];\nstatic ${id}_GLYPHS: [Glyph; ${f.glyphs.length}] = [\n${g}];\nstatic ${id}_KERN: [(u16, u16, i16); ${f.kern.length}] = [${f.kern.map((k) => `(${k[0]},${k[1]},${k[2]})`).join(",")}];\nstatic ${id}_WEAK: [Weak; ${weak.length}] = [${weak.map((w) => `(${w.join(",")})`).join(",")}];\n`;
  o += `pub static ${id}: Font = Font { size: ${f.size}, glyphs: &${id}_GLYPHS, kern: &${id}_KERN, weak: &${id}_WEAK, bits: &${id}_BITS };\n\n`;
  const bytes = pool.length + f.glyphs.length * 28 + f.kern.length * 6 + weak.length * 6;
  total += bytes;
  stats.push(`${id}: glyphs ${f.glyphs.length}, kern pairs ${f.kern.length}, mask pool ${pool.length} B, weak px ${weak.length}, rodata ${bytes} B`);
}
stats.push(`TOTAL rodata ${total} B`);
process.stderr.write(stats.join("\n") + "\n");
process.stdout.write(o.replace(/\n+$/, "\n"));
