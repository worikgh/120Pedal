//! Front end for Qzn3t pedal
//! Designed to run on a touch screen
extern crate simple;
use crate::app::App;
use clap::Parser;
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use pedal_state::PedalState;
use pedal_state::read_state;
use pedal_state::write_state;
use send_osc::OscSender;
use simple::{event::MouseEventType, hide_mouse};
use std::cell::RefCell;
use std::env;
use std::error::Error;
use std::fs::metadata;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::exit;
use std::rc::Rc;
use std::path::Path;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::{Sender, channel};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tuner::TunerArgs;
use tuner::TunerData;
use tuner::TunerNote;
use tuner::get_results;
mod app;
mod input;
mod rect;
mod send_osc;
mod theme;
mod widget;
/// The number of "cents" above or below the actual tuned frequency
/// that is defined a s"in tune"
const CENTS_TOLERANCE: f32 = 10.0;
/// The limit.  If the absolute value of `cents` is above this the display is "100% out of tune"
const CENTS_LIMIT: f32 = 20.0;
/// The display limit: When `cents` crosses the line from "out of
/// tune" to "in tune" this is the proportion of the display that it
/// occupies.  Not zero, so it is still visible just before it
/// disappears
const CENTS_MIN_DISPLAY: f32 = 1.0 / 3.0;

use input::PointerEvent;
use rect::{Align, Canvas, RectF, VAlign};
use theme::*;
use widget::{Scene, Widget};

/// The tuner display
type TunerDataMutex = Arc<Mutex<Option<TunerData>>>;
#[derive(Debug)]
struct TunerDisplay {
    kill_flag: Arc<AtomicBool>,
    bounds: RectF,
    this_handle: Option<JoinHandle<()>>,
    get_result_handle: Option<JoinHandle<()>>,
    tuner_data: TunerDataMutex,
}
impl TunerDisplay {
    fn start_tuner() -> (
        JoinHandle<()>,
        JoinHandle<()>,
        Arc<AtomicBool>,
        TunerDataMutex,
    ) {
        let tuner_args = TunerArgs {
            connect_port: Some("system:capture_1".to_string()),
        };
        let (tx, rx) = mpsc::channel::<TunerData>();
        let kill_flag = Arc::new(AtomicBool::new(false));
        let kill_flag_ret = kill_flag.clone();
        let tuner_data = Arc::new(Mutex::new(None));
        let tuner_data_ret = tuner_data.clone();
        let gr_handle = get_results(&tuner_args, tx, kill_flag.clone());
        let tuner_data_arc = tuner_data.clone();

        let handle = thread::spawn(move || {
            let mut last_updated = Instant::now();
            loop {
                match rx.try_recv() {
                    Ok(td) => {
                        let mut t = tuner_data_arc.lock().unwrap();
                        *t = Some(td);
                        last_updated = Instant::now();
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        eprintln!("Error tuner: Tuner channel disconnected");
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        let elapsed = last_updated.elapsed();
                        // TODO: Make this an argument not constant 2_000
                        if elapsed.as_millis() > 2_000 {
                            let mut t = tuner_data_arc.lock().unwrap();
                            *t = None;
                        }
                    }
                };
                thread::sleep(Duration::from_millis(100));
            }
        });
        (handle, gr_handle, kill_flag_ret, tuner_data_ret)
    }
    fn new(bounds: RectF) -> Self {
        let (handle, gr_handle, kill_flag, tuner_data) = Self::start_tuner();
        Self {
            bounds,
            this_handle: Some(handle),
            get_result_handle: Some(gr_handle),
            tuner_data,
            kill_flag,
        }
    }
}
impl Widget for TunerDisplay {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        if event.kind == MouseEventType::Up && self.bounds.contains(event.x, event.y) {
            let state = self.kill_flag.load(Ordering::SeqCst);
            let kill_flag_state = !state;
            self.kill_flag.store(kill_flag_state, Ordering::SeqCst);
            if kill_flag_state {
                if let Some(h) = self.this_handle.take() {
                    _ = h.join();
                }
                if let Some(h) = self.get_result_handle.take() {
                    _ = h.join();
                }
            } else {
                let r = Self::start_tuner();
                self.this_handle = Some(r.0);
                self.get_result_handle = Some(r.1);
                self.kill_flag = r.2;
                self.tuner_data = r.3;
            }
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let bounds = self.bounds;
        let killed = self.kill_flag.load(Ordering::SeqCst);
        if killed {
            // Off: dimmed "tuner off" placeholder, no random noise
            canvas.fill_rounded(bounds, 8.0, RECESSED);
            canvas.text("TUNER OFF", bounds, FONT_SANS_BOLD, 18.0, TEXT_DIM, Align::Center, VAlign::Middle);
            return;
        }
        match &*self.tuner_data.lock().unwrap() {
            None => {
                // No data to display yet.
                canvas.fill_rounded(bounds, 8.0, RECESSED);
                canvas.text("TUNER: NO SIGNAL", bounds, FONT_SANS_BOLD, 18.0, TEXT_DIM, Align::Center, VAlign::Middle);
            }
            Some(data) => {
                // Got some data to display.
                let (x, y, w, h) = (bounds.x, bounds.y, bounds.w, bounds.h);
                canvas.fill_rounded(bounds, 8.0, WHITE);

                // The bounding boxes
                // Rectangle for note and rect for modifier
                let ww = 2.0 * w / 3.0;
                let hh = 2.0 * h / 3.0;
                let margin = 5.0;
                // The note letter
                let note_rect = {
                    let xx = x + margin;
                    let yy = y + h / 3.0;
                    RectF::new(xx, yy, ww, hh)
                };
                // The sharp symbol
                let mod_rect = {
                    let xx = x + w / 3.0;
                    let yy = margin + y + h / 3.0 - hh / 2.0;
                    RectF::new(xx, yy, ww, hh)
                };
                // The octave
                let oct_rect = {
                    let ww = w / 3.0;
                    let hh = h / 3.0;
                    RectF::new(x + margin, y + margin, ww, hh)
                };
                // The cents scale
                let cents_rect = {
                    let xx = x + w / 4.0;
                    let yy = y;
                    let hh = h;
                    let ww = 3.0 * w / 4.0;
                    RectF::new(xx, yy, ww, hh)
                };
                let tuner_note = data.note.clone();
                let note: &str = match tuner_note {
                    TunerNote::A | TunerNote::ASharp => "A",
                    TunerNote::B => "B",
                    TunerNote::C | TunerNote::CSharp => "C",
                    TunerNote::D | TunerNote::DSharp => "D",
                    TunerNote::E => "E",
                    TunerNote::F | TunerNote::FSharp => "F",
                    TunerNote::G | TunerNote::GSharp => "G",
                };
                let modifier = if tuner_note == TunerNote::A
                    || tuner_note == TunerNote::B
                    || tuner_note == TunerNote::C
                    || tuner_note == TunerNote::D
                    || tuner_note == TunerNote::E
                    || tuner_note == TunerNote::F
                    || tuner_note == TunerNote::G
                {
                    None
                } else {
                    Some("#")
                };
                let octave = data.octave;
                let octave = if (0..=9).contains(&octave) {
                    format!("{}", octave)
                } else {
                    "?".to_string()
                };

                let cents = data.cents_offset.round().clamp(-100.0, 100.0);

                // The size of the bar that indicates if below or
                // above tuned.
                let cents_display_min = CENTS_MIN_DISPLAY * h;
                let cents_display_max = h;
                let hh = if cents.abs() > CENTS_LIMIT {
                    // If cents.abs() > CENTS_LIMIT then it is 100% There is
                    // no point distinguishing levels if worse than
                    // that
                    cents_display_max
                } else if cents.abs() < CENTS_TOLERANCE {
                    // The minimum that is displayed before it is "in tune"
                    // Use about a third of the display
                    cents_display_min
                } else {
                    // Linearly interpolate
                    let numerator = cents.abs() - CENTS_TOLERANCE;
                    let denominator = CENTS_LIMIT - CENTS_TOLERANCE;
                    let proportion: f32 = numerator / denominator;
                    // Calculate how much of the area available to fill with colour
                    cents_display_min + proportion * (cents_display_max - cents_display_min)
                } / 2.0; // It is two halves, so half the calculated size

                if cents < -CENTS_TOLERANCE {
                    // Flat: bottom half
                    let y = cents_rect.center_y();
                    canvas.fill(RectF::new(cents_rect.x, y, cents_rect.w, hh), WARN);
                } else if cents > CENTS_TOLERANCE {
                    // Sharp: top half
                    let y = cents_rect.center_y() - hh;
                    canvas.fill(RectF::new(cents_rect.x, y, cents_rect.w, hh), INFO);
                } else {
                    // In tune: a band across the middle
                    let y = cents_rect.center_y() - hh;
                    canvas.fill(RectF::new(cents_rect.x, y, cents_rect.w, 2.0 * hh), TUNE_OK);
                }

                // Draw the octave
                canvas.text(&octave, oct_rect, FONT_SERIF_BOLD, (oct_rect.h * 0.9).round(), BLACK, Align::Center, VAlign::Middle);

                // Draw the note
                canvas.text(note, note_rect, FONT_SERIF_BOLD, note_rect.h * 0.9, BLACK, Align::Center, VAlign::Middle);

                if let Some(m) = modifier {
                    canvas.text(m, mod_rect, FONT_SERIF_BOLD, mod_rect.h * 0.7, BLACK, Align::Center, VAlign::Middle);
                }
            }
        }
    }
}

