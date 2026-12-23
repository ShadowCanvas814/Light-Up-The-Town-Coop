//! Runtime pure-Rust LUTT-palette keycap & 4-key movement cluster (`T_Key_WASD`) PNG compositors.

use crate::png_codec::encode_png_rgba;
use crate::vector_font::{char_segments, normalize_keycap_label};

const INK: [u8; 4] = [0x3B, 0x2B, 0x23, 0xFF];
const CREAM: [u8; 4] = [0xFF, 0xF8, 0xE7, 0xFF];
const CREAM_HI: [u8; 4] = [0xFF, 0xFD, 0xF6, 0xFF];
const BEVEL: [u8; 4] = [0xDF, 0xCA, 0xA4, 0xFF];
const SHADOW: [u8; 4] = [0x3B, 0x2B, 0x23, 0x26];

struct RasterCanvas {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

impl RasterCanvas {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, data: vec![0u8; w * h * 4] }
    }

    fn blend(&mut self, x: usize, y: usize, col: [u8; 4], cov: f32) {
        if x >= self.w || y >= self.h || cov <= 0.0 {
            return;
        }
        let sa = (col[3] as f32 / 255.0) * cov.clamp(0.0, 1.0);
        if sa <= 0.0001 {
            return;
        }
        let i = (y * self.w + x) * 4;
        let da = self.data[i + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0001 {
            return;
        }
        for c in 0..3 {
            let sc = col[c] as f32 / 255.0;
            let dc = self.data[i + c] as f32 / 255.0;
            let oc = (sc * sa + dc * da * (1.0 - sa)) / out_a;
            self.data[i + c] = (oc.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        self.data[i + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    fn draw_rrect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        fill: Option<[u8; 4]>,
        stroke: Option<([u8; 4], f32)>,
    ) {
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;
        let rr = r.min(hw).min(hh);
        let pad = stroke.map(|s| s.1).unwrap_or(0.0) + 2.5;
        let ix0 = (x - pad).floor().max(0.0) as usize;
        let iy0 = (y - pad).floor().max(0.0) as usize;
        let ix1 = (x + w + pad).ceil().min(self.w as f32) as usize;
        let iy1 = (y + h + pad).ceil().min(self.h as f32) as usize;
        let aa = 0.85_f32;
        for py_i in iy0..iy1 {
            let py = py_i as f32 + 0.5 - cy;
            for px_i in ix0..ix1 {
                let px = px_i as f32 + 0.5 - cx;
                let qx = px.abs() - (hw - rr);
                let qy = py.abs() - (hh - rr);
                let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rr;
                if let Some(fc) = fill {
                    let cov = ((aa - d) / (2.0 * aa)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend(px_i, py_i, fc, cov);
                    }
                }
                if let Some((sc, sw)) = stroke {
                    let sd = d.abs() - sw * 0.5;
                    let cov = ((aa - sd) / (2.0 * aa)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend(px_i, py_i, sc, cov);
                    }
                }
            }
        }
    }

    fn draw_capsule(&mut self, ax: f32, ay: f32, bx: f32, by: f32, r: f32, col: [u8; 4]) {
        let pad = r + 2.0;
        let ix0 = (ax.min(bx) - pad).floor().max(0.0) as usize;
        let iy0 = (ay.min(by) - pad).floor().max(0.0) as usize;
        let ix1 = (ax.max(bx) + pad).ceil().min(self.w as f32) as usize;
        let iy1 = (ay.max(by) + pad).ceil().min(self.h as f32) as usize;
        let bax = bx - ax;
        let bay = by - ay;
        let denom = (bax * bax + bay * bay).max(1e-8);
        let aa = 0.85_f32;
        for py_i in iy0..iy1 {
            let py = py_i as f32 + 0.5;
            for px_i in ix0..ix1 {
                let px = px_i as f32 + 0.5;
                let t = (((px - ax) * bax + (py - ay) * bay) / denom).clamp(0.0, 1.0);
                let dx = (px - ax) - bax * t;
                let dy = (py - ay) - bay * t;
                let d = (dx * dx + dy * dy).sqrt() - r;
                let cov = ((aa - d) / (2.0 * aa)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(px_i, py_i, col, cov);
                }
            }
        }
    }

    fn draw_keycap(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, stroke_w: f32, label: &str) {
        let s = (h / 100.0).max(0.5);
        let bevel = (h * 0.11).clamp(3.0 * s, 8.0 * s);
        self.draw_rrect(x + 1.5 * s, y + 3.0 * s, w, h, r, Some(SHADOW), None);
        self.draw_rrect(x, y, w, h, r, Some(BEVEL), None);
        let top_h = (h - bevel).max(h * 0.72);
        self.draw_rrect(
            x + 1.5 * s,
            y + 1.0 * s,
            w - 3.0 * s,
            top_h,
            (r - 1.0 * s).max(2.0),
            Some(CREAM),
            None,
        );
        let hi_h = (top_h * 0.22).clamp(2.5 * s, 9.0 * s);
        self.draw_rrect(
            x + r * 0.55,
            y + 2.5 * s,
            (w - r * 1.1).max(2.0),
            hi_h,
            hi_h * 0.5,
            Some(CREAM_HI),
            None,
        );
        self.draw_rrect(x, y, w, h, r, None, Some((INK, stroke_w)));

        let norm = normalize_keycap_label(label);
        let chars: Vec<char> = norm.chars().collect();
        if chars.is_empty() {
            return;
        }
        let n = chars.len() as f32;
        let max_w = w * 0.74;
        let max_h = match chars.len() {
            1 => h * 0.52,
            2 => h * 0.42,
            3 => h * 0.34,
            _ => h * 0.27,
        };
        let char_aspect = 0.66_f32;
        let gap_ratio = 0.22_f32;
        let unit_w = n * char_aspect + (n - 1.0).max(0.0) * gap_ratio;
        let ch_h = max_h.min(max_w / unit_w);
        let ch_w = ch_h * char_aspect;
        let gap = ch_h * gap_ratio;
        let total_w = n * ch_w + (n - 1.0).max(0.0) * gap;
        let mut cx = x + (w - total_w) * 0.5;
        let cy = y + (top_h - ch_h) * 0.5 + 1.0 * s;
        let radius = (ch_h * 0.115).clamp(1.6 * s, 6.2 * s);
        for ch in chars {
            for &(ax, ay, bx, by) in char_segments(ch) {
                self.draw_capsule(
                    cx + ax * ch_w,
                    cy + ay * ch_h,
                    cx + bx * ch_w,
                    cy + by * ch_h,
                    radius,
                    INK,
                );
            }
            cx += ch_w + gap;
        }
    }
}

/// Dynamically rasterizes a cozy LUTT-styled `256x256` RGBA PNG single keycap for any UE5 key or short label.
pub fn compose_single_keycap_png(label: &str) -> Vec<u8> {
    let mut canvas = RasterCanvas::new(256, 256);
    canvas.draw_keycap(24.0, 28.0, 208.0, 200.0, 40.0, 11.0, label);
    encode_png_rgba(256, 256, &canvas.data)
}

/// Dynamically rasterizes a cozy LUTT-styled `512x512` RGBA PNG inverted-T 4-key movement cluster
/// (`Ampersand` / `T_Key_WASD` replacement when players remap `IA_Move_H` to ESDF, ZQSD, Arrows, etc.).
pub fn compose_movement_cluster_png(up: &str, left: &str, down: &str, right: &str) -> Vec<u8> {
    let mut canvas = RasterCanvas::new(512, 512);
    let sz = 152.0_f32;
    let r = 30.0_f32;
    let sw = 9.2_f32;
    // Inverted-T centered inside 512x512 with crisp 16px separation
    canvas.draw_keycap(180.0, 88.0, sz, sz, r, sw, up);
    canvas.draw_keycap(12.0, 264.0, sz, sz, r, sw, left);
    canvas.draw_keycap(180.0, 264.0, sz, sz, r, sw, down);
    canvas.draw_keycap(348.0, 264.0, sz, sz, r, sw, right);
    encode_png_rgba(512, 512, &canvas.data)
}
