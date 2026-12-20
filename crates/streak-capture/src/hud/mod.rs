//! Fortnite HUD elimination-counter reader (screen analysis of our own WGC frames, never the game).
//!
//! * [`HudLayout`]: ROI rectangle of the elimination counter, anchored to the top-right corner.
//! * [`read_elim_counter`]: pure CPU reader on a small BGRA crop of that ROI (segmentation by
//!   "near-white, low-saturation" pixels + digit template matching). Returns `None` when unsure.
//! * [`HudProbe`]: copies only the ROI (a few KB) of a GPU frame into double-buffered staging textures and
//!   reads the previous copy back without blocking.
//!   Full frames are never read back.
//! * [`ElimCounter`]: debounce state machine that turns samples into "new kills".
//!
//! Measured on one 1920x1080 clip, default HUD scale (German client): digit glyphs are 12-14 px wide and
//! 14-15 px tall, row 1 (eliminations) spans x 1564..1577, y 43..58; the skull icon starts at x~1591;
//! row 2 (players left) is 36 px below, row 3 (storm timer) 72 px below.
//! Assumed / unverified: other HUD scales (offset from the right edge scales with the HUD), ultrawide and
//! 4:3 stretched (we anchor to the right edge and scale by height only), other resolutions (scale by
//! height), seasonal font changes.

mod probe;
mod templates;

pub use probe::{HudProbe, HudSample};

use templates::{GH, GW, TEMPLATES};

// ROI at 1080p, default HUD scale (measured). Right edge sits 334 px from the frame's right edge.
const ROI_RIGHT_INSET: f32 = 334.0;
const ROI_TOP: f32 = 38.0;
const ROI_W: f32 = 76.0;
const ROI_H: f32 = 26.0;
/// Right edge of the digits, relative to the ROI's right edge (measured: 10 px at scale 1).
const DIGIT_RIGHT_INSET: f32 = 10.0;

/// Pixel rectangle in frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roi {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Geometry of the elimination-counter ROI for a given frame size and HUD scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudLayout {
    pub roi: Roi,
}

impl HudLayout {
    /// `hud_scale` is Fortnite's HUD Scale setting as a factor (1.0 = default). Scale = frame_h/1080 *
    /// hud_scale; the ROI is anchored to the top-right corner (the HUD scale anchoring is assumed).
    pub fn new(frame_w: u32, frame_h: u32, hud_scale: f32) -> Self {
        let s = frame_h as f32 / 1080.0 * hud_scale.clamp(0.25, 4.0);
        let w = ((ROI_W * s).round() as u32).clamp(1, frame_w);
        let h = ((ROI_H * s).round() as u32).clamp(1, frame_h);
        let right = frame_w.saturating_sub((ROI_RIGHT_INSET * s).round() as u32);
        let x = right.saturating_sub(w);
        let y = ((ROI_TOP * s).round() as u32).min(frame_h - h);
        Self {
            roi: Roi {
                x,
                y,
                w: w.min(frame_w - x),
                h,
            },
        }
    }
}

const MASK_MIN: i32 = 200; // min(R,G,B) of a text pixel
const MASK_RANGE: i32 = 45; // max-min of a text pixel (low saturation)
const SOFT_LO: f32 = 160.0;
const SOFT_SPAN: f32 = 40.0;
/// Reject a template match worse than this (mean abs difference of coverage grids, 0..1).
const MAX_DIST: f32 = 0.30;
/// Best match must beat the runner-up by this ratio, otherwise the glyph is ambiguous.
const MAX_RATIO: f32 = 0.92;

struct Glyph {
    digit: u8,
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
    dist: f32,
}