/// Button to mute the mixer
#[derive(Debug)]
struct MuteButton {
    bounds: RectF,
    muted: bool,
    osc: Rc<OscSender>, // Shared OSC transmitter
    pressed: bool,
    mouse_in: bool,
}
impl MuteButton {
    fn new(osc: Rc<OscSender>, bounds: RectF) -> Self {
        Self {
            bounds,
            pressed: false,
            muted: false,
            osc,
            mouse_in: false,
        }
    }
}
impl Widget for MuteButton {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        self.mouse_in = self.bounds.contains(event.x, event.y);
        match event.kind {
            MouseEventType::Down => self.pressed = true,
            MouseEventType::Up => {
                if self.pressed && self.mouse_in {
                    self.muted = !self.muted;
                    let value = if self.muted { 0.0 } else { 1.0 };
                    send_f32_osc(&self.osc, "/M/{}", value);
                }
                self.pressed = false;
            }
            MouseEventType::Move => {}
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let colour = if self.pressed && self.mouse_in {
            BUTTON_PRESSED
        } else if self.muted {
            WARN
        } else {
            GOOD
        };
        let text_colour = if self.pressed && self.mouse_in {
            TEXT
        } else {
            TEXT_ON_ACCENT
        };
        let label = if self.muted { "MUTED" } else { "MUTE" };
        canvas.fill_rounded(self.bounds, 8.0, colour);
        canvas.text(
            label,
            self.bounds,
            FONT_SANS_BOLD,
            self.bounds.h * 0.42,
            text_colour,
            Align::Center,
            VAlign::Middle,
        );
    }
}

/// Button that is highlighted while pressed, and is used to add (or
/// subtract) a value
#[derive(Debug)]
struct AdjButton {
    bounds: RectF,
    pressed: bool,
    mouse_in: bool,
    target: Rc<SliderState>,
    value: ButtonIncrement, // Add (or subtract) this value
}
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
/// The values that can be added to the slider value
enum ButtonIncrement {
    NegativeSmall,
    NegativeBig,
    PositiveSmall,
    PositiveBig,
}
impl ButtonIncrement {
    fn value(&self) -> isize {
        match self {
            ButtonIncrement::NegativeSmall => -1,
            ButtonIncrement::PositiveSmall => 1,
            ButtonIncrement::NegativeBig => -10,
            ButtonIncrement::PositiveBig => 10,
        }
    }
    fn is_big(&self) -> bool {
        matches!(self, ButtonIncrement::NegativeBig | ButtonIncrement::PositiveBig)
    }
    /// Label shown on the button
    fn label(&self) -> &'static str {
        match self {
            ButtonIncrement::NegativeSmall => "\u{2212}1",
            ButtonIncrement::PositiveSmall => "+1",
            ButtonIncrement::NegativeBig => "\u{2212}10",
            ButtonIncrement::PositiveBig => "+10",
        }
    }
}
impl AdjButton {
    fn new(bounds: RectF, value: ButtonIncrement, target: Rc<SliderState>) -> Self {
        Self {
            bounds,
            value,
            pressed: false,
            target,
            mouse_in: false,
        }
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        self.bounds.contains(x, y)
    }
    /// Apply the increment to the shared slider state and notify the
    /// mixer.  Returns the new value so the owning `Slider` can mirror it.
    fn apply(&self) -> f32 {
        let old_value = *self.target.value.borrow();
        let new_value = (old_value + (self.value.value() as f32 / 127.0)).clamp(0.0, 1.0);
        *self.target.value.borrow_mut() = new_value;
        let osc_msg = format!("/v/{}", self.target.idx);
        send_f32_osc(&self.target.osc, osc_msg.as_str(), new_value);
        new_value
    }
}
impl AdjButton {
    /// Pointer handling shared with the owning `Slider`: the slider
    /// calls this so the value it paints stays in step with the shared
    /// state.
    fn pointer(&mut self, event: PointerEvent) -> Option<f32> {
        self.mouse_in = self.contains(event.x, event.y);
        match event.kind {
            MouseEventType::Down => {
                self.pressed = true;
                None
            }
            MouseEventType::Up => {
                let result = if self.pressed && self.mouse_in {
                    Some(self.apply())
                } else {
                    None
                };
                self.pressed = false;
                result
            }
            MouseEventType::Move => None,
        }
    }
}
impl Widget for AdjButton {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        // Standalone use (not currently placed in a scene): no owning
        // slider, so only track the press state.
        self.mouse_in = self.contains(event.x, event.y);
        match event.kind {
            MouseEventType::Down => self.pressed = true,
            MouseEventType::Up => self.pressed = false,
            MouseEventType::Move => {}
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let active = self.pressed && self.mouse_in;
        let colour = if active {
            ACCENT
        } else if self.value.is_big() {
            theme::blend(BUTTON, ACCENT, 0.25)
        } else {
            BUTTON
        };
        let text_colour = if active { TEXT_ON_ACCENT } else { TEXT };
        canvas.fill_rounded(self.bounds, 6.0, colour);
        canvas.text(
            self.value.label(),
            self.bounds,
            FONT_SANS_BOLD,
            (self.bounds.h * 0.55).min(self.bounds.w * 0.42),
            text_colour,
            Align::Center,
            VAlign::Middle,
        );
    }
}

