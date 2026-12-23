//! The Settings overlay: master volume, screen brightness, tuner on/off,
//! and a "restart MIDI driver" action.
//!
//! It is a full-screen overlay like the tuner: opened from the gear
//! button in the top bar, closed with its Close button or by tapping
//! outside the panel.  While open it receives all input.
//!
//! The master volume is sent to the mixer as OSC `/M/<value>` (the
//! same message the Mute button uses) and remembered in
//! `PEDALS/.settings` so it survives a restart.  Brightness writes the
//! Linux sysfs backlight (`backlight::BacklightDevice`); it is stored as
//! a percentage too and re-applied at start-up.

use crate::backlight::{self, BacklightDevice};
use crate::input::PointerEvent;
use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::send_osc::OscSender;
use crate::theme::{self, *};
use crate::widget::Widget;
use simple::event::MouseEventType;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// File holding GUI settings (JSON), next to `.state`
pub const SETTINGS_FILE: &str = ".settings";

/// Persistent GUI settings
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Master volume, 0.0..=1.0
    pub master: f32,
    /// Whether the tuner detector is enabled
    pub tuner_enabled: bool,
    /// Screen brightness as a percentage 1..=100.  `None` = not set by
    /// the user (leave the hardware brightness alone at start-up).
    pub brightness: Option<f32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            master: 1.0,
            tuner_enabled: true,
            brightness: None,
        }
    }
}

impl Settings {
    /// Read `PEDALS/.settings`; missing or unreadable → defaults
    pub fn load(pedal_dir: &Path) -> Self {
        let text = match std::fs::read_to_string(pedal_dir.join(SETTINGS_FILE)) {
            Ok(t) => t,
            Err(_) => return Self::default(),
        };
        parse_settings(&text).unwrap_or_else(|e| {
            eprintln!("Error qzn3t_gui: ignoring bad {SETTINGS_FILE}: {e}");
            Self::default()
        })
    }

    pub fn save(&self, pedal_dir: &Path) {
        let mut json = format!(
            "{{\"master\":{},\"tuner_enabled\":{}",
            self.master, self.tuner_enabled
        );
        if let Some(b) = self.brightness {
            json.push_str(&format!(",\"brightness\":{b}"));
        }
        json.push('}');
        if let Err(e) = std::fs::write(pedal_dir.join(SETTINGS_FILE), json) {
            eprintln!("Error qzn3t_gui: cannot write {SETTINGS_FILE}: {e}");
        }
    }
}

/// Parse the tiny settings JSON (`{"master":0.8,"tuner_enabled":true}`)
pub fn parse_settings(text: &str) -> Result<Settings, String> {
    let trimmed = text.trim();
    let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(format!("expected a JSON object, got {trimmed:?}"));
    };
    let mut settings = Settings::default();
    for part in inner.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key, value)) = part.split_once(':') else {
            return Err(format!("bad entry {part:?}"));
        };
        let key = key.trim().trim_matches('"');
        let value = value.trim();
        match key {
            "master" => {
                let v: f32 = value
                    .parse()
                    .map_err(|_| format!("bad master volume {value:?}"))?;
                if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                    return Err(format!("master volume must be 0.0..=1.0, got {v}"));
                }
                settings.master = v;
            }
            "tuner_enabled" => {
                settings.tuner_enabled = match value {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!(
                            "tuner_enabled must be true or false, got {value:?}"
                        ));
                    }
                };
            }
            "brightness" => {
                let v: f32 = value
                    .parse()
                    .map_err(|_| format!("bad brightness {value:?}"))?;
                if !v.is_finite() || !(1.0..=100.0).contains(&v) {
                    return Err(format!("brightness must be a percentage 1..=100, got {v}"));
                }
                settings.brightness = Some(v);
            }
            other => return Err(format!("unknown setting {other:?}")),
        }
    }
    Ok(settings)
}

/// Shared state between the settings overlay and the rest of the GUI
pub struct SettingsState {
    pub settings: Settings,
    open: bool,
    pedal_dir: PathBuf,
    osc: Arc<OscSender>,
    /// Driver restart command (e.g. `examples/sinco_pedal`)
    pub driver_restart: String,
    /// Tuner detector switch (shared with the tuner)
    tuner: Arc<Mutex<TunerControl>>,
    restart_pending: Option<Receiver<bool>>,
    pub restart_busy: bool,
    /// Result of the last restart: None = never, Some(true/false)
    pub restart_ok: Option<bool>,
    restart_started: Option<Instant>,
    /// Sysfs backlight device (None when the machine has none)
    backlight: Option<BacklightDevice>,
    /// Last brightness write failed (shown in the overlay)
    pub brightness_error: Option<String>,
}

