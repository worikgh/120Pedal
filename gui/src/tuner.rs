//! The tuner: a compact read-out in the top bar and a full-screen
//! overlay with a large note and cents meter.
//!
//! Both views are painted from the same live `TunerData` (polled twice a
//! second by the detector threads).  The compact read-out is a button:
//! tapping it opens the overlay; tapping the overlay (anywhere) closes
//! it.

use crate::input::PointerEvent;
use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::theme::{self, *};
use crate::widget::Widget;
use simple::event::MouseEventType;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tuner::get_results;
pub use tuner::{TunerArgs, TunerData, TunerNote};

/// The number of "cents" above or below the actual tuned frequency
/// that is defined as "in tune"
const CENTS_TOLERANCE: f32 = 10.0;
/// The limit.  If the absolute value of `cents` is above this the display
/// is "100% out of tune"
const CENTS_LIMIT: f32 = 20.0;
/// No new tuner data for this long means "no signal"
const NO_SIGNAL_AFTER: Duration = Duration::from_millis(2_000);

/// Tuner data shared between the detector thread and the UI
type TunerDataMutex = Arc<Mutex<Option<TunerData>>>;

/// The note name (letter + optional sharp) and octave for display
struct NoteDisplay {
    letter: &'static str,
    sharp: bool,
    octave: String,
}

fn note_display(data: &TunerData) -> NoteDisplay {
    let (letter, sharp) = match data.note {
        TunerNote::A => ("A", false),
        TunerNote::ASharp => ("A", true),
        TunerNote::B => ("B", false),
        TunerNote::C => ("C", false),
        TunerNote::CSharp => ("C", true),
        TunerNote::D => ("D", false),
        TunerNote::DSharp => ("D", true),
        TunerNote::E => ("E", false),
        TunerNote::F => ("F", false),
        TunerNote::FSharp => ("F", true),
        TunerNote::G => ("G", false),
        TunerNote::GSharp => ("G", true),
    };
    let octave = if (0..=9).contains(&data.octave) {
        format!("{}", data.octave)
    } else {
        "?".to_string()
    };
    NoteDisplay {
        letter,
        sharp,
        octave,
    }
}

/// How far out of tune, in [-1, 1], and the colour to use
fn tune_state(cents: f32) -> (f32, Colour) {
    let normalized = (cents / CENTS_LIMIT).clamp(-1.0, 1.0);
    let colour = if cents.abs() <= CENTS_TOLERANCE {
        TUNE_OK
    } else if cents < 0.0 {
        WARN
    } else {
        INFO
    };
    (normalized, colour)
}

/// Tuner detection threads (created only while enabled)
struct Detector {
    kill_flag: Arc<AtomicBool>,
    consumer: Option<JoinHandle<()>>,
    producer: Option<JoinHandle<()>>,
    data: TunerDataMutex,
}