/// The state of a [Slider]
#[derive(Debug)]
struct SliderState {
    value: RefCell<f32>, // Value of slider
    osc: Rc<OscSender>,  // Shared OSC transmitter
    idx: u8,             // Identifier
}
impl SliderState {
    pub fn new(osc: Rc<OscSender>, initial_value: f32, idx: u8) -> Self {
        SliderState {
            value: RefCell::new(initial_value),
            osc,
            idx,
        }
    }
}

/// Adjusting one parameter.  Herein this controls the volume of one
/// effect.  One slider per effect.
#[derive(Debug)]
struct Slider {
    bounds: RectF,
    track: RectF,
    value: f32,

    // Graphical widgets
    add_one: AdjButton,
    add_ten: AdjButton,
    sub_one: AdjButton,
    sub_ten: AdjButton,

    // The index of the slider that identifies it and the flag to set
    // when selected.  This is shared with `main` so sliders can be
    // selected externally
    idx_selected: Rc<RefCell<IdxSelected>>,

    // Which sub-control is captured by the current pointer press, if any
    captured: Option<SliderPart>,
    // Pointer is inside the track while pressed (visual feedback)
    dragging: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SliderPart {
    Track,
    AddOne,
    AddTen,
    SubOne,
    SubTen,
}
/// Hold the selected state of [Slider].  TODO: Conceptually only one
/// [Slider] can be selected at a time - that is the "active effect".
/// This is a poor representation of that concept, as any number of
/// sliders can be selected.
#[derive(Debug)]
struct IdxSelected {
    idx: u8,
    selected: bool,
}
impl Slider {
    fn new(
        bounds: RectF,
        margin: f32,
        value: f32,
        idx: u8,
        osc: Rc<OscSender>,
    ) -> Self {
        let idx_selected = Rc::new(RefCell::new(IdxSelected {
            idx,
            selected: false,
        }));

        // Buttons for adding on top, subtracting at the bottom; +1/-1
        // on the left, +10/-10 on the right.  The track is the area
        // between them.
        let but_h = ((bounds.h * margin) * 0.75).max(28.0);
        let (top, rest) = bounds.split_top(but_h);
        let (track, bottom) = rest.split_bottom(but_h);
        let (top_l, top_r) = top.split_left(top.w / 2.0);
        let (bot_l, bot_r) = bottom.split_left(bottom.w / 2.0);
        let gap = 4.0;

        // Initialise the mixer settings
        let osc_msg = format!("/v/{}", idx);
        if let Err(err) = osc.send(osc_msg.as_str(), value) {
            eprintln!(
                "Error qzn3t_gui: Sending OSC initialising EffectMixer: {osc_msg}  Value: {value}  err: {err}"
            );
        }

        let slider_value = Rc::new(SliderState::new(osc, value, idx));
        let add_one = AdjButton::new(
            top_l.inset(gap),
            ButtonIncrement::PositiveSmall,
            Rc::clone(&slider_value),
        );
        let add_ten = AdjButton::new(
            top_r.inset(gap),
            ButtonIncrement::PositiveBig,
            Rc::clone(&slider_value),
        );
        let sub_one = AdjButton::new(
            bot_l.inset(gap),
            ButtonIncrement::NegativeSmall,
            Rc::clone(&slider_value),
        );
        let sub_ten = AdjButton::new(
            bot_r.inset(gap),
            ButtonIncrement::NegativeBig,
            Rc::clone(&slider_value),
        );

        Self {
            bounds,
            track,
            value,
            add_one,
            add_ten,
            sub_one,
            sub_ten,
            idx_selected,
            captured: None,
            dragging: false,
        }
    }

    fn select(&self, selected: bool) {
        self.idx_selected.borrow_mut().selected = selected;
    }

    fn is_selected(&self) -> bool {
        self.idx_selected.borrow().selected
    }

    /// Width of the painted/hit-tested track column, centred in `track`
    fn track_column(&self) -> RectF {
        let w = (self.track.w * 0.42).max(24.0);
        RectF::new(
            self.track.center_x() - w / 2.0,
            self.track.y,
            w,
            self.track.h,
        )
    }

    /// Map a pointer y to a slider value (0 bottom .. 1 top), clamped
    fn value_at(&self, y: f32) -> f32 {
        let col = self.track_column();
        (1.0 - (y - col.y) / col.h).clamp(0.0, 1.0)
    }

    /// Press on the track: jump the value to where the finger is
    fn handle_press(&mut self, y: f32) {
        let new_v = self.value_at(y);
        self.value = new_v;
        *self.slider_state().value.borrow_mut() = new_v;
        let osc_msg = format!("/v/{}", self.slider_state().idx);
        send_f32_osc(&self.slider_state().osc, &osc_msg, new_v);
    }

    fn slider_state(&self) -> &SliderState {
        &self.add_one.target
    }