/// Reads the elimination counter from a BGRA crop of the ROI (see [`HudLayout`]). `None` when no
/// clean 1-3 digit number is present (lobby, map, menus, spectate, noisy background).
pub fn read_elim_counter(bgra: &[u8], width: u32, height: u32, stride: u32) -> Option<u32> {
    let (w, h, stride) = (width as usize, height as usize, stride as usize);
    if w < 8 || h < 8 || stride < w * 4 || bgra.len() < stride * (h - 1) + w * 4 {
        return None;
    }
    let s = height as f32 / ROI_H;
    let mut mask = vec![false; w * h];
    let mut soft = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let p = &bgra[y * stride + x * 4..y * stride + x * 4 + 3];
            let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
            let mn = b.min(g).min(r);
            let mx = b.max(g).max(r);
            if mx - mn <= MASK_RANGE {
                mask[y * w + x] = mn >= MASK_MIN;
                soft[y * w + x] = ((mn as f32 - SOFT_LO) / SOFT_SPAN).clamp(0.0, 1.0);
            }
        }
    }
    // Connected components (8-neighbourhood).
    let mut seen = vec![false; w * h];
    let mut comps: Vec<(u32, u32, u32, u32, usize)> = Vec::new(); // x0,y0,x1(excl),y1(excl),area
    let mut stack = Vec::new();
    for sy in 0..h {
        for sx in 0..w {
            if !mask[sy * w + sx] || seen[sy * w + sx] {
                continue;
            }
            let (mut x0, mut y0, mut x1, mut y1, mut area) = (sx, sy, sx, sy, 0usize);
            seen[sy * w + sx] = true;
            stack.push((sx, sy));
            while let Some((cx, cy)) = stack.pop() {
                area += 1;
                x0 = x0.min(cx);
                x1 = x1.max(cx);
                y0 = y0.min(cy);
                y1 = y1.max(cy);
                for ny in cy.saturating_sub(1)..=(cy + 1).min(h - 1) {
                    for nx in cx.saturating_sub(1)..=(cx + 1).min(w - 1) {
                        if mask[ny * w + nx] && !seen[ny * w + nx] {
                            seen[ny * w + nx] = true;
                            stack.push((nx, ny));
                        }
                    }
                }
            }
            comps.push((x0 as u32, y0 as u32, x1 as u32 + 1, y1 as u32 + 1, area));
        }
    }
    comps.sort_by_key(|c| c.0);
    let digit_area = (6.0 * s * s) as usize;
    let mut glyphs: Vec<Glyph> = Vec::new();
    for &(x0, y0, x1, y1, area) in &comps {
        let (cw, ch) = ((x1 - x0) as f32, (y1 - y0) as f32);
        if area < digit_area && ch < 9.0 * s {
            continue; // speck
        }
        if ch < 11.0 * s || ch > 18.0 * s || cw > 34.0 * s {
            return None; // something white that is not a digit (icon, cloud, UI)
        }
        let mut out = Vec::new();
        if !recognize(&soft, w, x0, x1, y0, y1, s, 0, &mut out) {
            return None;
        }
        glyphs.extend(out);
    }
    if glyphs.is_empty() || glyphs.len() > 3 {
        return None;
    }
    // Geometry: same top/bottom, near-contiguous, right-aligned at the expected place.
    let top = glyphs[0].y0 as f32;
    let bot = glyphs[0].y1 as f32;
    if glyphs
        .iter()
        .any(|g| (g.y0 as f32 - top).abs() > 2.5 * s || (g.y1 as f32 - bot).abs() > 2.5 * s)
    {
        return None;
    }
    if top < 2.0 * s || top > 10.0 * s {
        return None;
    }
    let right = glyphs.last().unwrap().x1 as f32;
    let expect = w as f32 - DIGIT_RIGHT_INSET * (h as f32 / ROI_H);
    if (right - expect).abs() > 5.0 * s {
        return None;
    }
    if glyphs
        .windows(2)
        .any(|p| p[1].x0 as f32 - p[0].x1 as f32 > 5.0 * s)
    {
        return None;
    }
    if glyphs.len() > 1 && glyphs[0].digit == 0 {
        return None;
    }
    Some(glyphs.iter().fold(0u32, |a, g| a * 10 + g.digit as u32))
}

