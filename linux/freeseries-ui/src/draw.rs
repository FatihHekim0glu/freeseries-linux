//! Helpers for drawing into a `SharedPixelBuffer` (the live spectrum, meters, the EQ grid): a small RGBA canvas
//! with alpha-blended rectangles and anti-aliased lines, and a PNG writer (used by the screenshot feature and tests).
//! Pages build the `Canvas` once, redraw into it, and hand `canvas.image()` to an `in property <image>`.
//! The `Image` shares the buffer, so reuse costs one allocation per frame at most; set a page's analyser
//! property only while the page is visible.
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub buf: SharedPixelBuffer<Rgba8Pixel>,
}

/// 0xRRGGBBAA
pub fn rgba(c: u32) -> Rgba8Pixel {
    Rgba8Pixel { r: (c >> 24) as u8, g: (c >> 16) as u8, b: (c >> 8) as u8, a: c as u8 }
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas { w, h, buf: SharedPixelBuffer::new(w, h) }
    }
    pub fn clear(&mut self) {
        self.buf.make_mut_slice().fill(Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 });
    }
    pub fn image(&self) -> Image {
        Image::from_rgba8(self.buf.clone())
    }
    /// Source-over blend of `c` (straight alpha) at (x, y), clipped. `cov` scales the alpha (anti-aliasing).
    pub fn blend(&mut self, x: i32, y: i32, c: Rgba8Pixel, cov: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let a = (c.a as f32 / 255.0) * cov.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let p = &mut self.buf.make_mut_slice()[(y as u32 * self.w + x as u32) as usize];
        let pa = p.a as f32 / 255.0;
        let oa = a + pa * (1.0 - a);
        let mix = |s: u8, d: u8| -> u8 { (((s as f32 * a) + (d as f32 * pa * (1.0 - a))) / oa) as u8 };
        *p = Rgba8Pixel { r: mix(c.r, p.r), g: mix(c.g, p.g), b: mix(c.b, p.b), a: (oa * 255.0) as u8 };
    }
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba8Pixel) {
        for yy in y.max(0)..(y + h).min(self.h as i32) {
            for xx in x.max(0)..(x + w).min(self.w as i32) {
                self.blend(xx, yy, c, 1.0);
            }
        }
    }
    /// Xiaolin Wu anti-aliased line, 1 px wide.
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, c: Rgba8Pixel) {
        let steep = (y1 - y0).abs() > (x1 - x0).abs();
        let (mut x0, mut y0, mut x1, mut y1) = if steep { (y0, x0, y1, x1) } else { (x0, y0, x1, y1) };
        if x0 > x1 {
            std::mem::swap(&mut x0, &mut x1);
            std::mem::swap(&mut y0, &mut y1);
        }
        let dx = x1 - x0;
        let grad = if dx == 0.0 { 1.0 } else { (y1 - y0) / dx };
        let mut y = y0;
        let mut x = x0.round();
        y += grad * (x - x0);
        while x <= x1.round() {
            let (yi, f) = (y.floor(), y - y.floor());
            if steep {
                self.blend(yi as i32, x as i32, c, 1.0 - f);
                self.blend(yi as i32 + 1, x as i32, c, f);
            } else {
                self.blend(x as i32, yi as i32, c, 1.0 - f);
                self.blend(x as i32, yi as i32 + 1, c, f);
            }
            y += grad;
            x += 1.0;
        }
    }
    pub fn polyline(&mut self, pts: &[(f32, f32)], c: Rgba8Pixel) {
        for w in pts.windows(2) {
            self.line(w[0].0, w[0].1, w[1].0, w[1].1, c);
        }
    }
    /// Fills from the curve down to `base_y` (the spectrum area under its line).
    pub fn fill_below(&mut self, pts: &[(f32, f32)], base_y: f32, c: Rgba8Pixel) {
        for w in pts.windows(2) {
            let (x0, x1) = (w[0].0, w[1].0);
            for x in x0.floor() as i32..=x1.ceil() as i32 {
                let t = if x1 > x0 { ((x as f32 - x0) / (x1 - x0)).clamp(0.0, 1.0) } else { 0.0 };
                let y = w[0].1 + (w[1].1 - w[0].1) * t;
                for yy in y.round() as i32..base_y.round() as i32 {
                    self.blend(x, yy, c, 1.0);
                }
            }
        }
    }
}

/// Writes RGBA8 pixels as a PNG (stored deflate: no compression, no extra crate).
pub fn write_png(path: &str, w: u32, h: u32, rgba: &[Rgba8Pixel]) -> std::io::Result<()> {
    fn crc(data: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend(data);
        out.extend(&body);
        out.extend(crc(&body).to_be_bytes());
    }
    let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
    for row in rgba.chunks(w as usize) {
        raw.push(0);
        for p in row {
            raw.extend([p.r, p.g, p.b, p.a]);
        }
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    while let Some(b) = blocks.next() {
        z.push(blocks.peek().is_none() as u8);
        z.extend((b.len() as u16).to_le_bytes());
        z.extend((!(b.len() as u16)).to_le_bytes());
        z.extend(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend(((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lines_and_blends_stay_inside_the_buffer() {
        let mut c = Canvas::new(8, 8);
        c.line(-5.0, -5.0, 20.0, 20.0, rgba(0xffffffff));
        c.fill_rect(6, 6, 10, 10, rgba(0xff000080));
        assert_eq!(c.buf.as_slice()[0].a, 255);
        assert!(c.buf.as_slice()[7 * 8 + 7].a > 0);
    }
}