/// On/off control for the tuner detector, shared with the tuner
pub struct TunerControl {
    pub enabled: bool,
}

impl SettingsState {
    pub fn new(
        pedal_dir: PathBuf,
        osc: Arc<OscSender>,
        driver_restart: String,
        tuner: Arc<Mutex<TunerControl>>,
    ) -> Self {
        Self::with_backlight(pedal_dir, osc, driver_restart, tuner, backlight::discover())
    }

    /// Like `new` but with an explicit backlight device (tests)
    pub fn with_backlight(
        pedal_dir: PathBuf,
        osc: Arc<OscSender>,
        driver_restart: String,
        tuner: Arc<Mutex<TunerControl>>,
        backlight: Option<BacklightDevice>,
    ) -> Self {
        let settings = Settings::load(&pedal_dir);
        let enabled = settings.tuner_enabled;
        tuner.lock().unwrap().enabled = enabled;
        // Re-apply the saved brightness at start-up
        let brightness_error = match (settings.brightness, backlight.as_ref()) {
            (Some(pct), Some(dev)) => dev.set_percent(pct).err().map(|e| {
                eprintln!("Error qzn3t_gui: cannot set screen brightness: {e}");
                e.to_string()
            }),
            (Some(_), None) => Some("no backlight device".to_string()),
            _ => None,
        };
        Self {
            settings,
            open: false,
            pedal_dir,
            osc,
            driver_restart,
            tuner,
            restart_pending: None,
            restart_busy: false,
            restart_ok: None,
            restart_started: None,
            backlight,
            brightness_error,
        }
    }

    /// Whether a brightness control is available
    pub fn has_backlight(&self) -> bool {
        self.backlight.is_some()
    }

    /// Current brightness as a percentage: the saved value if set,
    /// otherwise the hardware's current value (0..=100)
    pub fn brightness_percent(&self) -> Option<f32> {
        if let Some(b) = self.settings.brightness {
            return Some(b);
        }
        self.backlight.as_ref().and_then(|d| d.percent())
    }

    /// Set the screen brightness (percent 1..=100), write it to the
    /// backlight device and save it.
    pub fn set_brightness(&mut self, percent: f32) {
        let pct = if percent.is_finite() {
            percent.clamp(1.0, 100.0)
        } else {
            return;
        };
        let rounded = pct.round();
        if self
            .settings
            .brightness
            .map(|b| (b - rounded).abs() < 0.01)
            .unwrap_or(false)
        {
            return;
        }
        self.settings.brightness = Some(rounded);
        self.brightness_error = match self.backlight.as_ref() {
            Some(dev) => dev.set_percent(rounded).err().map(|e| {
                eprintln!("Error qzn3t_gui: cannot set screen brightness: {e}");
                e.to_string()
            }),
            None => Some("no backlight device".to_string()),
        };
        self.settings.save(&self.pedal_dir);
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Set the master volume, send it to the mixer and save it
    pub fn set_master(&mut self, value: f32) {
        let value = value.clamp(0.0, 1.0);
        if (self.settings.master - value).abs() < 1e-6 {
            return;
        }
        self.settings.master = value;
        crate::send_f32_osc(&self.osc, "/M/{}", value);
        self.settings.save(&self.pedal_dir);
    }

    pub fn set_tuner_enabled(&mut self, enabled: bool) {
        if self.settings.tuner_enabled != enabled {
            self.settings.tuner_enabled = enabled;
            self.settings.save(&self.pedal_dir);
            self.tuner.lock().unwrap().enabled = enabled;
        }
    }

    /// Start the MIDI-driver restart script in the background
    pub fn start_restart(&mut self) {
        if self.restart_busy {
            return;
        }
        let script = self.driver_restart.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let ok = match std::process::Command::new(&script).status() {
                Ok(s) => {
                    eprintln!(
                        "DBG qzn3t_gui: Restart command {script} finished: {}",
                        s.success()
                    );
                    s.success()
                }
                Err(e) => {
                    eprintln!("Error qzn3t_gui: Restart command {script}: {e}");
                    false
                }
            };
            let _ = tx.send(ok);
        });
        self.restart_pending = Some(rx);
        self.restart_busy = true;
        self.restart_ok = None;
        self.restart_started = Some(Instant::now());
    }

    /// Poll the background restart; returns true if the state changed
    pub fn poll(&mut self) -> bool {
        if !self.restart_busy {
            return false;
        }
        let Some(rx) = self.restart_pending.take() else {
            return false;
        };
        match rx.try_recv() {
            Ok(ok) => {
                self.restart_busy = false;
                self.restart_ok = Some(ok);
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.restart_pending = Some(rx);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.restart_busy = false;
                self.restart_ok = Some(false);
                true
            }
        }
    }
}

