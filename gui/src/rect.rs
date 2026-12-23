//! A single rectangle type used for layout, hit-testing and painting,
//! plus the [`Canvas`] drawing wrapper shared by every widget.
//!
#![allow(dead_code)] // layout helpers are shared with Phase 2 widgets
//! All coordinates are in physical (logical-surface) pixels with the
//! origin at the top-left.  Widgets never convert coordinates themselves;
//! they draw through a `&mut Canvas`.

use crate::theme::{Colour, Theme};
use ab_glyph::{Font, FontRef, point as gpoint};
use simple::Rect;
use std::collections::HashMap;

/// Axis-aligned rectangle, pixel coordinates, origin top-left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Build from normalised (0..1) coordinates relative to the window
    pub fn from_unit(x: f32, y: f32, w: f32, h: f32, theme: &Theme) -> Self {
        Self {
            x: x * theme.width as f32,
            y: y * theme.height as f32,
            w: w * theme.width as f32,
            h: h * theme.height as f32,
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn center_x(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn center_y(&self) -> f32 {
        self.y + self.h / 2.0
    }

    /// True if `other` lies entirely inside this rectangle (sharing an
    /// edge is allowed)
    pub fn contains_rect(&self, other: &RectF) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// True if the point is inside.  Left/top inclusive, right/bottom exclusive.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Shrink by `d` on every side (clamped to zero size)
    pub fn inset(&self, d: f32) -> Self {
        self.inset_xy(d, d)
    }

    /// Inset by separate horizontal / vertical amounts
    pub fn inset_xy(&self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - 2.0 * dx).max(0.0),
            h: (self.h - 2.0 * dy).max(0.0),
        }
    }

    /// Grow by `d` on every side
    pub fn expand(&self, d: f32) -> Self {
        self.inset(-d)
    }

    /// Split off the top `h` pixels; returns (top, rest)
    pub fn split_top(&self, h: f32) -> (Self, Self) {
        let h = h.clamp(0.0, self.h);
        (
            Self::new(self.x, self.y, self.w, h),
            Self::new(self.x, self.y + h, self.w, self.h - h),
        )
    }

    /// Split off the bottom `h` pixels; returns (rest, bottom)
    pub fn split_bottom(&self, h: f32) -> (Self, Self) {
        let h = h.clamp(0.0, self.h);
        (
            Self::new(self.x, self.y, self.w, self.h - h),
            Self::new(self.x, self.y + self.h - h, self.w, h),
        )
    }

    /// Split off the left `w` pixels; returns (left, rest)
    pub fn split_left(&self, w: f32) -> (Self, Self) {
        let w = w.clamp(0.0, self.w);
        (
            Self::new(self.x, self.y, w, self.h),
            Self::new(self.x + w, self.y, self.w - w, self.h),
        )
    }

    /// Split off the right `w` pixels; returns (rest, right)
    pub fn split_right(&self, w: f32) -> (Self, Self) {
        let w = w.clamp(0.0, self.w);
        (
            Self::new(self.x, self.y, self.w - w, self.h),
            Self::new(self.x + self.w - w, self.y, w, self.h),
        )
    }

    /// Divide into `n` equal columns with `gap` between them
    pub fn columns(&self, n: usize, gap: f32) -> Vec<Self> {
        if n == 0 {
            return Vec::new();
        }
        let total_gap = gap * (n.saturating_sub(1)) as f32;
        let cw = ((self.w - total_gap) / n as f32).max(0.0);
        (0..n)
            .map(|i| Self::new(self.x + i as f32 * (cw + gap), self.y, cw, self.h))
            .collect()
    }

    /// Clip to `bounds`
    pub fn intersect(&self, bounds: &Self) -> Self {
        let x = self.x.max(bounds.x);
        let y = self.y.max(bounds.y);
        let r = self.right().min(bounds.right());
        let b = self.bottom().min(bounds.bottom());
        Self::new(x, y, (r - x).max(0.0), (b - y).max(0.0))
    }

    /// Convert to the SDL rect used by `simple`
    #[allow(clippy::wrong_self_convention)]
    pub fn to_sdl(&self) -> Rect {
        Rect::new(
            self.x.round() as i32,
            self.y.round() as i32,
            self.w.round().max(0.0) as u32,
            self.h.round().max(0.0) as u32,
        )
    }
}

/// Horizontal text alignment within a rectangle
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Vertical text alignment within a rectangle
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VAlign {
    Top,
    Middle,
    Bottom,
}