impl Detector {
    fn start() -> Self {
        let tuner_args = TunerArgs {
            connect_port: Some("system:capture_1".to_string()),
        };
        let (tx, rx) = mpsc::channel::<TunerData>();
        let kill_flag = Arc::new(AtomicBool::new(false));
        let data: TunerDataMutex = Arc::new(Mutex::new(None));
        let producer = get_results(&tuner_args, tx, kill_flag.clone());
        let data_arc = data.clone();
        let consumer = thread::spawn(move || {
            let mut last_updated = Instant::now();
            loop {
                match rx.try_recv() {
                    Ok(td) => {
                        *data_arc.lock().unwrap() = Some(td);
                        last_updated = Instant::now();
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        eprintln!("Error tuner: Tuner channel disconnected");
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        if last_updated.elapsed() > NO_SIGNAL_AFTER {
                            *data_arc.lock().unwrap() = None;
                        }
                    }
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        Self {
            kill_flag,
            consumer: Some(consumer),
            producer: Some(producer),
            data,
        }
    }

    fn stop(&mut self) {
        self.kill_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.producer.take() {
            _ = h.join();
        }
        if let Some(h) = self.consumer.take() {
            _ = h.join();
        }
    }

    fn current(&self) -> Option<TunerData> {
        // `TunerData` is not `Clone`; copy the fields out
        self.data.lock().unwrap().as_ref().map(|d| TunerData {
            note: d.note.clone(),
            octave: d.octave,
            cents_offset: d.cents_offset,
        })
    }
}

impl Drop for Detector {
    fn drop(&mut self) {
        self.stop();
    }
}

/// State shared between the compact read-out and the full-screen overlay
pub struct TunerState {
    detector: Option<Detector>,
    overlay_open: bool,
    /// Data used when there is no detector (tests)
    test_data: Mutex<Option<TunerData>>,
    /// On/off switch shared with the Settings overlay.  The detector
    /// threads are stopped while disabled.
    control: Option<Arc<Mutex<crate::settings::TunerControl>>>,
    /// Whether the detector was running on the last `sync_enabled`
    running: bool,
}

impl TunerState {
    /// Enabled tuner with no settings link (tests, `--tuner-demo`)
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            detector: Some(Detector::start()),
            overlay_open: false,
            test_data: Mutex::new(None),
            control: None,
            running: true,
        }
    }

    /// Tuner controlled by the Settings switch.  The detector threads
    /// are started only if `enabled`; `sync_enabled` stops/starts them
    /// when the switch changes.
    pub fn new_controlled(control: Arc<Mutex<crate::settings::TunerControl>>) -> Self {
        let enabled = control.lock().unwrap().enabled;
        Self {
            detector: if enabled {
                Some(Detector::start())
            } else {
                None
            },
            overlay_open: false,
            test_data: Mutex::new(None),
            control: Some(control),
            running: enabled,
        }
    }

    /// Start or stop the detector to match the Settings switch.
    /// Returns true if the state changed (for repaint decisions).
    pub fn sync_enabled(&mut self) -> bool {
        let Some(control) = self.control.as_ref() else {
            return false;
        };
        let enabled = control.lock().unwrap().enabled;
        if enabled == self.running {
            return false;
        }
        self.running = enabled;
        if enabled {
            if self.detector.is_none() {
                self.detector = Some(Detector::start());
            }
        } else if let Some(mut d) = self.detector.take() {
            d.stop();
        }
        true
    }

    /// Whether the tuner is switched on in settings
    pub fn enabled(&self) -> bool {
        self.control
            .as_ref()
            .map(|c| c.lock().unwrap().enabled)
            .unwrap_or(true)
    }

    /// State without detector threads (tests)
    #[cfg(test)]
    pub fn new_without_detector() -> Self {
        Self {
            detector: None,
            overlay_open: false,
            test_data: Mutex::new(None),
            control: None,
            running: false,
        }
    }

    /// Open or close the full-screen tuner overlay
    pub fn set_overlay(&mut self, open: bool) {
        self.overlay_open = open;
    }
    /// Replace the tuner read-out data directly (used by `--tuner-demo`
    /// snapshots and tests); detaches the detector so its data does not
    /// overwrite this.
    pub fn set_data(&mut self, data: Option<TunerData>) {
        if let Some(mut d) = self.detector.take() {
            d.stop();
        }
        *self.test_data.lock().unwrap() = data;
    }
    pub fn overlay_open(&self) -> bool {
        self.overlay_open
    }
    pub fn current(&self) -> Option<TunerData> {
        match self.detector.as_ref() {
            Some(d) => d.current(),
            None => self.test_data.lock().unwrap().as_ref().map(|d| TunerData {
                note: d.note.clone(),
                octave: d.octave,
                cents_offset: d.cents_offset,
            }),
        }
    }
}

/// The in-tune band as a fraction of the full ±CENTS_LIMIT scale.
/// The meter's full width represents ±CENTS_LIMIT cents so the in-tune
/// (green) band is the middle ±CENTS_TOLERANCE.
const BAND_FRAC: f32 = CENTS_TOLERANCE / CENTS_LIMIT;

/// Draw a horizontal cents meter inside `meter` with the in-tune band,
/// ticks at ±20, ±10 and 0 cents, and a pointer at `cents`.
/// `bg` is the colour behind the band, `band_colour` the in-tune band.
/// Returns the gradient colours for the pointer.
fn paint_meter(
    canvas: &mut Canvas,
    meter: RectF,
    cents: f32,
    bg: Colour,
    band_colour: Colour,
    pointer_colour: Colour,
    pointer_w: f32,
) {
    canvas.fill_rounded(meter, meter.h / 2.0, bg);
    let band_half = meter.w * 0.5 * BAND_FRAC;
    let band = RectF::new(
        meter.center_x() - band_half,
        meter.y,
        2.0 * band_half,
        meter.h,
    );
    canvas.fill_rounded(band, meter.h / 2.0, band_colour);
    // Ticks at -20, -10, 0, +10, +20 cents
    for c in [
        -CENTS_LIMIT,
        -CENTS_TOLERANCE,
        0.0,
        CENTS_TOLERANCE,
        CENTS_LIMIT,
    ] {
        let x = meter.center_x() + c / CENTS_LIMIT * meter.w * 0.5;
        let tick = if c == 0.0 {
            pointer_w * 0.22
        } else {
            pointer_w * 0.11
        };
        canvas.fill(
            RectF::new(x - tick / 2.0, meter.y - 4.0, tick, meter.h + 8.0),
            bg,
        );
    }
    let norm = (cents / CENTS_LIMIT).clamp(-1.0, 1.0);
    let px = meter.center_x() + norm * meter.w * 0.5;
    let pointer = RectF::new(
        px - pointer_w / 2.0,
        meter.y - pointer_w * 0.45,
        pointer_w,
        meter.h + pointer_w * 0.9,
    );
    canvas.fill_rounded(pointer, pointer_w / 2.0, pointer_colour);
}

/// The compact tuner read-out in the top bar.  Tapping it opens the
/// full-screen overlay.
pub struct TunerReadout {
    bounds: RectF,
    state: Arc<Mutex<TunerState>>,
    pressed: bool,
    /// (cents, note name, octave, enabled) as last reported by `update`
    last: Option<(i32, String, i32, bool)>,
}

impl TunerReadout {
    pub fn new(bounds: RectF, state: Arc<Mutex<TunerState>>) -> Self {
        Self {
            bounds,
            state,
            pressed: false,
            last: None,
        }
    }
}

/// A cheap signature of what the tuner shows (to detect changes)
fn tuner_signature(state: &TunerState) -> (i32, String, i32, bool) {
    match state.current() {
        Some(d) => {
            let nd = note_display(&d);
            (
                d.cents_offset.round() as i32,
                format!("{}{}", nd.letter, if nd.sharp { "#" } else { "" }),
                d.octave,
                state.enabled(),
            )
        }
        None => (i32::MIN, String::new(), i32::MIN, state.enabled()),
    }
}

impl Widget for TunerReadout {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        let mut state = self.state.lock().unwrap();
        let mut changed = state.sync_enabled();
        let sig = tuner_signature(&state);
        if self.last.as_ref() != Some(&sig) {
            self.last = Some(sig);
            changed = true;
        }
        changed
    }

    fn on_pointer(&mut self, event: PointerEvent) {
        match event.kind {
            MouseEventType::Down => self.pressed = self.bounds.contains(event.x, event.y),
            MouseEventType::Up => {
                if self.pressed && self.bounds.contains(event.x, event.y) {
                    self.state.lock().unwrap().set_overlay(true);
                }
                self.pressed = false;
            }
            MouseEventType::Move => {}
        }
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        let heat = if self.pressed {
            BUTTON_PRESSED
        } else {
            RECESSED
        };
        canvas.fill_rounded(b, theme.radius() * 0.8, heat);

        let state = self.state.lock().unwrap();
        if !state.enabled() {
            canvas.text(
                "TUNER OFF",
                b.inset(theme.pad()),
                FONT_SANS_BOLD,
                theme.font_body(),
                TEXT_DIM,
                Align::Center,
                VAlign::Middle,
            );
            return;
        }
        let data = state.current();
        drop(state);
        match data {
            None => {
                canvas.text(
                    "NO SIGNAL",
                    b.inset(theme.pad()),
                    FONT_SANS_BOLD,
                    theme.font_body(),
                    TEXT_DIM,
                    Align::Center,
                    VAlign::Middle,
                );
                // Small hint on the right that the read-out is tappable
                let hint = RectF::new(b.right() - b.h * 1.6, b.y, b.h * 1.4, b.h);
                canvas.text(
                    "TAP",
                    hint,
                    FONT_SANS,
                    theme.font_small(),
                    TEXT_DIM,
                    Align::Center,
                    VAlign::Middle,
                );
            }
            Some(ref d) => {
                let nd = note_display(d);
                let cents = d.cents_offset;
                let (_, colour) = tune_state(cents);
                let pad = theme.gap();

                // Left block: note letter, optional sharp, octave below
                let inner = b.inset(pad);
                let note_size = (b.h * 0.58).min(inner.w * 0.30);
                let block_w = note_size * 1.75;
                let (note_block, rest) = inner.split_left(block_w);
                let letter_w = note_size * 0.72;
                let letter_rect = RectF::new(note_block.x, b.y, letter_w, b.h);
                canvas.text(
                    nd.letter,
                    letter_rect,
                    FONT_SANS_BOLD,
                    note_size,
                    TEXT,
                    Align::Left,
                    VAlign::Middle,
                );
                if nd.sharp {
                    let sharp_rect = RectF::new(
                        letter_rect.right() - note_size * 0.08,
                        b.y,
                        note_size * 0.42,
                        b.h,
                    );
                    canvas.text(
                        "#",
                        sharp_rect,
                        FONT_SANS_BOLD,
                        note_size * 0.52,
                        TEXT,
                        Align::Left,
                        VAlign::Middle,
                    );
                }
                let oct_rect = RectF::new(
                    letter_rect.right() + note_size * 0.34,
                    b.y + b.h * 0.5,
                    note_size * 0.55,
                    b.h * 0.42,
                );
                canvas.text(
                    &nd.octave,
                    oct_rect,
                    FONT_SANS_BOLD,
                    b.h * 0.28,
                    TEXT_DIM,
                    Align::Left,
                    VAlign::Top,
                );

                // Right: cents value
                let val_w = theme.px(64.0).min(rest.w * 0.28);
                let (rest, val_rect) = rest.split_right(val_w);
                let val = format!("{:+.0}¢", cents.round());
                canvas.text(
                    &val,
                    val_rect,
                    FONT_SANS_BOLD,
                    theme.font_body(),
                    colour,
                    Align::Right,
                    VAlign::Middle,
                );

                // Centre: horizontal cents meter, clear of the note and value
                let centre = rest.inset_xy(theme.px(12.0), 0.0);
                let meter_h = theme.px(10.0);
                let metre_w = centre.w.clamp(theme.px(80.0), theme.px(520.0));
                let meter = RectF::new(
                    centre.center_x() - metre_w / 2.0,
                    b.center_y() - meter_h / 2.0,
                    metre_w,
                    meter_h,
                );
                paint_meter(
                    canvas,
                    meter,
                    cents,
                    BG,
                    theme::blend(BG, TUNE_OK, 0.55),
                    colour,
                    theme.px(8.0),
                );
            }
        }
    }
}

/// The full-screen tuner overlay.  Tapping anywhere closes it (and the
/// whole screen behind it is blocked from input while open).
pub struct TunerOverlay {
    bounds: RectF,
    state: Arc<Mutex<TunerState>>,
    pressed: bool,
}

impl TunerOverlay {
    pub fn new(bounds: RectF, state: Arc<Mutex<TunerState>>) -> Self {
        Self {
            bounds,
            state,
            pressed: false,
        }
    }
}

impl Widget for TunerOverlay {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn is_visible(&self) -> bool {
        self.state.lock().unwrap().overlay_open()
    }
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        self.state.lock().unwrap().sync_enabled()
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        match event.kind {
            MouseEventType::Down => self.pressed = true,
            MouseEventType::Up => {
                if self.pressed {
                    self.state.lock().unwrap().set_overlay(false);
                }
                self.pressed = false;
            }
            MouseEventType::Move => {}
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        canvas.fill(b, BG);

        let state = self.state.lock().unwrap();
        if !state.enabled() {
            let msg = RectF::new(b.x, b.y, b.w, b.center_y() + theme.px(10.0));
            canvas.text(
                "TUNER OFF",
                msg,
                FONT_SANS_BOLD,
                theme.font_large(),
                TEXT_DIM,
                Align::Center,
                VAlign::Bottom,
            );
            canvas.text(
                "TAP TO CLOSE",
                RectF::new(b.x, b.center_y() + theme.px(10.0), b.w, b.h * 0.4),
                FONT_SANS,
                theme.font_body(),
                TEXT_DIM,
                Align::Center,
                VAlign::Top,
            );
            return;
        }
        let data = state.current();
        drop(state);
        let Some(ref d) = data else {
            let msg = RectF::new(b.x, b.y, b.w, b.center_y() + theme.px(10.0));
            canvas.text(
                "NO SIGNAL",
                msg,
                FONT_SANS_BOLD,
                theme.font_large(),
                TEXT_DIM,
                Align::Center,
                VAlign::Bottom,
            );
            canvas.text(
                "TAP TO CLOSE",
                RectF::new(b.x, b.center_y() + theme.px(10.0), b.w, b.h * 0.4),
                FONT_SANS,
                theme.font_body(),
                TEXT_DIM,
                Align::Center,
                VAlign::Top,
            );
            return;
        };
        let nd = note_display(d);
        let cents = d.cents_offset;
        let (_, colour) = tune_state(cents);
        let pad = theme.px(36.0);

        // Left column: big note with accidental and octave
        let left = RectF::new(b.x + pad, b.y + pad, b.w * 0.38, b.h - 2.0 * pad);
        let (note_area, oct_area) = left.split_top(left.h * 0.66);
        let note_size = (note_area.h * 0.92).min(note_area.w * 0.85);
        canvas.text(
            nd.letter,
            note_area,
            FONT_SANS_BOLD,
            note_size,
            TEXT,
            Align::Center,
            VAlign::Middle,
        );
        if nd.sharp {
            let sharp = RectF::new(
                note_area.right() - note_size * 0.22,
                note_area.y,
                note_size * 0.34,
                note_area.h * 0.6,
            );
            canvas.text(
                "#",
                sharp,
                FONT_SANS_BOLD,
                note_size * 0.42,
                TEXT,
                Align::Left,
                VAlign::Middle,
            );
        }
        canvas.text(
            &nd.octave,
            oct_area,
            FONT_SANS_BOLD,
            theme.font_large(),
            TEXT_DIM,
            Align::Center,
            VAlign::Top,
        );

        // Right column: state label, meter, cents value, close hint
        let right = RectF::new(b.x + b.w * 0.44, b.y + pad, b.w * 0.52, b.h - 2.0 * pad);
        let (state_rect, rest) = right.split_top(right.h * 0.22);
        let state_label = if cents < -CENTS_TOLERANCE {
            "FLAT - TUNE UP"
        } else if cents > CENTS_TOLERANCE {
            "SHARP - TUNE DOWN"
        } else {
            "IN TUNE"
        };
        canvas.text(
            state_label,
            state_rect,
            FONT_SANS_BOLD,
            theme.px(28.0),
            colour,
            Align::Center,
            VAlign::Middle,
        );

        let (meter_row, rest) = rest.split_top(rest.h * 0.45);
        let meter_h = theme.px(32.0);
        let meter = RectF::new(
            meter_row.x,
            meter_row.center_y() - meter_h / 2.0,
            meter_row.w,
            meter_h,
        );
        paint_meter(
            canvas,
            meter,
            cents,
            RECESSED,
            theme::blend(RECESSED, TUNE_OK, 0.6),
            colour,
            theme.px(18.0),
        );

        let (val_rect, rest) = rest.split_top(rest.h * 0.55);
        let val = format!("{:+.0} cents", cents.round());
        canvas.text(
            &val,
            val_rect,
            FONT_SANS_BOLD,
            theme.px(40.0),
            TEXT,
            Align::Center,
            VAlign::Middle,
        );

        canvas.text(
            "TAP ANYWHERE TO CLOSE",
            RectF::new(rest.x, rest.y, rest.w, rest.h - theme.px(8.0)),
            FONT_SANS,
            theme.font_small(),
            TEXT_DIM,
            Align::Center,
            VAlign::Bottom,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuner_signature_changes_only_when_displayed_data_changes() {
        let state = TunerState::new_without_detector();
        let a = tuner_signature(&state);
        // No data: signature is stable
        assert_eq!(a, tuner_signature(&state));
        // New data → different signature
        let data = TunerData {
            note: TunerNote::A,
            octave: 2,
            cents_offset: 3.0,
        };
        {
            // set_data without detector writes the test slot
            let mut state = TunerState::new_without_detector();
            state.set_data(Some(TunerData {
                note: TunerNote::A,
                octave: 2,
                cents_offset: 3.0,
            }));
            let b = tuner_signature(&state);
            assert_ne!(a, b);
            assert_eq!(b, tuner_signature(&state));
            // A sub-cent change does not change the rounded signature
            state.set_data(Some(TunerData {
                note: TunerNote::A,
                octave: 2,
                cents_offset: 3.2,
            }));
            assert_eq!(b, tuner_signature(&state));
            // A change of cents by 1 does
            state.set_data(Some(TunerData {
                note: TunerNote::A,
                octave: 2,
                cents_offset: 4.0,
            }));
            assert_ne!(b, tuner_signature(&state));
        }
        let _ = data;
    }

    #[test]
    fn tune_state_thresholds() {
        let (_, c) = tune_state(0.0);
        assert_eq!(c, TUNE_OK);
        let (_, c) = tune_state(-15.0);
        assert_eq!(c, WARN);
        let (_, c) = tune_state(15.0);
        assert_eq!(c, INFO);
        let (n, _) = tune_state(-100.0);
        assert_eq!(n, -1.0);
        let (n, _) = tune_state(100.0);
        assert_eq!(n, 1.0);
        let (n, _) = tune_state(10.0);
        assert!((n - 0.5).abs() < 1e-6);
    }
}