    /// Deliver an event for `part` to the matching sub-control
    fn dispatch(&mut self, part: SliderPart, event: PointerEvent) {
        let new_value = match part {
            SliderPart::Track => {
                if event.kind == MouseEventType::Down {
                    self.dragging = true;
                }
                self.handle_press(event.y);
                None
            }
            SliderPart::AddOne => self.add_one.pointer(event),
            SliderPart::AddTen => self.add_ten.pointer(event),
            SliderPart::SubOne => self.sub_one.pointer(event),
            SliderPart::SubTen => self.sub_ten.pointer(event),
        };
        if let Some(v) = new_value {
            self.value = v;
        }
    }

    fn part_at(&self, x: f32, y: f32) -> Option<SliderPart> {
        if self.add_one.bounds.contains(x, y) {
            Some(SliderPart::AddOne)
        } else if self.add_ten.bounds.contains(x, y) {
            Some(SliderPart::AddTen)
        } else if self.sub_one.bounds.contains(x, y) {
            Some(SliderPart::SubOne)
        } else if self.sub_ten.bounds.contains(x, y) {
            Some(SliderPart::SubTen)
        } else if self.track_column().contains(x, y) {
            Some(SliderPart::Track)
        } else {
            None
        }
    }
}
impl Widget for Slider {
    fn bounds(&self) -> RectF {
        self.bounds
    }

    fn on_pointer(&mut self, event: PointerEvent) {
        match event.kind {
            MouseEventType::Down => {
                if let Some(part) = self.part_at(event.x, event.y) {
                    self.captured = Some(part);
                    self.dispatch(part, event);
                }
            }
            MouseEventType::Move => {
                if let Some(part) = self.captured {
                    self.dispatch(part, event);
                }
                // A captured press that has wandered off the track
                // ends the drag, but keeps the capture until Up.
                if self.captured == Some(SliderPart::Track) {
                    self.dragging = self.track_column().contains(event.x, event.y);
                }
            }
            MouseEventType::Up => {
                if let Some(part) = self.captured {
                    if part == SliderPart::Track && self.track_column().contains(event.x, event.y) {
                        self.handle_press(event.y);
                    }
                    self.dispatch(part, event);
                    self.dragging = false;
                }
                self.captured = None;
            }
        }
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let selected = self.is_selected();

        // Card background
        canvas.fill_rounded(self.bounds, theme.radius(), if selected { PANEL } else { BAR_BG });
        if selected {
            // Double-width outline so the selection is obvious on a
            // dim stage
            canvas.stroke_rounded(self.bounds, theme.radius(), ACCENT);
            canvas.stroke_rounded(self.bounds.inset(1.0), (theme.radius() - 1.0).max(0.0), ACCENT);
        }

        // Track recess
        let col = self.track_column();
        canvas.fill_rounded(col, col.w / 2.0, RECESSED);

        // Filled portion up to the value
        let v = self.value.clamp(0.0, 1.0);
        let fill_top = col.y + col.h * (1.0 - v);
        let fill = RectF::new(col.x, fill_top, col.w, col.bottom() - fill_top);
        if fill.h > 0.0 {
            canvas.fill_rounded(fill, col.w / 2.0, theme::blend(RECESSED, ACCENT, if selected { 0.55 } else { 0.30 }));
        }

        // Thumb
        let thumb_h = (col.h * 0.06).clamp(10.0, 22.0) * if selected || self.dragging { 1.25 } else { 1.0 };
        let thumb = RectF::new(col.x - 3.0, fill_top - thumb_h / 2.0, col.w + 6.0, thumb_h);
        canvas.fill_rounded(
            thumb,
            thumb_h / 2.0,
            if self.dragging { WHITE } else if selected { ACCENT } else { BUTTON_PRESSED },
        );

        // Tick marks at 25/50/75 %
        for f in [0.25, 0.5, 0.75] {
            let y = col.y + col.h * (1.0 - f);
            canvas.fill(RectF::new(col.right() + 4.0, y, 8.0, 1.0), BORDER);
        }

        // Buttons
        self.add_one.paint(canvas);
        self.add_ten.paint(canvas);
        self.sub_one.paint(canvas);
        self.sub_ten.paint(canvas);
    }
}

#[derive(Debug)]
/// Holder for the sliders that represent the volume (and selected
/// state) of each effect.
struct EffectContainer {
    bounds: RectF,

    pedal_state: PedalState,
    sliders: Vec<Slider>,
    state_rx: Receiver<PedalState>,
    dirty: bool,
    initialised: bool,
}
impl EffectContainer {
    fn new(
        pedal_state: PedalState,
        sliders: Vec<Slider>,
        bounds: RectF,
    ) -> Self {
        let (state_tx, state_rx) = channel();
        let _jh = monitor_pedal_state(state_tx.clone(), pedal_state.clone());
        Self {
            pedal_state,
            sliders,
            bounds,
            state_rx,
            dirty: false,
            initialised: false,
        }
    }

    /// The slider under a point, if any
    fn part_at(&self, x: f32, y: f32) -> Option<usize> {
        self.sliders
            .iter()
            .position(|s| s.part_at(x, y).is_some())
    }
}
impl Widget for EffectContainer {
    fn bounds(&self) -> RectF {
        self.bounds
    }

    fn on_pointer(&mut self, event: PointerEvent) {
        // Find the slider owning the captured part (or the one under
        // the pointer on Down) and forward the event to it.
        let target = self
            .sliders
            .iter()
            .position(|s| s.captured.is_some())
            .or_else(|| self.part_at(event.x, event.y));
        if let Some(i) = target {
            self.sliders[i].on_pointer(event);
            self.dirty = true;
        }
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        canvas.fill(self.bounds, BG);
        for s in self.sliders.iter_mut() {
            s.paint(canvas);
        }
    }

    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        let mut dirty = false;
        // 0. On the first update, sync the selection with the state we
        // were given (the monitor only sends changes).
        if !self.initialised {
            self.initialised = true;
            for s in self.sliders.iter() {
                let idx = s.idx_selected.borrow().idx;
                s.select(self.pedal_state.selected == Some(idx));
            }
        }
        // 1. Check if the selected channel has changed.
        if let Ok(r_state) = self.state_rx.try_recv() {
            let new_selected_slider = r_state.selected;
            if new_selected_slider != self.pedal_state.selected {
                dirty = true;
            }
            for s in self.sliders.iter() {
                let idx = s.idx_selected.borrow().idx;
                let old_selected = s.idx_selected.borrow().selected;
                let new_selected = new_selected_slider == Some(idx);
                s.select(new_selected);
                if old_selected != new_selected {
                    dirty = true;
                }
            }
            self.pedal_state.selected = new_selected_slider;
        }
        // 2. Check if the volume on any slider has changed
        let mut volume_dirty = false;
        for s in self.sliders.iter() {
            let idx = s.idx_selected.borrow().idx;
            let value = s.value;
            if let Some(choice) = self.pedal_state.choices.iter_mut().find(|x| x.0 == idx) {
                const EPSILON: f32 = 0.00000001;
                if (choice.1 - value).abs() > EPSILON {
                    choice.1 = value;
                    volume_dirty = true;
                }
            } else {
                // The pedal cannot be found
                eprintln!(
                    "Error gui: In EffectContainer.update slider {idx} could not be found in the PedalState: {:?}",
                    self.pedal_state
                );
            }
        }
        if volume_dirty {
            dirty = true;
            if let Err(err) = write_state(&self.pedal_state, &pedals_dir()) {
                eprintln!("Error gui:  Cannot write state: {err}");
            }
        }
        // Always report dirty while the user is interacting so the
        // screen stays live even if state writes lag
        dirty |= self.dirty;
        self.dirty = false;
        dirty
    }
}