/// A glyph rasterised with `ab_glyph`
#[derive(Clone)]
struct Glyph {
    width: usize,
    height: usize,
    /// Offset of the bitmap's top-left from the pen position (x along
    /// the baseline, y down)
    left: i32,
    top: i32,
    /// Advance to the next glyph
    advance: f32,
    /// 8-bit coverage values, `width * height`
    alpha: Vec<u8>,
    ascent: f32,
}

/// Rasterised glyphs for one font at one pixel size
struct FontCache {
    font_id: String,
    size_bits: u32,
    glyphs: HashMap<char, Glyph>,
}

/// Windowless glyph rasteriser and cache.  Split out from `Canvas` so
/// text measurement can be tested (and used for layout) without SDL.
pub struct TextMeasure {
    fonts: HashMap<String, Vec<u8>>,
    cache: Vec<FontCache>,
}

impl TextMeasure {
    pub fn from_fonts(fonts: &HashMap<String, Vec<u8>>) -> Self {
        Self {
            fonts: fonts.clone(),
            cache: Vec::with_capacity(4),
        }
    }

    /// Rasterise (or fetch from the cache) one glyph
    fn rasterise(&mut self, font_id: &str, size: f32, c: char) -> Option<Glyph> {
        let size = size.max(4.0);
        let size_bits = size.to_bits();
        let idx = match self
            .cache
            .iter()
            .position(|f| f.font_id == font_id && f.size_bits == size_bits)
        {
            Some(i) => i,
            None => {
                if self.cache.len() >= 16 {
                    self.cache.remove(0);
                }
                self.cache.push(FontCache {
                    font_id: font_id.to_string(),
                    size_bits,
                    glyphs: HashMap::new(),
                });
                self.cache.len() - 1
            }
        };
        if let Some(g) = self.cache[idx].glyphs.get(&c) {
            return Some(g.clone());
        }
        let font_bytes = self.fonts.get(font_id)?;
        let font = FontRef::try_from_slice(font_bytes).ok()?;
        let upem = font.units_per_em().unwrap_or(2048.0);
        let glyph_id = font.glyph_id(c);
        let ascent = font.ascent_unscaled() * size / upem;
        let advance = font.h_advance_unscaled(glyph_id) * size / upem;
        let glyph = glyph_id.with_scale_and_position(size, gpoint(0.0, 0.0));
        let mut out = Glyph {
            width: 0,
            height: 0,
            left: 0,
            top: 0,
            advance,
            alpha: Vec::new(),
            ascent,
        };
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let w = bounds.width().ceil().max(0.0) as usize;
            let h = bounds.height().ceil().max(0.0) as usize;
            if w > 0 && h > 0 && w < 1024 && h < 1024 {
                let mut alpha = vec![0u8; w * h];
                let ox = bounds.min.x;
                let oy = bounds.min.y;
                outlined.draw(|gx, gy, coverage| {
                    let px = gx as usize;
                    let py = gy as usize;
                    if px < w && py < h {
                        alpha[py * w + px] = (coverage.clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                });
                out.width = w;
                out.height = h;
                out.left = ox.round() as i32;
                out.top = oy.round() as i32;
                out.alpha = alpha;
            }
        }
        self.cache[idx].glyphs.insert(c, out.clone());
        Some(out)
    }

    /// Width of a single line of text at `size` pixels
    pub fn width(&mut self, text: &str, font_id: &str, size: f32) -> f32 {
        let mut w = 0.0;
        for c in text.chars() {
            match self.rasterise(font_id, size, c) {
                Some(g) => w += g.advance,
                None => w += size * 0.5,
            }
        }
        w
    }

    /// Left x for `text` aligned horizontally within `rect`
    pub fn aligned_x(
        &mut self,
        text: &str,
        font_id: &str,
        size: f32,
        rect: RectF,
        h_align: Align,
    ) -> f32 {
        let width = self.width(text, font_id, size);
        match h_align {
            Align::Left => rect.x,
            Align::Center => rect.center_x() - width / 2.0,
            Align::Right => rect.right() - width,
        }
    }
}

/// Text and shape drawing shared by every widget.
///
/// Owns the window and the rasterised-glyph cache.  Painting is done
/// through `&mut Canvas`; widgets never touch `App` or `simple`
/// coordinates directly.
pub struct Canvas {
    pub app: crate::app::App,
    text: TextMeasure,
}

impl Canvas {
    pub fn new(app: crate::app::App) -> Self {
        let text = TextMeasure::from_fonts(&app.fonts);
        Self { app, text }
    }