/// Recognise the glyph(s) in columns `x0..x1`; merged glyphs are split at the column that gives the
/// best total template distance.
#[allow(clippy::too_many_arguments)]
fn recognize(
    soft: &[f32],
    w: usize,
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
    s: f32,
    depth: u32,
    out: &mut Vec<Glyph>,
) -> bool {
    let cw = (x1 - x0) as f32;
    if cw <= 16.0 * s
        && let Some((d, dist)) = match_glyph(soft, w, x0, x1, y0, y1)
    {
        out.push(Glyph {
            digit: d,
            x0,
            x1,
            y0,
            y1,
            dist,
        });
        return true;
    }
    if depth >= 2 || cw < 15.5 * s {
        return false;
    }
    let lo = x0 + (4.0 * s).ceil() as u32;
    let hi = x1.saturating_sub((4.0 * s).ceil() as u32);
    let mut best: Option<(f32, Vec<Glyph>)> = None;
    for c in lo..=hi {
        let mut parts = Vec::new();
        if recognize(soft, w, x0, c, y0, y1, s, depth + 1, &mut parts)
            && recognize(soft, w, c, x1, y0, y1, s, depth + 1, &mut parts)
        {
            let score: f32 = parts.iter().map(|g| g.dist).sum::<f32>() / parts.len() as f32;
            if best.as_ref().is_none_or(|b| score < b.0) {
                best = Some((score, parts));
            }
        }
    }
    match best {
        Some((_, parts)) => {
            out.extend(parts);
            true
        }
        None => false,
    }
}

/// Area-average the coverage inside the box to the template grid and pick the nearest template.
fn match_glyph(soft: &[f32], w: usize, x0: u32, x1: u32, y0: u32, y1: u32) -> Option<(u8, f32)> {
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if bw < 3 || bh < 6 {
        return None;
    }
    let mut feat = [0f32; GW * GH];
    for j in 0..GH {
        let ya = j as f32 * bh as f32 / GH as f32;
        let yb = (j + 1) as f32 * bh as f32 / GH as f32;
        let (ya_i, yb_i) = (
            ya.floor() as usize,
            (yb.ceil() as usize).max(ya.floor() as usize + 1),
        );
        for i in 0..GW {
            let xa = i as f32 * bw as f32 / GW as f32;
            let xb = (i + 1) as f32 * bw as f32 / GW as f32;
            let (xa_i, xb_i) = (
                xa.floor() as usize,
                (xb.ceil() as usize).max(xa.floor() as usize + 1),
            );
            let (mut sum, mut n) = (0.0, 0.0);
            for yy in ya_i..yb_i.min(bh) {
                for xx in xa_i..xb_i.min(bw) {
                    sum += soft[(y0 as usize + yy) * w + x0 as usize + xx];
                    n += 1.0;
                }
            }
            feat[j * GW + i] = if n > 0.0 { sum / n } else { 0.0 };
        }
    }
    let mut best = (f32::MAX, 0u8);
    let mut second = f32::MAX;
    for (d, t) in TEMPLATES.iter().enumerate() {
        let dist = t
            .iter()
            .zip(feat.iter())
            .map(|(&a, &b)| (a as f32 / 255.0 - b).abs())
            .sum::<f32>()
            / (GW * GH) as f32;
        if dist < best.0 {
            second = best.0;
            best = (dist, d as u8);
        } else if dist < second {
            second = dist;
        }
    }
    (best.0 <= MAX_DIST && best.0 <= second * MAX_RATIO).then_some((best.1, best.0))
}

/// Debounce: turns noisy counter samples into "new kills".
///
/// A kill is reported only when a value above the baseline is read on 2 consecutive samples. `None`
/// samples are ignored. The first stable read sets the baseline silently; a decrease (new match) or a
/// jump above [`ElimCounter::MAX_JUMP`] resets the baseline instead of reporting.
#[derive(Debug, Default, Clone)]
pub struct ElimCounter {
    baseline: Option<u32>,
    pending: Option<u32>,
    /// Last sample, used for the "first stable read" rule.
    last: Option<u32>,
}

impl ElimCounter {
    pub const MAX_JUMP: u32 = 5;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn baseline(&self) -> Option<u32> {
        self.baseline
    }

    /// Returns the number of new kills confirmed by this sample, if any.
    pub fn on_sample(&mut self, sample: Option<u32>) -> Option<u32> {
        let v = sample?;
        let Some(base) = self.baseline else {
            // Baseline needs two equal consecutive reads.
            if self.last == Some(v) {
                self.baseline = Some(v);
            }
            self.last = Some(v);
            return None;
        };
        if v == base {
            self.pending = None;
            return None;
        }
        if v < base || v - base > Self::MAX_JUMP {
            // New match or garbage: re-learn the baseline from this value.
            self.baseline = None;
            self.pending = None;
            self.last = Some(v);
            return None;
        }
        if self.pending == Some(v) {
            self.baseline = Some(v);
            self.pending = None;
            return Some(v - base);
        }
        self.pending = Some(v);
        None
    }
}

#[cfg(test)]
mod tests;