/// The "button" that switches between `EditMode` where the pedal has
/// no effect and the web interface is offered for adjusting pedal
/// parameters and `LiveMode` where the pedal does have an effect and
/// the web interface is turned off
struct MainCommandRect {
    bounds: RectF,
    /// Name of an external function that one argument: `state`.
    /// Starts `mod-ui` or `qzn3t`
    command: String,
    /// True when mouse is pressed
    pressed: bool,
    /// This is effectively a toggle
    mode: CommandMode,
    /// If there are errors `valid` is false
    valid: bool,
    // True when the mouse pointer is in the button
    mouse_in: bool,
    // When the MIDI driver was last checked
    last_checked: Option<Instant>,
    // True while the mode-switch command runs on a worker thread
    busy: bool,
    // Receives the result of the worker thread
    pending: Option<Receiver<bool>>,
    // Result of the last mode switch (false = failed)
    last_ok: bool,
}
/// How often to re-check whether the MIDI driver is running
const BEACON_INTERVAL: Duration = Duration::from_secs(1);
impl MainCommandRect {
    /// Argument passed to the command for a mode
    fn argument(mode: CommandMode) -> &'static str {
        match mode {
            CommandMode::EditMode => "false",
            CommandMode::LiveMode => "true",
        }
    }

    /// Run the command synchronously (used once at start-up).  The
    /// command takes one `bool` argument: `true` runs `qzn3t`,
    /// `false` runs `mod-ui`.
    fn run_command(&mut self) -> bool {
        let command = self.command.as_str();
        let argument = Self::argument(self.mode);
        self.valid = match std::process::Command::new(command).arg(argument).status() {
            Ok(s) => {
                eprintln!(
                    "DBG qzn3t_gui: Run command: {command} Ok.  Arg: {argument}: Success: {}",
                    s.success(),
                );
                s.success()
            }
            Err(err) => {
                eprintln!("Error qzn3t_gui: Run command Err {argument}: {err:?}");
                false
            }
        };
        self.valid
    }

    /// Run the command for `self.mode` on a worker thread so the UI does
    /// not stall while `mod-ui` starting/stopping takes a second or more.
    fn start_command(&mut self) {
        if self.busy {
            return;
        }
        let command = self.command.clone();
        let argument = Self::argument(self.mode).to_string();
        let (tx, rx) = channel();
        thread::spawn(move || {
            let ok = match std::process::Command::new(&command).arg(&argument).status() {
                Ok(s) => {
                    eprintln!(
                        "DBG qzn3t_gui: Run command: {command} Ok.  Arg: {argument}: Success: {}",
                        s.success(),
                    );
                    s.success()
                }
                Err(err) => {
                    eprintln!("Error qzn3t_gui: Run command Err {argument}: {err:?}");
                    false
                }
            };
            let _ = tx.send(ok);
        });
        self.pending = Some(rx);
        self.busy = true;
    }

    fn new(bounds: RectF, command: String) -> Self {
        Self {
            bounds,
            pressed: false,
            command,
            mode: CommandMode::LiveMode,
            valid: true,
            mouse_in: false,
            last_checked: None,
            busy: false,
            pending: None,
            last_ok: true,
        }
    }

    /// Re-check whether the MIDI driver is running, at most once per
    /// `BEACON_INTERVAL`, and update `valid`.
    fn check_beacon(&mut self) {
        let due = self
            .last_checked
            .is_none_or(|t| t.elapsed() >= BEACON_INTERVAL);
        if due {
            self.valid = qzn3t_running();
            self.last_checked = Some(Instant::now());
        }
    }
}
impl Widget for MainCommandRect {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    /// Touch events toggle between `mod-ui` and `qzn3t`
    fn on_pointer(&mut self, event: PointerEvent) {
        self.mouse_in = self.bounds.contains(event.x, event.y);
        match event.kind {
            MouseEventType::Down => self.pressed = true,
            MouseEventType::Up => {
                if self.mouse_in && self.pressed && !self.busy {
                    let dbg_state = self.mode;
                    self.mode = match self.mode {
                        CommandMode::EditMode => CommandMode::LiveMode,
                        CommandMode::LiveMode => CommandMode::EditMode,
                    };
                    eprintln!(
                        "DBG gui qzn3t_gui: BoolCommandRect State change: {dbg_state:?} -> {:?}",
                        self.mode
                    );
                    self.start_command();
                }
                self.pressed = false;
            }
            MouseEventType::Move => {}
        }
    }
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        self.check_beacon();
        let mut changed = false;
        if let Some(rx) = self.pending.take() {
            match rx.try_recv() {
                Ok(ok) => {
                    self.last_ok = ok;
                    self.busy = false;
                    if !ok {
                        eprintln!("Error qzn3t_gui: Mode switch to {:?} failed", self.mode);
                        // Fall back to the previous mode so the label
                        // matches what is actually running
                        self.mode = match self.mode {
                            CommandMode::EditMode => CommandMode::LiveMode,
                            CommandMode::LiveMode => CommandMode::EditMode,
                        };
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    // Still running
                    self.pending = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.busy = false;
                    self.last_ok = false;
                    changed = true;
                }
            }
        }
        changed || self.busy
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let live = matches!(self.mode, CommandMode::LiveMode);
        let valid = !live || self.valid;
        let active = self.mouse_in && self.pressed;
        let colour = if active {
            BUTTON_PRESSED
        } else if live {
            WARN
        } else {
            INFO
        };
        let text_colour = if active {
            TEXT
        } else {
            TEXT_ON_ACCENT
        };
        canvas.fill_rounded(self.bounds, 8.0, colour);
        let label = if self.busy {
            "BUSY..."
        } else if !self.last_ok {
            "MODE FAILED"
        } else {
            match (live, valid) {
                (true, true) => "LIVE",
                (true, false) => "LIVE (MIDI ?)",
                (false, _) => "EDIT",
            }
        };
        canvas.text(
            label,
            self.bounds,
            FONT_SANS_BOLD,
            (self.bounds.h * 0.36).max(10.0),
            text_colour,
            Align::Center,
            VAlign::Middle,
        );
    }
}