/// The gear button in the top bar: opens the settings overlay
pub struct SettingsButton {
    bounds: RectF,
    state: Arc<Mutex<SettingsState>>,
    pressed: bool,
}

impl SettingsButton {
    pub fn new(bounds: RectF, state: Arc<Mutex<SettingsState>>) -> Self {
        Self {
            bounds,
            state,
            pressed: false,
        }
    }
}

impl Widget for SettingsButton {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        match event.kind {
            MouseEventType::Down => self.pressed = self.bounds.contains(event.x, event.y),
            MouseEventType::Up => {
                if self.pressed && self.bounds.contains(event.x, event.y) {
                    self.state.lock().unwrap().set_open(true);
                }
                self.pressed = false;
            }
            MouseEventType::Move => {}
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        let bg = if self.pressed { BUTTON_PRESSED } else { BUTTON };
        canvas.fill_rounded(b, theme.radius() * 0.8, bg);
        // Gear: a thick ring with eight short teeth, and a hole in the
        // middle.  Teeth are small discs just outside the ring.
        let cx = b.center_x();
        let cy = b.center_y();
        let r = (b.h.min(b.w) * 0.26).max(6.0);
        for i in 0..8 {
            let a = i as f32 * std::f32::consts::PI / 4.0;
            canvas.fill_circle(
                cx + a.cos() * r * 1.15,
                cy + a.sin() * r * 1.15,
                r * 0.26,
                TEXT,
            );
        }
        canvas.fill_circle(cx, cy, r, TEXT);
        canvas.fill_circle(cx, cy, r * 0.50, bg);
    }
}

/// Which control inside the overlay is being touched
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    MasterSlider,
    BrightnessSlider,
    TunerToggle,
    Restart,
    Close,
}

/// Rectangles of the controls inside the settings panel
struct Controls {
    panel: RectF,
    title: RectF,
    master_label: RectF,
    master_slider: RectF,
    master_value: RectF,
    brightness_label: RectF,
    brightness_slider: RectF,
    brightness_value: RectF,
    tuner_label: RectF,
    tuner_toggle: RectF,
    restart_label: RectF,
    restart_btn: RectF,
    close_btn: RectF,
}

/// The full-screen Settings overlay
pub struct SettingsOverlay {
    bounds: RectF,
    state: Arc<Mutex<SettingsState>>,
    /// Touch capture
    active: Option<Part>,
}

impl SettingsOverlay {
    pub fn new(bounds: RectF, state: Arc<Mutex<SettingsState>>) -> Self {
        Self {
            bounds,
            state,
            active: None,
        }
    }

