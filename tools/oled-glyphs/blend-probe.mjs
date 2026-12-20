// Dev-only (added by the verifier): measures how Chromium's canvas composites overlapping glyphs (dst = what is
// there, src = the next glyph's coverage) and checks candidate 8-bit formulas against every distinct sample.
// usage: node blend-probe.mjs      (runs headless Chromium through chromium-run.sh)
import { execFileSync } from "node:child_process";
import { writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
const here = dirname(fileURLToPath(import.meta.url));
const page = `<!DOCTYPE html><meta charset=utf-8><pre id=o></pre><script>
const W=48,H=40;const c=document.createElement('canvas');c.width=W;c.height=H;const g=c.getContext('2d',{willReadFrequently:true});
let seed=99;const rnd=()=>((seed=(Math.imul(seed,1664525)+1013904223)>>>0)/4294967296);
const chars=[];for(let x=0x21;x<0x7f;x++)chars.push(String.fromCharCode(x));for(let x=0xa1;x<0x100;x++)if(x!==0xad)chars.push(String.fromCharCode(x));
const fonts=['11px sans-serif','bold 13px sans-serif','bold 30px sans-serif','bold 11px sans-serif'];
const draw=(list)=>{g.setTransform(1,0,0,1,0,0);g.fillStyle='#000';g.fillRect(0,0,W,H);g.fillStyle='#fff';g.textBaseline='top';for(const [f,ch,x] of list){g.font=f;g.fillText(ch,x,8)}return g.getImageData(0,0,W,H).data};
const seen=new Map();
for(let n=0;n<6000;n++){
  const f=fonts[Math.floor(rnd()*fonts.length)], a=chars[Math.floor(rnd()*chars.length)], b=chars[Math.floor(rnd()*chars.length)];
  const xa=10+Math.floor(rnd()*16)/4, xb=10+Math.floor(rnd()*24)/4;
  const A=draw([[f,a,xa]]),B=draw([[f,b,xb]]),AB=draw([[f,a,xa],[f,b,xb]]);
  for(let i=0;i<W*H;i++){const va=A[i*4],vb=B[i*4];if(va&&vb&&va<255&&vb<255){const k=va+','+vb+','+AB[i*4];seen.set(k,(seen.get(k)??0)+1)}}
}
document.getElementById('o').textContent='@@'+JSON.stringify([...seen.keys()])+'@@';
</script>
`;
const dir = mkdtempSync(join(tmpdir(), "oled-blend-"));
let dom;
try {
  writeFileSync(join(dir, "blend.html"), page);
  dom = execFileSync(join(here, "chromium-run.sh"), [join(dir, "blend.html")], { maxBuffer: 1 << 28 }).toString();
} finally {
  rmSync(dir, { recursive: true, force: true });
}
const T = JSON.parse(dom.split("@@")[1]).map((k) => k.split(",").map(Number));
const F = {
  "pre-work model: src + round(dst*(255-src)/255)": (d, s) => s + ((d * (255 - s) + 128 + ((d * (255 - s) + 128) >> 8)) >> 8),
  "src + floor(dst*(255-src)/255)": (d, s) => s + Math.floor((d * (255 - s)) / 255),
  "src + (dst*(255-src))>>8": (d, s) => s + ((d * (255 - s)) >> 8),
  "src + (dst*(256-src))>>8 (SkBlendARGB32 / SkPMSrcOver)": (d, s) => s + ((d * (256 - s)) >> 8),
  "lowp lerp (v+255)>>8": (d, s) => (d * (255 - s) + 255 * s + 255) >> 8,
  "float lerp, round": (d, s) => Math.round(d + ((255 - d) * s) / 255),
};

console.log("samples (distinct dst,src,result):", T.length);
for (const [n, f] of Object.entries(F)) {
  let bad = 0, badThr = 0; for (const [d, s, r] of T) { const m = f(d, s); if (m !== r) bad++; if ((m > 127) !== (r > 127)) badThr++; }
  console.log(String(bad).padStart(6), "mismatching values,", String(badThr).padStart(5), "flip the >127 threshold:", n);
}