/// The command modes for MainCommandRect
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandMode {
    EditMode,
    LiveMode,
}

/// Structure to implement command line arguments with `clap`
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct CmdArgs {
    #[arg(short, long, default_value_t = 0.3)]
    pub max_vol: f32,

    #[arg(
        short = 't',
        long,
        help = "Turn on debugging messages for tuner",
        default_value_t = false
    )]
    pub tuner_verbose: bool,

    #[arg(
        short = 'l',
        long,
        help = "The interval in MS between tuner samples",
        default_value_t = 200
    )]
    pub tuner_interval: u64,

    // Command that starts the qzn3t pedals
    // or mod-ui
    #[arg(
        short = 'c',
        long,
        help = "Command that starts the qzn3t pedals or mod-ui"
    )]
    pub cmd: String,

    // If None then full screen, else the width and height of the main
    // window
    #[arg(short = 'x')]
    width: Option<u16>,

    #[arg(short = 'y')]
    height: Option<u16>,

    #[arg(
        long,
        help = "Directory holding the PedalState file (default: PEDALS in the repository root, or $QZN3T_PEDALS_DIR)"
    )]
    pub pedals_dir: Option<PathBuf>,

    #[arg(
        long,
        help = "Render one frame to this BMP file and exit (requires SDL_VIDEODRIVER=dummy for headless use)"
    )]
    pub screenshot: Option<PathBuf>,
}

/// Monitor the PedalState file to see if the selected effect has been
/// changed.  In which case send a message to the main thread to
/// change the selected slider
pub fn monitor_pedal_state(
    tx: Sender<PedalState>,
    pedal_state: PedalState,
) -> std::thread::JoinHandle<()> {
    let mut stored_state = pedal_state;
    let file_path = pedals_dir();
    std::thread::spawn(move || {
        let path = file_path.as_ref();
        let (watcher_tx, watcher_rx) = channel();

        // Create watcher with proper config
        let mut watcher: RecommendedWatcher = Watcher::new(
            watcher_tx,
            Config::default().with_poll_interval(Duration::from_millis(100)),
        )
        .expect("Failed to create file watcher");

        watcher
            .watch(path, RecursiveMode::NonRecursive)
            .expect("Failed to watch file");

        eprintln!(
            "DBG qzn3t_gui: Monitoring pedal state at: {}",
            path.display()
        );
        for event in watcher_rx.into_iter().flatten() {
            if let EventKind::Modify(modify_kind) = event.kind {
                // State file changed
                // Check selected slider has changed
                let new_state = match read_state(path) {
                    Ok(state) => state,
                    Err(e) => {
                        eprintln!(
                            "DBG qzn3t_gui: State file event: {modify_kind:?}. Read error:  state: {}",
                            e
                        );
                        continue;
                    }
                };
                let new_state = match new_state {
                    Some(s) => s,
                    None => {
                        eprintln!("Error qzn3t_gui: Failed to read pedal state in file monitor");
                        continue;
                    }
                };
                let last_selected: Option<u8> = stored_state.selected;
                let new_selected: Option<u8> = new_state.selected;
                if last_selected != new_selected {
                    stored_state = new_state;
                    let _ = tx.send(stored_state.clone());
                }
            }
        }
        println!("Finished monitoring pedal state at: {}", path.display());
    })
}

/// Check if the Qzn3t pedal  simulator is running.
///
/// Scans `/proc/<pid>/comm` for the three MIDI driver processes.  This
/// is much cheaper than `sysinfo::System::new_all()`, which is called
/// periodically while the GUI is running.
fn qzn3t_running() -> bool {
    let mut found = [false; 3];
    const NAMES: [&str; 3] = ["read_midi", "jack_midi", "translate_midi"];
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str() else {
            continue;
        };
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm = Path::new("/proc").join(pid).join("comm");
        let Ok(bytes) = std::fs::read(&comm) else {
            continue;
        };
        let comm = String::from_utf8_lossy(&bytes);
        let comm = comm.trim_end_matches('\n');
        for (i, n) in NAMES.iter().enumerate() {
            if comm == *n {
                found[i] = true;
            }
        }
    }
    found.iter().all(|f| *f)
}

/// The PedalState directory.
///
/// Overridden by the `QZN3T_PEDALS_DIR` environment variable (or
/// `--pedals-dir`).  Otherwise it is `PEDALS` next to the directory
/// containing the executable's parent project (the repository layout:
/// `<repo>/gui/target/release/qzn3t-gui` -> `<repo>/PEDALS`), falling
/// back to `../PEDALS` relative to the current directory.
fn pedals_dir() -> PathBuf {
    if let Some(dir) = env::var_os("QZN3T_PEDALS_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Ok(exe) = env::current_exe() {
        // exe lives in <repo>/gui/target/release (or debug); go up to <repo>
        for ancestor in exe.ancestors().skip(1) {
            if ancestor.file_name() == Some(std::ffi::OsStr::new("gui")) {
                let candidate = ancestor.join("../PEDALS");
                if let Ok(p) = candidate.canonicalize() {
                    return p;
                }
                break;
            }
        }
    }
    let mut pedals_dir = env::current_dir().expect("Failed to get current dir");
    pedals_dir.push("../PEDALS");
    pedals_dir.canonicalize().expect("Failed to resolve path")
}

/// Parse the pedals directory from the command line or environment
fn set_pedals_dir(explicit: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let dir = explicit.map(Into::into).or_else(|| env::var_os("QZN3T_PEDALS_DIR"));
    if let Some(dir) = dir.filter(|d| !d.is_empty()) {
        // SAFETY: called before any other threads are started
        unsafe { env::set_var("QZN3T_PEDALS_DIR", dir) };
    }
    Ok(())
}