    fn controls(&self, theme: &Theme) -> Controls {
        let w = (theme.width as f32 * 0.62).min(theme.px(820.0)).max(300.0);
        let h = (theme.height as f32 * 0.86).min(theme.px(660.0)).max(260.0);
        let b = self.bounds;
        let panel = RectF::new(b.center_x() - w / 2.0, b.center_y() - h / 2.0, w, h);
        let inner = panel.inset(theme.px(28.0));
        let (title, rest) = inner.split_top(theme.px(52.0));
        let gap = theme.px(14.0);
        let row_h = theme.px(66.0);

        // Master volume
        let (master_row, rest) = rest.split_top(row_h);
        let (master_label, master_right) = master_row.split_left(theme.px(170.0));
        let (master_slider, master_value) = master_right.split_right(theme.px(84.0));
        let master_slider = master_slider.inset_xy(theme.px(10.0), theme.px(22.0));

        // Screen brightness (same layout as master volume)
        let rest = RectF::new(rest.x, rest.y + gap, rest.w, rest.h - gap);
        let (brightness_row, rest) = rest.split_top(row_h);
        let (brightness_label, brightness_right) = brightness_row.split_left(theme.px(170.0));
        let (brightness_slider, brightness_value) = brightness_right.split_right(theme.px(84.0));
        let brightness_slider = brightness_slider.inset_xy(theme.px(10.0), theme.px(22.0));

        // Tuner toggle
        let rest = RectF::new(rest.x, rest.y + gap, rest.w, rest.h - gap);
        let (tuner_row, rest) = rest.split_top(row_h);
        let (tuner_label, tuner_right) = tuner_row.split_left(theme.px(170.0));
        let toggle_w = theme.px(84.0);
        let toggle_h = theme.px(42.0);
        let tuner_toggle = RectF::new(
            tuner_right.x,
            tuner_row.center_y() - toggle_h / 2.0,
            toggle_w,
            toggle_h,
        );

        // Restart MIDI driver
        let rest = RectF::new(rest.x, rest.y + gap, rest.w, rest.h - gap);
        let (restart_row, _) = rest.split_top(row_h);
        let (restart_label, restart_right) = restart_row.split_left(theme.px(170.0));
        let btn_w = theme.px(220.0).min(restart_right.w);
        let restart_btn = RectF::new(
            restart_right.x,
            restart_row.center_y() - theme.px(26.0),
            btn_w,
            theme.px(52.0),
        );

        // Close button at the bottom right of the panel
        let close_w = theme.px(160.0);
        let close_h = theme.px(50.0);
        let close_btn = RectF::new(
            panel.right() - theme.px(28.0) - close_w,
            panel.bottom() - theme.px(22.0) - close_h,
            close_w,
            close_h,
        );

        Controls {
            panel,
            title,
            master_label,
            master_slider,
            master_value,
            brightness_label,
            brightness_slider,
            brightness_value,
            tuner_label,
            tuner_toggle,
            restart_label,
            restart_btn,
            close_btn,
        }
    }

    fn part_at(&self, theme: &Theme, x: f32, y: f32) -> Option<Part> {
        let c = self.controls(theme);
        if c.master_slider.expand(theme.px(10.0)).contains(x, y) {
            Some(Part::MasterSlider)
        } else if c.brightness_slider.expand(theme.px(10.0)).contains(x, y) {
            Some(Part::BrightnessSlider)
        } else if c.tuner_toggle.expand(theme.px(8.0)).contains(x, y) {
            Some(Part::TunerToggle)
        } else if c.restart_btn.contains(x, y) {
            Some(Part::Restart)
        } else if c.close_btn.contains(x, y) {
            Some(Part::Close)
        } else {
            None
        }
    }
}

/// Percent (1..=100) for a pointer x on the brightness slider
fn brightness_at(slider: &RectF, x: f32) -> f32 {
    let t = ((x - slider.x) / slider.w).clamp(0.0, 1.0);
    (1.0 + t * 99.0).clamp(1.0, 100.0)
}

