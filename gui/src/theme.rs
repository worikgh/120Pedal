//! Theme: palette, spacing, touch-target sizes, corner radius and fonts.
//!
#![allow(dead_code)] // several helpers are for Phase 2 widgets
//! All sizes are in *logical* pixels at the native 1280x640 surface.
//! Use [`Theme::scale`] (the physical width divided by 1280) to scale
//! spacing, radius and font sizes so the layout adapts to other screens.

/// RGBA colour
pub type Colour = [u8; 4];

/// Font used for labels and values (key in `App::fonts`)
pub const FONT_SANS: &str = "assets/DejaVuSansCondensed.ttf";
/// Font used for headings and large note letters
pub const FONT_SANS_BOLD: &str = "assets/DejaVuSansCondensed-Bold.ttf";
/// Font used for the tuner note (kept from the original design)
pub const FONT_SERIF_BOLD: &str = "assets/DejaVuSerif-Bold.ttf";

/// Font files, embedded at compile time (DejaVu, see `assets/DejaVu-LICENSE.txt`)
pub const FONT_SANS_BYTES: &[u8] = include_bytes!("../assets/DejaVuSansCondensed.ttf");
pub const FONT_SANS_BOLD_BYTES: &[u8] = include_bytes!("../assets/DejaVuSansCondensed-Bold.ttf");
pub const FONT_SERIF_BOLD_BYTES: &[u8] = include_bytes!("../assets/DejaVuSerif-Bold.ttf");

// ---- Palette: dark, stage-friendly, high contrast ----

/// Application background (behind the cards)
pub const BG: Colour = [0x14, 0x16, 0x1b, 0xff];
/// Top bar background
pub const BAR_BG: Colour = [0x1f, 0x23, 0x2b, 0xff];
/// Raised control / card background
pub const PANEL: Colour = [0x2a, 0x30, 0x3a, 0xff];
/// Card track / recessed area
pub const RECESSED: Colour = [0x0d, 0x0f, 0x13, 0xff];
/// Button background
pub const BUTTON: Colour = [0x33, 0x3a, 0x46, 0xff];
/// Button pressed background
pub const BUTTON_PRESSED: Colour = [0x4a, 0x53, 0x63, 0xff];

/// Primary text
pub const TEXT: Colour = [0xf2, 0xf4, 0xf7, 0xff];
/// Secondary / dimmed text
pub const TEXT_DIM: Colour = [0x8e, 0x98, 0xa8, 0xff];
/// Text on an accent-coloured surface
pub const TEXT_ON_ACCENT: Colour = [0x10, 0x12, 0x16, 0xff];

/// Brand accent (selection, fader fill)
pub const ACCENT: Colour = [0x3d, 0xa5, 0xff, 0xff];
/// "Good" / active / unmuted
pub const GOOD: Colour = [0x2e, 0xb8, 0x72, 0xff];
/// "Warning" / muted / flat
pub const WARN: Colour = [0xe5, 0x53, 0x53, 0xff];
/// "Sharp" / edit mode
pub const INFO: Colour = [0xb9, 0x8a, 0xff, 0xff];
/// In-tune green
pub const TUNE_OK: Colour = [0x2e, 0xb8, 0x72, 0xff];
/// Border / outline
pub const BORDER: Colour = [0x3a, 0x41, 0x4e, 0xff];
/// Black
pub const BLACK: Colour = [0x00, 0x00, 0x00, 0xff];
/// White
pub const WHITE: Colour = [0xff, 0xff, 0xff, 0xff];

/// Minimum touch target edge, in logical pixels (at 1.0 scale)
pub const MIN_TOUCH: f32 = 56.0;
/// Default corner radius, in logical pixels (at 1.0 scale)
pub const RADIUS: f32 = 10.0;

/// Layout metrics derived from the window size.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// Physical (logical-surface) width in pixels
    pub width: u16,
    /// Physical (logical-surface) height in pixels
    pub height: u16,
    /// Scale factor relative to the reference 1280x640 layout
    pub scale: f32,
}

impl Theme {
    pub fn new(width: u16, height: u16) -> Self {
        let sx = width as f32 / 1280.0;
        let sy = height as f32 / 640.0;
        Self {
            width,
            height,
            scale: sx.min(sy).max(0.25),
        }
    }

    /// Scale a reference-layout pixel value to a physical value
    pub fn px(&self, v: f32) -> f32 {
        v * self.scale
    }

    pub fn min_touch(&self) -> f32 {
        self.px(MIN_TOUCH)
    }

    pub fn radius(&self) -> f32 {
        self.px(RADIUS)
    }

    /// Standard gap between elements
    pub fn gap(&self) -> f32 {
        self.px(8.0)
    }

    /// Standard inner padding
    pub fn pad(&self) -> f32 {
        self.px(12.0)
    }

    /// Font size (in pixels) for small labels
    pub fn font_small(&self) -> f32 {
        self.px(14.0)
    }
    pub fn font_body(&self) -> f32 {
        self.px(18.0)
    }
    pub fn font_heading(&self) -> f32 {
        self.px(24.0)
    }
    pub fn font_large(&self) -> f32 {
        self.px(48.0)
    }
}

/// Linear blend of two colours (`t` in 0..=1)
pub fn blend(a: Colour, b: Colour, t: f32) -> Colour {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])]
}