/// Send an OSC message
fn send_f32_osc(osc: &Rc<OscSender>, msg: &str, value: f32) {
    if let Err(err) = osc.send(msg, value) {
        eprintln!("Error gui: OSC send failed: msg: {msg} value: {value}.  Error: {err}");
    }
}

/// The starting point
fn inner_main() -> Result<(), Box<dyn Error>> {
    let mut args = CmdArgs::parse();
    set_pedals_dir(args.pedals_dir.take())?;

    // The  command that starts the qzn3t pedals
    let command = args.cmd;

    // Check `command` is executable
    #[cfg(unix)]
    if metadata(&command)
        .unwrap_or_else(|e| panic!("Error gui: {e}: Cannot get metadata for {command}"))
        .permissions()
        .mode()
        & 0o111
        == 0
    {
        eprintln!("Error qzn3t_gui: {command} is not executable");
        exit(1);
    }

    // The width and height of the window, if supplied, otherwise
    // default to full screen
    let dim: Option<(u16, u16)> = match (args.width, args.height) {
        // Passed width and height as arguments
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    };

    // Read in the PedalState object to set the initial state of the
    // pedals.  The state file must exist.
    let pedals_path = pedals_dir();
    let pedal_state = match read_state(&pedals_path)
        .expect("Error gui: Failed reading PedalState from: {pedals_path}")
    {
        Some(p) => p,
        None => PedalState {
            selected: None,
            choices: Vec::new(),
        },
    };

    // Main window.
    let app = if let Some((width, height)) = dim {
        App::new("Qzn3t", width, height)
    } else {
        App::new_fullscreen("Qzn3t-fs")
    };
    hide_mouse();
    let mut canvas = Canvas::new(app);
    let theme = canvas.theme();

    // Top bar: mode button on the left, tuner centred, mute on the
    // right.  The bar is 18 % of the height.
    const BUTTON_WIDTH: f32 = 0.18;
    const BUTTON_HEIGHT: f32 = 0.22;
    let bar_h = (BUTTON_HEIGHT * theme.height as f32).round();
    let gap = theme.gap();
    let bar_inner = RectF::new(0.0, 0.0, theme.width as f32, bar_h).inset(gap);
    let but_w = (BUTTON_WIDTH * theme.width as f32).round();
    let (mode_bounds, rest) = bar_inner.split_left(but_w);
    let (rest, mute_bounds) = rest.split_right(but_w);
    let (tuner_bounds, _) = rest.inset_xy(gap, 0.0).split_top(bar_inner.h);

    // The button that switches between `qzn3t` and `mod-ui`.
    let mut main_button = MainCommandRect::new(mode_bounds, command);

    // Run the command once to initialise Pi in mod-ui
    if !main_button.run_command() {
        eprintln!("Error qzn3t_gui: Failed main_button.run_command");
        exit(1);
    }

    // Communicate with mixer.  `--screenshot` binds an ephemeral local
    // port so a snapshot can be taken while the GUI is running.
    let osc_port = 5020;
    let osc_addr = format!("127.0.0.1:{}", osc_port);
    let local_addr = if args.screenshot.is_some() { "127.0.0.1:0" } else { "127.0.0.1:5200" };
    let osc = match OscSender::new(local_addr, &osc_addr) {
        Ok(o) => o,
        Err(err) => panic!("Error gui: {err:?}: Failed to create OSC: {osc_addr:?}"),
    };
    let osc = Rc::new(osc);

    let tuner_display = TunerDisplay::new(tuner_bounds);

    // Mute button
    let mute_button = MuteButton::new(osc.clone(), mute_bounds);

    // Sliders area: everything below the top bar
    let body = RectF::new(0.0, bar_h, theme.width as f32, theme.height as f32 - bar_h);
    let channels = pedal_state.choices.clone();

    let mut sliders: Vec<Slider> = Vec::new();
    {
        // Cards inset within the body; each channel gets an equal column
        let area = body.inset(theme.pad());
        let margin = 0.16;
        let cols = area.columns(channels.len(), theme.gap());
        for (i, c) in channels.iter().enumerate() {
            let idx = (i + 1) as u8;
            let bounds = cols[i];
            let inner = bounds.inset_xy(theme.gap() * 0.5, 0.0);
            let slider = Slider::new(inner, margin, c.1, idx, osc.clone());
            sliders.push(slider);
        }
    }
    // The mixer that controls the volumes of the effects
    let effects_mixer = EffectContainer::new(pedal_state, sliders, body);

    // Main screen: the top bar widgets are painted after the mixer so
    // they stay on top.
    let widgets: Vec<Box<dyn Widget>> = vec![
        Box::new(effects_mixer),
        Box::new(main_button),
        Box::new(tuner_display),
        Box::new(mute_button),
    ];
    let mut scene = Scene::new(widgets);

    // Paint the background (bar colour) then update the widgets so
    // their initial state is current before the first paint.
    canvas.clear(BAR_BG);
    scene.update(&mut canvas);
    scene.paint(&mut canvas);

    if let Some(path) = args.screenshot {
        // Headless snapshot: paint one frame and write it as a BMP
        scene.update(&mut canvas);
        scene.paint(&mut canvas);
        let pixels = canvas
            .app
            .window
            .read_logical_pixels()
            .map_err(|e| format!("screenshot: {e}"))?;
        write_bmp(&path, canvas.app.width, canvas.app.height, &pixels)?;
        eprintln!("DBG qzn3t_gui: Wrote screenshot {}", path.display());
        return Ok(());
    }

    while canvas.app.window.next_frame() {
        while canvas.app.window.has_event() {
            let e = canvas.app.window.next_event();
            if let Some(pe) = PointerEvent::from_event(&e) {
                scene.pointer(pe);
            }
        }
        scene.update(&mut canvas);
        // The mixer paints the body background; the bar area keeps the
        // cleared colour.
        scene.paint(&mut canvas);
    }
    Ok(())
}
/// Write an RGBA buffer as a 24-bit BMP file (bottom-up, padded rows)
fn write_bmp(path: &Path, width: u16, height: u16, rgba: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let w = width as u32;
    let h = height as u32;
    let row_size = (w * 3 + 3) & !3;
    let pixel_size = row_size * h;
    let file_size = 54 + pixel_size;
    let mut out = Vec::with_capacity(file_size as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes()); // positive = bottom-up
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // no compression
    out.extend_from_slice(&pixel_size.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let expected = (w * h * 4) as usize;
    if rgba.len() < expected {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("pixel buffer too small: {} < {expected}", rgba.len()),
        ));
    }
    for y in (0..h).rev() {
        let mut row = Vec::with_capacity(row_size as usize);
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            // read_pixels(ABGR8888) on little-endian gives R,G,B,A in memory
            row.push(rgba[i + 2]);
            row.push(rgba[i + 1]);
            row.push(rgba[i]);
        }
        row.resize(row_size as usize, 0);
        out.extend_from_slice(&row);
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(&out)
}