impl Widget for SettingsOverlay {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn is_visible(&self) -> bool {
        self.state.lock().unwrap().is_open()
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        let theme = Theme::new(self.bounds.w.round() as u16, self.bounds.h.round() as u16);
        let c = self.controls(&theme);
        match event.kind {
            MouseEventType::Down => {
                let part = self.part_at(&theme, event.x, event.y);
                if part.is_none() && !c.panel.contains(event.x, event.y) {
                    // Tap outside the panel closes the overlay
                    self.state.lock().unwrap().set_open(false);
                    self.active = None;
                    return;
                }
                self.active = part;
                match part {
                    Some(Part::MasterSlider) => {
                        let v = (1.0 - (event.y - c.master_slider.y) / c.master_slider.h)
                            .clamp(0.0, 1.0);
                        // Vertical fader? No: the master slider is horizontal
                        let _ = v;
                        let v = ((event.x - c.master_slider.x) / c.master_slider.w).clamp(0.0, 1.0);
                        self.state.lock().unwrap().set_master(v);
                    }
                    Some(Part::BrightnessSlider) => {
                        let v = brightness_at(&c.brightness_slider, event.x);
                        self.state.lock().unwrap().set_brightness(v);
                    }
                    Some(Part::TunerToggle) => {
                        let mut st = self.state.lock().unwrap();
                        let on = st.settings.tuner_enabled;
                        st.set_tuner_enabled(!on);
                    }
                    Some(Part::Restart) => {
                        self.state.lock().unwrap().start_restart();
                    }
                    Some(Part::Close) | None => {}
                }
            }
            MouseEventType::Move => {
                if self.active == Some(Part::MasterSlider) {
                    let v = ((event.x - c.master_slider.x) / c.master_slider.w).clamp(0.0, 1.0);
                    self.state.lock().unwrap().set_master(v);
                }
                if self.active == Some(Part::BrightnessSlider) {
                    let v = brightness_at(&c.brightness_slider, event.x);
                    self.state.lock().unwrap().set_brightness(v);
                }
            }
            MouseEventType::Up => {
                if self.active == Some(Part::Close) && c.close_btn.contains(event.x, event.y) {
                    self.state.lock().unwrap().set_open(false);
                }
                if self.active == Some(Part::MasterSlider) {
                    let v = ((event.x - c.master_slider.x) / c.master_slider.w).clamp(0.0, 1.0);
                    self.state.lock().unwrap().set_master(v);
                }
                if self.active == Some(Part::BrightnessSlider) {
                    let v = brightness_at(&c.brightness_slider, event.x);
                    self.state.lock().unwrap().set_brightness(v);
                }
                self.active = None;
            }
        }
    }

    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        self.state.lock().unwrap().poll()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        // Dim the screen behind, then the panel
        canvas.fill(b, [0x08, 0x09, 0x0c, 0xff]);
        let c = self.controls(&theme);
        let radius = theme.radius();
        canvas.fill_rounded(c.panel, radius, BAR_BG);
        canvas.stroke_rounded(c.panel, radius, BORDER);

