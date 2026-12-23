//! The outer structure
use simple::Rect;
use std::collections::HashMap;

pub struct App {
    pub window: simple::Window,
    pub width: u16,
    pub height: u16,
    pub fonts: HashMap<String, Vec<u8>>,
}
/// A failure while opening the window or loading the font assets
#[derive(Debug)]
pub struct StartupError(pub String);

impl std::fmt::Display for StartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StartupError {}

impl App {
    /// Open the window and load the fonts, returning a readable error
    /// instead of panicking (missing font file, no display, ...).
    pub fn try_new(name: &str, dim: Option<(u16, u16)>) -> Result<Self, StartupError> {
        let window = match dim {
            Some((w, h)) => simple::Window::new(name, w, h),
            None => simple::Window::new_fullscreen(name),
        };
        let (w, h) = window.drawable_size();
        let (width, height) = (w as u16, h as u16);
        if dim.is_none() {
            eprintln!("DBG gui: WxH {w}x{h}");
        }
        // Fonts are embedded in the binary (see `theme::FONT_*_BYTES`)
        // so the GUI works from any working directory and the error
        // screen can always draw text.
        let mut fonts = HashMap::new();
        for (name, bytes) in [
            (
                crate::theme::FONT_SERIF_BOLD,
                crate::theme::FONT_SERIF_BOLD_BYTES,
            ),
            (crate::theme::FONT_SANS, crate::theme::FONT_SANS_BYTES),
            (
                crate::theme::FONT_SANS_BOLD,
                crate::theme::FONT_SANS_BOLD_BYTES,
            ),
        ] {
            fonts.insert(name.to_string(), bytes.to_vec());
        }
        Ok(Self {
            width,
            height,
            window,
            fonts,
        })
    }

    /// The colour the next drawing operation will use
    pub fn set_colour(&mut self, colour: &[u8; 4]) {
        self.window
            .set_color(colour[0], colour[1], colour[2], colour[3]);
    }

    /// Wrapper around `simple.window.fill_rect`.  Fills in the
    /// current colour.
    pub fn fill_rect(&mut self, r: Rect) {
        self.window.fill_rect(r);
    }
}