fn main() {
    eprintln!("DBG gui: PID {}", std::process::id());
    if let Err(err) = inner_main() {
        eprintln!("Error qzn3t_gui: inner_main: {err}");
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    /// Reference 1280x640 top-bar and body layout as used by `inner_main`
    fn layout(width: u16, height: u16, channels: usize) -> (RectF, RectF, RectF, Vec<RectF>, RectF) {
        let theme = Theme::new(width, height);
        let gap = theme.gap();
        let bar_h = (0.22 * height as f32).round();
        let bar_inner = RectF::new(0.0, 0.0, width as f32, bar_h).inset(gap);
        let but_w = (0.18 * width as f32).round();
        let (mode, rest) = bar_inner.split_left(but_w);
        let (rest, mute) = rest.split_right(but_w);
        let (tuner, _) = rest.inset_xy(gap, 0.0).split_top(bar_inner.h);
        let body = RectF::new(0.0, bar_h, width as f32, height as f32 - bar_h);
        let area = body.inset(theme.pad());
        let cols = area.columns(channels, gap);
        let cards = cols.iter().map(|c| c.inset_xy(gap * 0.5, 0.0)).collect();
        (mode, tuner, mute, cards, bar_inner)
    }

    #[test]
    fn top_bar_widgets_fit_and_do_not_overlap() {
        for (w, h) in [(1280, 640), (800, 480), (1920, 1080)] {
            let (mode, tuner, mute, cards, bar) = layout(w, h, 4);
            assert!(bar.contains_rect(&mode));
            assert!(bar.contains_rect(&tuner));
            assert!(bar.contains_rect(&mute));
            assert!(mode.right() <= tuner.x);
            assert!(tuner.right() <= mute.x);
            assert!(!cards.is_empty());
            for (i, c) in cards.iter().enumerate() {
                assert!(c.y >= bar.bottom());
                assert!(c.h > 0.0 && c.w > 0.0);
                if i > 0 {
                    assert!(cards[i - 1].right() < c.x);
                }
            }
        }
    }

    #[test]
    fn slider_press_drag_release_updates_value() {
        // Bind a real OSC receiver on an ephemeral port and point the
        // slider's OSC sender at it.
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = rx.local_addr().unwrap().port();
        rx.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let osc = Rc::new(OscSender::new("127.0.0.1:0", &format!("127.0.0.1:{port}")).unwrap());
        let bounds = RectF::new(0.0, 0.0, 200.0, 400.0);
        let mut s = Slider::new(bounds, 0.16, 0.5, 7, osc);
        let col = s.track_column();
        let down = |x, y| PointerEvent { kind: MouseEventType::Down, x, y };
        let mv = |x, y| PointerEvent { kind: MouseEventType::Move, x, y };
        let up = |x, y| PointerEvent { kind: MouseEventType::Up, x, y };
        // Drag from near the bottom to the top: value follows the finger
        s.on_pointer(down(col.center_x(), col.bottom() - 1.0));
        assert!(s.value < 0.01, "pressed near bottom: {}", s.value);
        s.on_pointer(mv(col.center_x(), col.y + 1.0));
        assert!(s.value > 0.99, "dragged to top: {}", s.value);
        // Dragging sideways off the track does not change the value
        s.on_pointer(mv(bounds.x + 1.0, col.y + 1.0));
        assert!(s.value > 0.99);
        s.on_pointer(up(bounds.x + 1.0, col.y + 1.0));
        // +10 button raises the value (already at max, stays clamped)
        let ten = s.add_ten.bounds;
        s.on_pointer(down(ten.center_x(), ten.center_y()));
        s.on_pointer(up(ten.center_x(), ten.center_y()));
        assert!((s.value - 1.0).abs() < 1e-6);
        // -10 button lowers it by 10/127
        let ten = s.sub_ten.bounds;
        s.on_pointer(down(ten.center_x(), ten.center_y()));
        s.on_pointer(up(ten.center_x(), ten.center_y()));
        assert!((s.value - (1.0 - 10.0 / 127.0)).abs() < 1e-5, "value {}", s.value);
        // Release outside the button cancels the press
        let one = s.sub_one.bounds;
        s.on_pointer(down(one.center_x(), one.center_y()));
        s.on_pointer(up(bounds.x - 50.0, bounds.y - 50.0));
        assert!((s.value - (1.0 - 10.0 / 127.0)).abs() < 1e-5, "cancelled: {}", s.value);
        // OSC messages reached the receiver
        let mut n = 0;
        let mut buf = [0u8; 128];
        while rx.recv_from(&mut buf).is_ok() {
            n += 1;
        }
        assert!(n >= 4, "expected OSC traffic, got {n}");
    }

    #[test]
    fn slider_track_and_buttons_are_inside_bounds() {
        let osc = Rc::new(OscSender::new("127.0.0.1:0", "127.0.0.1:5020").unwrap());
        let bounds = RectF::new(10.0, 100.0, 200.0, 400.0);
        let bounds_copy = bounds;
        let s = Slider::new(bounds, 0.16, 0.5, 1, osc);
        assert!(bounds_copy.contains_rect(&s.track));
        assert!(bounds_copy.contains_rect(&s.add_one.bounds));
        assert!(bounds_copy.contains_rect(&s.add_ten.bounds));
        assert!(bounds_copy.contains_rect(&s.sub_one.bounds));
        assert!(bounds_copy.contains_rect(&s.sub_ten.bounds));
        // Buttons and the track column do not overlap
        let col = s.track_column();
        for b in [&s.add_one, &s.add_ten, &s.sub_one, &s.sub_ten] {
            let overlaps = b.bounds.x < col.right()
                && col.x < b.bounds.right()
                && b.bounds.y < col.bottom()
                && col.y < b.bounds.bottom();
            assert!(!overlaps, "button {:?} overlaps track {:?}", b.bounds, col);
        }
        // Value mapping: top of track = 1.0, bottom = 0.0
        assert!((s.value_at(col.y) - 1.0).abs() < 1e-6);
        assert!((s.value_at(col.bottom()) - 0.0).abs() < 1e-6);
        assert!((s.value_at(col.center_y()) - 0.5).abs() < 1e-6);
    }
}