        canvas.text(
            "SETTINGS",
            c.title,
            FONT_SANS_BOLD,
            theme.font_heading(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );

        let st = self.state.lock().unwrap();

        // Master volume
        canvas.text(
            "Master volume",
            c.master_label,
            FONT_SANS_BOLD,
            theme.font_body(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        let bar = c.master_slider;
        let bar_h = theme.px(14.0).min(bar.h);
        let track = RectF::new(bar.x, bar.center_y() - bar_h / 2.0, bar.w, bar_h);
        canvas.fill_rounded(track, bar_h / 2.0, RECESSED);
        let v = st.settings.master.clamp(0.0, 1.0);
        let filled = RectF::new(track.x, track.y, track.w * v, track.h);
        if filled.w > 0.0 {
            canvas.fill_rounded(filled, bar_h / 2.0, ACCENT);
        }
        // Thumb
        let thumb_w = theme.px(14.0);
        let thumb = RectF::new(
            (track.x + track.w * v - thumb_w / 2.0).clamp(track.x, track.right() - thumb_w),
            track.y - theme.px(8.0),
            thumb_w,
            track.h + theme.px(16.0),
        );
        canvas.fill_rounded(thumb, thumb_w / 2.0, WHITE);
        canvas.text(
            &format!("{:.0}%", (v * 100.0).round()),
            c.master_value,
            FONT_SANS_BOLD,
            theme.font_body(),
            TEXT,
            Align::Right,
            VAlign::Middle,
        );

        // Screen brightness
        {
            let has = st.has_backlight();
            let label_colour = if has { TEXT } else { TEXT_DIM };
            canvas.text(
                "Brightness",
                c.brightness_label,
                FONT_SANS_BOLD,
                theme.font_body(),
                label_colour,
                Align::Left,
                VAlign::Middle,
            );
            let bar = c.brightness_slider;
            let bar_h = theme.px(14.0).min(bar.h);
            let track = RectF::new(bar.x, bar.center_y() - bar_h / 2.0, bar.w, bar_h);
            canvas.fill_rounded(track, bar_h / 2.0, RECESSED);
            let pct = st.brightness_percent();
            if let Some(pct) = pct {
                let v = (pct / 100.0).clamp(0.0, 1.0);
                let filled = RectF::new(track.x, track.y, track.w * v, track.h);
                if filled.w > 0.0 {
                    canvas.fill_rounded(
                        filled,
                        bar_h / 2.0,
                        if has {
                            [0xff, 0xd2, 0x4a, 0xff]
                        } else {
                            TEXT_DIM
                        },
                    );
                }
                let thumb_w = theme.px(14.0);
                let thumb = RectF::new(
                    (track.x + track.w * v - thumb_w / 2.0).clamp(track.x, track.right() - thumb_w),
                    track.y - theme.px(8.0),
                    thumb_w,
                    track.h + theme.px(16.0),
                );
                canvas.fill_rounded(thumb, thumb_w / 2.0, if has { WHITE } else { TEXT_DIM });
                canvas.text(
                    &format!("{:.0}%", pct.round()),
                    c.brightness_value,
                    FONT_SANS_BOLD,
                    theme.font_body(),
                    label_colour,
                    Align::Right,
                    VAlign::Middle,
                );
            } else {
                // No backlight device on this machine
                canvas.text(
                    "not available",
                    c.brightness_value,
                    FONT_SANS,
                    theme.font_small(),
                    TEXT_DIM,
                    Align::Right,
                    VAlign::Middle,
                );
            }
            if !has {
                // Grey the slider out when there is no device
                canvas.fill_rounded(track, bar_h / 2.0, theme::blend(RECESSED, PANEL, 0.5));
            }
            if let Some(err) = &st.brightness_error
                && has
            {
                let _ = err;
                canvas.text(
                    "failed",
                    RectF::new(
                        c.brightness_value.x,
                        c.brightness_value.bottom(),
                        c.brightness_value.w,
                        theme.px(16.0),
                    ),
                    FONT_SANS,
                    theme.px(11.0),
                    WARN,
                    Align::Right,
                    VAlign::Top,
                );
            }
        }

        // Tuner toggle
        canvas.text(
            "Tuner",
            c.tuner_label,
            FONT_SANS_BOLD,
            theme.font_body(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        let t = c.tuner_toggle;
        let on = st.settings.tuner_enabled;
        let tr = t.h / 2.0;
        canvas.fill_rounded(t, tr, if on { GOOD } else { RECESSED });
        canvas.stroke_rounded(t, tr, BORDER);
        let knob_x = if on { t.right() - tr } else { t.x + tr };
        canvas.fill_circle(knob_x, t.center_y(), tr - theme.px(5.0), TEXT);
        let state_label = RectF::new(t.right() + theme.px(14.0), t.y, theme.px(200.0), t.h);
        canvas.text(
            if on { "ON" } else { "OFF" },
            state_label,
            FONT_SANS_BOLD,
            theme.font_body(),
            if on { TEXT } else { TEXT_DIM },
            Align::Left,
            VAlign::Middle,
        );

        // Restart MIDI driver
        canvas.text(
            "MIDI driver",
            c.restart_label,
            FONT_SANS_BOLD,
            theme.font_body(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        let btn_colour = if st.restart_busy {
            BUTTON_PRESSED
        } else {
            BUTTON
        };
        canvas.fill_rounded(c.restart_btn, theme.px(8.0), btn_colour);
        let label = if st.restart_busy {
            "RESTARTING..."
        } else {
            "RESTART MIDI DRIVER"
        };
        canvas.text(
            label,
            c.restart_btn,
            FONT_SANS_BOLD,
            (c.restart_btn.h * 0.36)
                .min((c.restart_btn.w * 0.92) / 9.5)
                .max(theme.px(10.0)),
            TEXT,
            Align::Center,
            VAlign::Middle,
        );
        // Result message beside the button
        if let Some(ok) = st.restart_ok
            && !st.restart_busy
        {
            let msg_rect = RectF::new(
                c.restart_btn.right() + theme.px(14.0),
                c.restart_btn.y,
                (c.restart_label.x + c.title.w - (c.restart_btn.right() + theme.px(14.0))).max(0.0),
                c.restart_btn.h,
            );
            let (msg, colour) = if ok {
                ("Done", TUNE_OK)
            } else {
                ("Failed", WARN)
            };
            canvas.text(
                msg,
                msg_rect,
                FONT_SANS_BOLD,
                theme.font_small(),
                colour,
                Align::Left,
                VAlign::Middle,
            );
        }

        // Close button
        let close_colour = if self.active == Some(Part::Close) {
            BUTTON_PRESSED
        } else {
            BUTTON
        };
        canvas.fill_rounded(c.close_btn, theme.px(8.0), close_colour);
        canvas.text(
            "CLOSE",
            c.close_btn,
            FONT_SANS_BOLD,
            theme.font_body(),
            TEXT,
            Align::Center,
            VAlign::Middle,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::UdpSocket;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("qzn3t-settings-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn osc_receiver() -> (Arc<OscSender>, UdpSocket) {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_millis(100)))
            .unwrap();
        let port = rx.local_addr().unwrap().port();
        let osc = Arc::new(OscSender::new("127.0.0.1:0", &format!("127.0.0.1:{port}")).unwrap());
        (osc, rx)
    }

    #[test]
    fn parse_settings_round_trip() {
        let s = parse_settings(r#"{"master":0.8,"tuner_enabled":false}"#).unwrap();
        assert_eq!(s.master, 0.8);
        assert!(!s.tuner_enabled);
        assert!(parse_settings("").is_err());
        assert!(parse_settings(r#"{"master":2}"#).is_err());
        assert!(parse_settings(r#"{"tuner_enabled":1}"#).is_err());
        assert!(parse_settings(r#"{"bogus":1}"#).is_err());
        // Brightness: optional percentage 1..=100
        let s = parse_settings(r#"{"master":0.8,"tuner_enabled":true,"brightness":50}"#).unwrap();
        assert_eq!(s.brightness, Some(50.0));
        assert_eq!(parse_settings(r#"{"master":1}"#).unwrap().brightness, None);
        assert!(parse_settings(r#"{"brightness":0}"#).is_err());
        assert!(parse_settings(r#"{"brightness":101}"#).is_err());
        assert!(parse_settings(r#"{"brightness":"high"}"#).is_err());
    }

    #[test]
    fn brightness_applies_writes_and_persists() {
        let dir = temp_dir("brightness");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        // Fake sysfs backlight with max 31, current 15
        let sys = temp_dir("brightness-sys");
        let dev_dir = sys.join("panel_backlight@0");
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::write(dev_dir.join("max_brightness"), "31\n").unwrap();
        std::fs::write(dev_dir.join("brightness"), "15\n").unwrap();
        let dev = backlight::find_backlight(&sys).unwrap();

        let mut st = SettingsState::with_backlight(
            dir.clone(),
            osc.clone(),
            "/bin/true".into(),
            tuner.clone(),
            Some(dev.clone()),
        );
        assert!(st.has_backlight());
        // Not saved yet: reports the hardware's current value (~48%)
        let pct = st.brightness_percent().unwrap();
        assert!((pct - 15.0 / 31.0 * 100.0).abs() < 0.01, "pct {pct}");
        assert_eq!(st.settings.brightness, None);
        // Setting it writes the device and saves the setting
        st.set_brightness(50.0);
        assert_eq!(st.settings.brightness, Some(50.0));
        assert_eq!(dev.raw(), Some(16)); // 50% of 31 → 16
        assert_eq!(Settings::load(&dir).brightness, Some(50.0));
        assert!(st.brightness_error.is_none());
        // 0% is clamped to 1% (never fully dark)
        st.set_brightness(0.0);
        assert_eq!(st.settings.brightness, Some(1.0));
        assert_eq!(dev.raw(), Some(1));
        // A new state re-applies the saved brightness at start-up
        st.set_brightness(80.0);
        let st2 = SettingsState::with_backlight(
            dir.clone(),
            osc,
            "/bin/true".into(),
            tuner,
            Some(dev.clone()),
        );
        assert_eq!(st2.settings.brightness, Some(80.0));
        assert_eq!(dev.raw(), Some(dev.raw_for_percent(80.0)));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&sys);
    }

    #[test]
    fn brightness_without_device_reports_unavailable() {
        let dir = temp_dir("nobrightness");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let mut st =
            SettingsState::with_backlight(dir.clone(), osc, "/bin/true".into(), tuner, None);
        assert!(!st.has_backlight());
        assert_eq!(st.brightness_percent(), None);
        st.set_brightness(50.0);
        assert!(st.brightness_error.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_save_and_load_round_trip() {
        let dir = temp_dir("save");
        let s = Settings {
            master: 0.65,
            tuner_enabled: false,
            brightness: Some(40.0),
        };
        s.save(&dir);
        let loaded = Settings::load(&dir);
        assert_eq!(loaded, s);
        // Missing file → defaults
        let _ = std::fs::remove_file(dir.join(SETTINGS_FILE));
        assert_eq!(Settings::load(&dir), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn master_volume_sends_osc_and_saves() {
        let dir = temp_dir("master");
        let (osc, rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner);
        st.set_master(0.4);
        assert_eq!(st.settings.master, 0.4);
        // OSC /M/0.4 went to the mixer
        let mut buf = [0u8; 128];
        let (n, _) = rx.recv_from(&mut buf).unwrap();
        let pkt = rosc::decoder::decode_udp(&buf[..n]).unwrap().1;
        match pkt {
            rosc::OscPacket::Message(m) => {
                assert_eq!(m.addr, "/M/{}");
                assert_eq!(m.args, vec![rosc::OscType::Float(0.4)]);
            }
            other => panic!("unexpected {other:?}"),
        }
        // Saved to disk
        let saved = Settings::load(&dir);
        assert_eq!(saved.master, 0.4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tuner_toggle_sets_shared_control_and_saves() {
        let dir = temp_dir("tuner");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: false }));
        // A saved "off" setting is applied to the shared tuner control
        Settings {
            master: 1.0,
            tuner_enabled: false,
            brightness: None,
        }
        .save(&dir);
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner.clone());
        assert!(!tuner.lock().unwrap().enabled);
        assert!(!st.settings.tuner_enabled);
        st.set_tuner_enabled(true);
        assert!(st.settings.tuner_enabled);
        assert!(tuner.lock().unwrap().enabled);
        assert!(Settings::load(&dir).tuner_enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_runs_script_in_background() {
        let dir = temp_dir("restart");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let script = dir.join("restart.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut st = SettingsState::new(dir.clone(), osc, script.to_str().unwrap().into(), tuner);
        st.start_restart();
        assert!(st.restart_busy);
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while st.restart_busy && Instant::now() < deadline {
            st.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!st.restart_busy);
        assert_eq!(st.restart_ok, Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_open_close_by_button_and_outside_tap() {
        let dir = temp_dir("overlay");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let state = Arc::new(Mutex::new(SettingsState::new(
            dir.clone(),
            osc,
            "/bin/true".into(),
            tuner,
        )));
        let bounds = RectF::new(0.0, 0.0, 1280.0, 640.0);
        let theme = Theme::new(1280, 640);
        let mut btn = SettingsButton::new(RectF::new(900.0, 10.0, 60.0, 60.0), state.clone());
        assert!(!state.lock().unwrap().is_open());
        btn.on_pointer(PointerEvent {
            kind: MouseEventType::Down,
            x: 930.0,
            y: 40.0,
        });
        btn.on_pointer(PointerEvent {
            kind: MouseEventType::Up,
            x: 930.0,
            y: 40.0,
        });
        assert!(state.lock().unwrap().is_open());
        let mut ov = SettingsOverlay::new(bounds, state.clone());
        assert!(ov.is_visible());
        let c = ov.controls(&theme);
        // Tap the Close button
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Down,
            x: c.close_btn.center_x(),
            y: c.close_btn.center_y(),
        });
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Up,
            x: c.close_btn.center_x(),
            y: c.close_btn.center_y(),
        });
        assert!(!state.lock().unwrap().is_open());
        // Reopen and tap outside the panel
        state.lock().unwrap().set_open(true);
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Down,
            x: 5.0,
            y: 5.0,
        });
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Up,
            x: 5.0,
            y: 5.0,
        });
        assert!(!state.lock().unwrap().is_open());
        // Master slider drag
        state.lock().unwrap().set_open(true);
        let s = c.master_slider;
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Down,
            x: s.x + s.w * 0.25,
            y: s.center_y(),
        });
        assert!((state.lock().unwrap().settings.master - 0.25).abs() < 0.01);
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Move,
            x: s.x + s.w * 0.75,
            y: s.center_y(),
        });
        assert!((state.lock().unwrap().settings.master - 0.75).abs() < 0.01);
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Up,
            x: s.x + s.w * 0.75,
            y: s.center_y(),
        });
        assert!((state.lock().unwrap().settings.master - 0.75).abs() < 0.01);
        // Tuner toggle tap
        let t = c.tuner_toggle;
        assert!(state.lock().unwrap().settings.tuner_enabled);
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Down,
            x: t.center_x(),
            y: t.center_y(),
        });
        ov.on_pointer(PointerEvent {
            kind: MouseEventType::Up,
            x: t.center_x(),
            y: t.center_y(),
        });
        assert!(!state.lock().unwrap().settings.tuner_enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