    pub fn theme(&self) -> Theme {
        Theme::new(self.app.width, self.app.height)
    }

    pub fn width(&self) -> u16 {
        self.app.width
    }
    pub fn height(&self) -> u16 {
        self.app.height
    }

    // ---- Shapes ----

    pub fn clear(&mut self, colour: Colour) {
        self.app.set_colour(&colour);
        self.app
            .window
            .clear_to_color(colour[0], colour[1], colour[2]);
    }

    pub fn fill(&mut self, r: RectF, colour: Colour) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.app.set_colour(&colour);
        self.app.fill_rect(r.to_sdl());
    }

    /// 1px outline just inside the rectangle
    pub fn stroke(&mut self, r: RectF, colour: Colour) {
        if r.w < 2.0 || r.h < 2.0 {
            return;
        }
        let t = 1.0;
        self.fill(RectF::new(r.x, r.y, r.w, t), colour);
        self.fill(RectF::new(r.x, r.bottom() - t, r.w, t), colour);
        self.fill(RectF::new(r.x, r.y + t, t, r.h - 2.0 * t), colour);
        self.fill(RectF::new(r.right() - t, r.y + t, t, r.h - 2.0 * t), colour);
    }

    /// Filled rounded rectangle with corner radius `radius`
    pub fn fill_rounded(&mut self, r: RectF, radius: f32, colour: Colour) {
        let radius = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
        if radius < 1.0 {
            self.fill(r, colour);
            return;
        }
        // Middle slab (full width) between the straight edges
        if r.h > 2.0 * radius {
            self.fill(
                RectF::new(r.x, r.y + radius, r.w, r.h - 2.0 * radius),
                colour,
            );
        }
        // Top and bottom slabs between the corner quadrants
        let inner_w = r.w - 2.0 * radius;
        if inner_w > 0.0 {
            self.fill(RectF::new(r.x + radius, r.y, inner_w, radius), colour);
            self.fill(
                RectF::new(r.x + radius, r.bottom() - radius, inner_w, radius),
                colour,
            );
        }
        // Corner quadrants, approximated row by row from a quarter circle
        let steps = radius.ceil() as i32;
        for row in 0..steps {
            let dy = radius - (row as f32 + 0.5);
            let span = (radius * radius - dy * dy).max(0.0).sqrt().round();
            let span = span.min(radius);
            if span <= 0.0 {
                continue;
            }
            let y = r.y + row as f32;
            // top-left and top-right
            let ext = radius - span;
            self.fill(RectF::new(r.x + ext, y, span, 1.0), colour);
            self.fill(RectF::new(r.right() - radius, y, span, 1.0), colour);
            // bottom-left and bottom-right
            let yb = r.bottom() - 1.0 - row as f32;
            self.fill(RectF::new(r.x + ext, yb, span, 1.0), colour);
            self.fill(RectF::new(r.right() - radius, yb, span, 1.0), colour);
        }
    }

    /// Rounded 1px outline inside `r`: four straight edges plus four
    /// small corner tips (short 1px strips), without overpainting the
    /// interior.
    pub fn stroke_rounded(&mut self, r: RectF, radius: f32, colour: Colour) {
        let radius = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
        if radius < 1.0 {
            self.stroke(r, colour);
            return;
        }
        let (x0, y0, x1, y1) = (r.x, r.y, r.right() - 1.0, r.bottom() - 1.0);
        // Straight edges
        if r.w > 2.0 * radius {
            self.fill(RectF::new(x0 + radius, y0, r.w - 2.0 * radius, 1.0), colour);
            self.fill(RectF::new(x0 + radius, y1, r.w - 2.0 * radius, 1.0), colour);
        }
        if r.h > 2.0 * radius {
            self.fill(RectF::new(x0, y0 + radius, 1.0, r.h - 2.0 * radius), colour);
            self.fill(RectF::new(x1, y0 + radius, 1.0, r.h - 2.0 * radius), colour);
        }
        // Corner tips: for each row in the corner band, a 1px pixel at
        // the arc's horizontal position.
        let steps = radius.floor() as i32;
        let ro = radius.round();
        for row in 0..steps {
            let dy = ro - (row as f32 + 0.5);
            let span = (radius * radius - dy * dy).max(0.0).sqrt().round();
            let ext = radius - span; // distance from the corner along x
            // top-left, top-right, bottom-left, bottom-right
            let yt = y0 + row as f32;
            let yb = y1 - row as f32;
            self.fill(RectF::new(x0 + ext, yt, 1.0, 1.0), colour);
            self.fill(RectF::new(x1 - ext, yt, 1.0, 1.0), colour);
            self.fill(RectF::new(x0 + ext, yb, 1.0, 1.0), colour);
            self.fill(RectF::new(x1 - ext, yb, 1.0, 1.0), colour);
        }
    }

    /// Filled disc centred at `(cx, cy)` with radius `radius`.  The
    /// disc spans an odd number of rows and columns so it is symmetric
    /// about both axes; each row is one rectangle.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, colour: Colour) {
        if radius < 0.5 {
            return;
        }
        // Snap the centre to the middle of the central pixel's
        // row/column.  `RectF::to_sdl` rounds the rectangle edges, so a
        // 1px-wide rectangle at x = cx0 - half covers the pixel with
        // centre cx0 - half (i.e. the column index cx0 - half - 0.5),
        // which means the snapped centre used for rectangle positions
        // is one half less than the pixel-centre coordinate.  Work in
        // pixel indices: column c spans [c, c+1).
        let cx0 = (cx - 0.5).round();
        let cy0 = (cy - 0.5).round();
        let r = radius.ceil() as i32;
        // Sample at row centres offset by half a pixel from the centre
        // pixel so the circle is symmetric: rows k = 0 ..= r correspond
        // to dy = 0, 1, 2, ... measured in pixel steps.
        for k in 0..=r {
            // Horizontal half-width of the circle at this row, in pixels
            let half = ((radius * radius - k as f32 * k as f32).max(0.0))
                .sqrt()
                .round() as i32;
            if half <= 0 {
                continue;
            }
            let y_top = cy0 - k as f32;
            let y_bot = cy0 + k as f32;
            self.fill(
                RectF::new(cx0 - half as f32, y_top, (2 * half + 1) as f32, 1.0),
                colour,
            );
            if k > 0 {
                self.fill(
                    RectF::new(cx0 - half as f32, y_bot, (2 * half + 1) as f32, 1.0),
                    colour,
                );
            }
        }
    }

    /// Straight line of `thickness` from (x0,y0) to (x1,y1).  Axis-aligned
    /// lines are exact; diagonal lines are drawn as a chain of short
    /// segments.
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, colour: Colour) {
        if (x0 - x1).abs() < 0.5 {
            let (ya, yb) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
            self.fill(
                RectF::new(
                    x0 - thickness / 2.0,
                    ya,
                    thickness,
                    (yb - ya).max(thickness),
                ),
                colour,
            );
        } else if (y0 - y1).abs() < 0.5 {
            let (xa, xb) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
            self.fill(
                RectF::new(
                    xa,
                    y0 - thickness / 2.0,
                    (xb - xa).max(thickness),
                    thickness,
                ),
                colour,
            );
        } else {
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = (dx * dx + dy * dy).sqrt();
            let nx = -dy / len * thickness / 2.0;
            let ny = dx / len * thickness / 2.0;
            let segments = (len / 2.0).ceil().max(1.0) as usize;
            for i in 0..segments {
                let t0 = i as f32 / segments as f32;
                let t1 = (i + 1) as f32 / segments as f32;
                let (ax, ay) = (x0 + dx * t0, y0 + dy * t0);
                let (bx, by) = (x0 + dx * t1, y0 + dy * t1);
                let xs = [ax + nx, bx + nx, bx - nx, ax - nx];
                let ys = [ay + ny, by + ny, by - ny, ay - ny];
                let minx = xs.iter().cloned().fold(f32::INFINITY, f32::min);
                let maxx = xs.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                let miny = ys.iter().cloned().fold(f32::INFINITY, f32::min);
                let maxy = ys.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                self.fill(RectF::new(minx, miny, maxx - minx, maxy - miny), colour);
            }
        }
    }

    // ---- Text ----

    fn rasterise(&mut self, font_id: &str, size: f32, c: char) -> Option<Glyph> {
        self.text.rasterise(font_id, size, c)
    }

    /// Width of a single line of text at `size` pixels
    pub fn text_width(&mut self, text: &str, font_id: &str, size: f32) -> f32 {
        self.text.width(text, font_id, size)
    }

    /// Height of a line box for `size` pixels
    pub fn line_height(&self, size: f32) -> f32 {
        size
    }

    /// Draw a single line of text inside `rect`, aligned horizontally and
    /// vertically.  Glyphs are rasterised with `ab_glyph` and cached; the
    /// visible runs of coverage are filled as short horizontal strips.
    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &mut self,
        text: &str,
        rect: RectF,
        font_id: &str,
        size: f32,
        colour: Colour,
        h_align: Align,
        v_align: VAlign,
    ) {
        if text.is_empty() || size < 1.0 || rect.w <= 0.0 {
            return;
        }
        let x = self.text.aligned_x(text, font_id, size, rect, h_align);
        // Baseline y so the text box (ascent..descent ≈ 0.8..-0.2 of size)
        // is positioned within `rect`
        let ascent = self
            .text
            .rasterise(font_id, size, 'H')
            .map(|g| g.ascent)
            .unwrap_or(size * 0.8);
        let line_h = size;
        let baseline = match v_align {
            VAlign::Top => rect.y + ascent,
            VAlign::Middle => rect.center_y() - line_h / 2.0 + ascent,
            VAlign::Bottom => rect.bottom() - line_h + ascent,
        };
        let mut pen = x;
        for c in text.chars() {
            let Some(g) = self.rasterise(font_id, size, c) else {
                pen += size * 0.5;
                continue;
            };
            if g.width > 0 && g.height > 0 {
                let gx = (pen + g.left as f32).round() as i32;
                let gy = (baseline + g.top as f32).round() as i32;
                for row in 0..g.height {
                    let base = row * g.width;
                    let mut start: Option<usize> = None;
                    for col in 0..=g.width {
                        let on = col < g.width && g.alpha[base + col] >= 96;
                        match (start, on) {
                            (None, true) => start = Some(col),
                            (Some(s), false) => {
                                self.fill(
                                    RectF::new(
                                        (gx + s as i32) as f32,
                                        (gy + row as i32) as f32,
                                        (col - s) as f32,
                                        1.0,
                                    ),
                                    colour,
                                );
                                start = None;
                            }
                            _ => {}
                        }
                    }
                }
            }
            pen += g.advance;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn circle_rows_are_symmetric() {
        // The same row computation as Canvas::fill_circle: for each k in
        // 0..=r there are two rows (top and bottom) of equal width, with
        // width 2*half+1.
        for radius in [5.0f32, 7.0, 10.0, 20.0] {
            let r = radius.ceil() as i32;
            let half = |k: i32| {
                ((radius * radius - k as f32 * k as f32).max(0.0))
                    .sqrt()
                    .round() as i32
            };
            let widths: Vec<i32> = (0..=r)
                .filter_map(|k| {
                    let h = half(k);
                    if h > 0 { Some(2 * h + 1) } else { None }
                })
                .collect();
            // Every width is odd (centred on a pixel column)
            assert!(widths.iter().all(|w| w % 2 == 1), "{widths:?}");
            // Widest at the centre, narrowest at the ends
            assert!(widths[0] >= *widths.last().unwrap());
            // Total height is odd: 2 * (number of rows) - 1
            assert!(widths.len() * 2 - 1 <= (2 * r + 1) as usize);
        }
    }

    #[test]
    fn contains_edges() {
        let r = RectF::new(10.0, 20.0, 100.0, 50.0);
        assert!(r.contains(10.0, 20.0));
        assert!(r.contains(109.9, 69.9));
        assert!(!r.contains(110.0, 30.0));
        assert!(!r.contains(9.9, 30.0));
        assert!(!r.contains(50.0, 70.0));
    }

    #[test]
    fn inset_and_split_layout() {
        let bar = RectF::new(0.0, 0.0, 100.0, 50.0).inset(5.0);
        assert_eq!(bar, RectF::new(5.0, 5.0, 90.0, 40.0));
        let (left, rest) = bar.split_left(10.0);
        assert_eq!(left, RectF::new(5.0, 5.0, 10.0, 40.0));
        assert_eq!(rest, RectF::new(15.0, 5.0, 80.0, 40.0));
        let (mid, right) = rest.split_right(20.0);
        assert_eq!(mid, RectF::new(15.0, 5.0, 60.0, 40.0));
        assert_eq!(right, RectF::new(75.0, 5.0, 20.0, 40.0));
        let (top, bottom) = mid.split_top(10.0);
        assert_eq!(top.h, 10.0);
        assert_eq!(bottom.y, 15.0);
        assert_eq!(bottom.h, 30.0);
    }

    #[test]
    fn columns_are_equal_with_gaps() {
        let area = RectF::new(0.0, 0.0, 100.0, 10.0);
        let cols = area.columns(4, 4.0);
        assert_eq!(cols.len(), 4);
        assert_eq!(cols[0].x, 0.0);
        for (i, c) in cols.iter().enumerate() {
            assert!((c.w - 22.0).abs() < 1e-4, "width {i}: {}", c.w);
            if i > 0 {
                assert!((c.x - (cols[i - 1].right() + 4.0)).abs() < 1e-4);
            }
        }
        assert!((cols[3].right() - 100.0).abs() < 1e-4);
        assert!(area.columns(0, 4.0).is_empty());
    }

    #[test]
    fn theme_scales_with_window() {
        let t = Theme::new(1280, 640);
        assert!((t.scale - 1.0).abs() < 1e-6);
        assert!((t.min_touch() - 56.0).abs() < 1e-6);
        let small = Theme::new(800, 480);
        // min of width (800/1280 = 0.625) and height (480/640 = 0.75)
        assert!((small.scale - 800.0 / 1280.0).abs() < 1e-6);
        assert!(small.px(100.0) < 100.0);
        assert_eq!(
            RectF::from_unit(0.5, 0.25, 0.1, 0.5, &t),
            RectF::new(640.0, 160.0, 128.0, 320.0)
        );
    }
}

#[cfg(test)]
mod glyph_tests {
    use crate::app::App;
    use crate::rect::{Align, Canvas, RectF, VAlign};
    use crate::theme::{FONT_SANS_BOLD, FONT_SERIF_BOLD};

    #[test]
    fn glyph_cache_measures_and_aligns() {
        // Only the glyph cache is exercised; no SDL window is created so
        // the test also runs on a headless machine.
        use ab_glyph::Font;
        let bytes = std::fs::read(FONT_SANS_BOLD).expect("font asset");
        let font = ab_glyph::FontRef::try_from_slice(&bytes).expect("parse font");
        let upem = font.units_per_em().expect("units per em");
        let a = font.h_advance_unscaled(font.glyph_id('A')) * 100.0 / upem;
        let m = font.h_advance_unscaled(font.glyph_id('M')) * 100.0 / upem;
        assert!(a > 10.0 && m > a, "advance {a} {m}");
        let g = font
            .glyph_id('g')
            .with_scale_and_position(100.0, ab_glyph::point(0.0, 0.0));
        let outline = font.outline_glyph(g).expect("outline for g");
        let b = outline.px_bounds();
        assert!(b.width() > 10.0 && b.height() > 10.0);
        let sp = font.glyph_id(' ');
        assert!(font.h_advance_unscaled(sp) * 100.0 / upem > 5.0);

        let mut fonts = std::collections::HashMap::new();
        fonts.insert(FONT_SANS_BOLD.to_string(), bytes);
        fonts.insert(
            FONT_SERIF_BOLD.to_string(),
            std::fs::read(FONT_SERIF_BOLD).unwrap(),
        );
        // Build a Canvas-like measurement path without a window by
        // reusing the cache helpers through a tiny windowless test.
        let mut cache = crate::rect::TextMeasure::from_fonts(&fonts);
        let w = cache.width("EDIT", FONT_SANS_BOLD, 40.0);
        assert!(w > 40.0 && w < 200.0, "width {w}");
        let w2 = cache.width("EDIT", FONT_SANS_BOLD, 80.0);
        assert!((w2 - 2.0 * w).abs() < 1.0, "scales linearly: {w} {w2}");
        // Alignment helper: centred text starts before left-aligned text
        let r = RectF::new(100.0, 50.0, 200.0, 40.0);
        let left = cache.aligned_x("EDIT", FONT_SANS_BOLD, 40.0, r, Align::Left);
        let centre = cache.aligned_x("EDIT", FONT_SANS_BOLD, 40.0, r, Align::Center);
        let right = cache.aligned_x("EDIT", FONT_SANS_BOLD, 40.0, r, Align::Right);
        assert_eq!(left, r.x);
        assert!((centre - (r.center_x() - w / 2.0)).abs() < 1e-4);
        assert!((right - (r.right() - w)).abs() < 1e-4);
        let _ = (
            std::any::type_name::<Canvas>(),
            std::any::type_name::<App>(),
            VAlign::Middle,
        );
    }
}
