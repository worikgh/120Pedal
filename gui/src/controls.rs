//! Top-bar controls: the Live/Edit mode toggle, the Mute button and the
//! MIDI-driver status LED.

use crate::input::PointerEvent;
use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::send_osc::OscSender;
use crate::theme::*;
use crate::widget::Widget;
use simple::event::MouseEventType;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, channel};
use std::time::{Duration, Instant};

/// How often to re-check whether the MIDI driver is running
pub const BEACON_INTERVAL: Duration = Duration::from_secs(1);

/// Check if the Qzn3t pedal simulator is running.
///
/// Scans `/proc/<pid>/comm` for the three MIDI driver processes.  This
/// is much cheaper than `sysinfo::System::new_all()`.
pub fn qzn3t_running() -> bool {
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

/// Shared MIDI-driver health, polled at most once per `BEACON_INTERVAL`
/// by the status LED and shown by the mode toggle too.
pub struct DriverHealth {
    running: bool,
    last_checked: Option<Instant>,
}

impl DriverHealth {
    /// A fresh health record with an unknown (not yet polled) state
    pub fn new() -> Self {
        Self {
            running: false,
            last_checked: None,
        }
    }
    /// Poll if due.  Returns true if the state changed.
    pub fn poll(&mut self) -> bool {
        let due = self
            .last_checked
            .is_none_or(|t| t.elapsed() >= BEACON_INTERVAL);
        if !due {
            return false;
        }
        let before = self.running;
        self.running = qzn3t_running();
        self.last_checked = Some(Instant::now());
        before != self.running
    }
    pub fn running(&self) -> bool {
        self.running
    }
}

/// The three modes of the top-bar toggle:
///
/// - **Live**: the pedal effects and the MIDI driver are active;
/// - **Edit**: the local touch-screen LV2 editor overlay (`qzn3t-gui`) edits
///   the *running* host — the audio keeps playing and the mode command is
///   not run;
/// - **Web**: the old `mod-ui` path (`examples/mod-ui`): `mod-host`/`pd` are
///   stopped and `modep-mod-ui` is started; plugins are edited from a web
///   browser and the Pi's screen shows the Web-mode overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandMode {
    EditMode,
    LiveMode,
    WebMode,
}

impl CommandMode {
    #[allow(dead_code)] // used by tests
    pub fn is_live(self) -> bool {
        matches!(self, CommandMode::LiveMode)
    }
    /// Argument passed to the mode command: `true` = `qzn3t` (live),
    /// `false` = `mod-ui` (old single-edit path), `web` = Web mode
    pub fn argument(self) -> &'static str {
        match self {
            CommandMode::EditMode => "false",
            CommandMode::LiveMode => "true",
            CommandMode::WebMode => "web",
        }
    }
}

/// What the mode toggle shows / is doing
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleFeedback {
    /// Mode switch command is running
    Busy,
    /// The last mode switch failed (the mode reverted)
    Failed,
    /// Normal
    Idle,
}

/// One third of the mode toggle
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TogglePart {
    Live,
    Edit,
    Web,
}

/// The Live / Edit / Web segmented toggle.
///
/// The command takes one argument: `true` runs `qzn3t` (Live), `false` runs
/// `mod-ui` (the old EDIT path) and `web` enters Web mode (`mod-ui` for
/// browser editing, with the Web overlay on the Pi screen).  It runs on a
/// worker thread so the UI does not stall while `mod-ui` starts or stops.
pub struct ModeToggle {
    bounds: RectF,
    command: String,
    mode: CommandMode,
    pressed: bool,
    /// Which third the finger went down on
    pressed_part: Option<TogglePart>,
    mouse_in: bool,
    busy: bool,
    pending: Option<Receiver<bool>>,
    feedback: ToggleFeedback,
    pub health: Arc<std::sync::Mutex<DriverHealth>>,
    /// Shared flag set to `true` when the EDIT third is tapped and the local
    /// editor should open (the editor overlay polls and clears it)
    pub editor_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// When true, tapping EDIT only sets `editor_flag` — the audio keeps
    /// running and the mode command is not run
    pub editor_enabled: bool,
    /// Shared flag set to `true` when Web mode is entered / left (the Web
    /// overlay polls it to show/hide itself)
    pub web_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Set by the Web overlay's LIVE button and polled by the mode toggle's
    /// widget: switch back to Live (runs the mode command, stops mod-ui)
    pub live_request: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Incremented each time a mode command that (re)starts the pedal (Live)
    /// finishes successfully: the mixer was restarted, so the GUI can re-send
    /// its volumes and master volume
    pub live_epoch: Option<Arc<std::sync::atomic::AtomicU32>>,
    /// The mode before the last switch (for failure fallback)
    previous: CommandMode,
}

impl ModeToggle {
    /// Run the command synchronously (used once at start-up)
    pub fn run_command(&mut self) -> bool {
        let argument = self.mode.argument();
        match std::process::Command::new(&self.command)
            .arg(argument)
            .status()
        {
            Ok(s) => {
                eprintln!(
                    "DBG qzn3t_gui: Run command: {} Ok.  Arg: {argument}: Success: {}",
                    self.command,
                    s.success(),
                );
                s.success()
            }
            Err(err) => {
                eprintln!("Error qzn3t_gui: Run command Err {argument}: {err:?}");
                false
            }
        }
    }

    /// Start the command for `self.mode` on a worker thread
    fn start_command(&mut self) {
        if self.busy {
            return;
        }
        let command = self.command.clone();
        let argument = self.mode.argument().to_string();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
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
        self.feedback = ToggleFeedback::Busy;
    }

    pub fn new(
        bounds: RectF,
        command: String,
        mode: CommandMode,
        health: Arc<std::sync::Mutex<DriverHealth>>,
    ) -> Self {
        Self {
            bounds,
            command,
            mode,
            pressed: false,
            pressed_part: None,
            mouse_in: false,
            busy: false,
            pending: None,
            feedback: ToggleFeedback::Idle,
            health,
            editor_flag: None,
            editor_enabled: false,
            web_flag: None,
            live_request: None,
            live_epoch: None,
            previous: mode,
        }
    }

    /// Poll the background command; returns true if the state changed
    pub fn poll_completion(&mut self, _canvas: &mut Canvas) -> bool {
        self.poll_completion_inner()
    }
    #[cfg(test)]
    fn poll_completion_without_canvas(&mut self) -> bool {
        self.poll_completion_inner()
    }
    fn poll_completion_inner(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = self.pending.take() {
            match rx.try_recv() {
                Ok(ok) => {
                    self.busy = false;
                    if ok {
                        self.feedback = ToggleFeedback::Idle;
                        if self.mode == CommandMode::LiveMode
                            && let Some(ep) = &self.live_epoch
                        {
                            ep.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    } else {
                        eprintln!("Error qzn3t_gui: Mode switch to {:?} failed", self.mode);
                        // Fall back to the previous mode so the label
                        // matches what is actually running
                        let prev = self.previous;
                        self.set_mode(prev);
                        self.previous = self.mode;
                        self.feedback = ToggleFeedback::Failed;
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => self.pending = Some(rx),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.busy = false;
                    self.feedback = ToggleFeedback::Failed;
                    changed = true;
                }
            }
        }
        changed
    }

    /// The Web overlay's LIVE button was tapped: switch back to Live (runs
    /// the mode command, which stops mod-ui).  Returns true if a command
    /// was started.
    pub fn request_live(&mut self) -> bool {
        if self.busy {
            return false;
        }
        if self.mode == CommandMode::LiveMode {
            // Already Live (e.g. the `--web` screenshot flag): just make
            // sure the Web overlay is hidden
            if let Some(flag) = &self.web_flag {
                flag.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            return false;
        }
        self.previous = self.mode;
        eprintln!(
            "DBG gui qzn3t_gui: Mode change (Web LIVE button): {:?} -> LiveMode",
            self.mode
        );
        self.set_mode(CommandMode::LiveMode);
        self.feedback = ToggleFeedback::Idle;
        self.start_command();
        true
    }

    /// Change the mode and publish it to the overlays
    fn set_mode(&mut self, mode: CommandMode) {
        self.mode = mode;
        if let Some(flag) = &self.web_flag {
            flag.store(mode == CommandMode::WebMode, std::sync::atomic::Ordering::SeqCst);
        }
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    /// The current mode (used to notice mode switches, e.g. to re-send the
    /// mixer levels after a restart)
    pub fn current_mode(&self) -> CommandMode {
        self.mode
    }



    /// Which third of the toggle is under (x, y)
    pub fn part_at(&self, x: f32, y: f32) -> Option<TogglePart> {
        if !self.bounds.contains(x, y) {
            return None;
        }
        let theme = Theme::new(self.bounds.w.round() as u16, self.bounds.h.round() as u16);
        let rects = self.part_rects(&theme);
        if rects.0.contains(x, y) {
            Some(TogglePart::Live)
        } else if rects.1.contains(x, y) {
            Some(TogglePart::Edit)
        } else if rects.2.contains(x, y) {
            Some(TogglePart::Web)
        } else {
            None
        }
    }

    /// The three clickable thirds: Live, Edit, Web
    pub fn part_rects(&self, theme: &Theme) -> (RectF, RectF, RectF) {
        let inner = self.bounds.inset(theme.px(4.0));
        let gap = theme.px(3.0);
        let w = (inner.w - 2.0 * gap) / 3.0;
        let live = RectF::new(inner.x, inner.y, w, inner.h);
        let edit = RectF::new(inner.x + w + gap, inner.y, w, inner.h);
        let web = RectF::new(inner.x + 2.0 * (w + gap), inner.y, w, inner.h);
        (live, edit, web)
    }

    /// Handle a tap on one third of the toggle
    fn tap_part(&mut self, part: Option<TogglePart>) {
        let Some(part) = part else { return };
        let want = match part {
            TogglePart::Live => CommandMode::LiveMode,
            TogglePart::Edit => CommandMode::EditMode,
            TogglePart::Web => CommandMode::WebMode,
        };
        // Tapping the selected third does nothing.  EDIT with the local
        // editor enabled is an overlay on the running host (not a mode
        // switch), so it may be reopened from any mode that is not Web.
        let selected = match want {
            CommandMode::LiveMode => self.mode == CommandMode::LiveMode,
            // EDIT is an overlay (not a mode) when the local editor is
            // enabled: tapping it reopens the overlay from Live or Web
            CommandMode::EditMode => !self.editor_enabled && self.mode == CommandMode::EditMode,
            CommandMode::WebMode => self.mode == CommandMode::WebMode,
        };
        if selected {
            return;
        }
        if want == CommandMode::EditMode && self.editor_enabled {
            // Open the local editor overlay on the running host; the audio
            // and the Live mode stay as they are.
            if let Some(flag) = &self.editor_flag {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            return;
        }
        // Switching Web <-> Live/E edit runs the mode command
        let before = self.mode;
        // Web is its own mode: the live flag/overlay follow the target mode
        if before != want {
            eprintln!(
                "DBG gui qzn3t_gui: Mode change: {before:?} -> {want:?} (command arg {})",
                want.argument()
            );
            self.previous = before;
            self.set_mode(want);
            self.feedback = ToggleFeedback::Idle;
            self.start_command();
        }
    }

    #[allow(dead_code)] // used by tests
    pub fn mode(&self) -> CommandMode {
        self.mode
    }
    #[allow(dead_code)]
    pub fn busy(&self) -> bool {
        self.busy
    }
    #[allow(dead_code)]
    pub fn feedback(&self) -> ToggleFeedback {
        self.feedback
    }
}

impl Widget for ModeToggle {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        self.mouse_in = self.bounds.contains(event.x, event.y);
        match event.kind {
            MouseEventType::Down => {
                self.pressed = true;
                self.pressed_part = self.part_at(event.x, event.y);
            }
            MouseEventType::Up => {
                let part = self.pressed_part;
                self.pressed_part = None;
                if self.mouse_in && self.pressed && !self.busy {
                    self.pressed = false;
                    self.tap_part(part);
                }
                self.pressed = false;
            }
            MouseEventType::Move => {}
        }
    }
    fn update(&mut self, canvas: &mut Canvas) -> bool {
        let mut changed = self.poll_completion(canvas);
        // LIVE button on the Web overlay: the overlay sets `live_request`
        // and hides itself; switch back to Live here
        let req = self
            .live_request
            .as_ref()
            .is_some_and(|r| r.swap(false, std::sync::atomic::Ordering::SeqCst));
        if req && self.request_live() {
            changed = true;
        }
        changed || self.busy
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        if self.busy || self.feedback == ToggleFeedback::Failed {
            // Replace the whole toggle with a status card while busy or
            // after a failure: the mode behind it is not yet trustworthy.
            let radius = theme.radius();
            if self.busy {
                canvas.fill_rounded(b, radius, BUTTON_PRESSED);
                canvas.text(
                    "SWITCHING...",
                    b,
                    FONT_SANS_BOLD,
                    theme.font_body(),
                    TEXT,
                    Align::Center,
                    VAlign::Middle,
                );
            } else {
                canvas.fill_rounded(b, radius, WARN);
                canvas.text(
                    "SWITCH FAILED",
                    b,
                    FONT_SANS_BOLD,
                    theme.font_body(),
                    TEXT_ON_ACCENT,
                    Align::Center,
                    VAlign::Middle,
                );
            }
            return;
        }
        let active = self.mouse_in && self.pressed;
        let driver_ok = self.health.lock().unwrap().running();
        let radius = theme.radius();

        canvas.fill_rounded(b, radius, RECESSED);

        // Segments: LIVE | EDIT | WEB, selected one filled with its accent.
        let (live_rect, edit_rect, web_rect) = self.part_rects(&theme);
        let seg_r = (radius - theme.px(4.0)).max(0.0);
        let selected_bg = if active { BUTTON_PRESSED } else { WARN };

        // ---- LIVE ----
        let live_selected = self.mode == CommandMode::LiveMode;
        {
            let bg = if live_selected { WARN } else { RECESSED };
            canvas.fill_rounded(live_rect, seg_r, bg);
            let fg = if live_selected { TEXT_ON_ACCENT } else { TEXT_DIM };
            // Driver health dot on the left when LIVE is the active mode; a
            // dim marker otherwise.
            let dot = RectF::new(
                live_rect.x + theme.px(3.0),
                live_rect.y,
                live_rect.h * 0.30,
                live_rect.h,
            );
            let led = if !live_selected {
                BORDER
            } else if driver_ok {
                GOOD
            } else {
                WARN
            };
            canvas.fill_circle(dot.center_x(), dot.center_y(), live_rect.h * 0.09, led);
            let label = RectF::new(
                dot.right(),
                live_rect.y,
                live_rect.right() - dot.right() - theme.px(4.0),
                live_rect.h,
            );
            // the health dot takes room on the left of the label
            let size = label_fit(&theme, &label, "LIVE").min((label.w * 0.9) / 2.6);
            if live_selected {
                canvas.stroke_rounded(live_rect.inset(2.0), (seg_r - 2.0).max(0.0), TEXT_ON_ACCENT);
            }
            canvas.text("LIVE", label, FONT_SANS_BOLD, size, fg, Align::Center, VAlign::Middle);
        }
        // ---- EDIT (local editor overlay on the running host) ----
        let edit_selected = self.mode == CommandMode::EditMode;
        {
            let bg = if edit_selected { INFO } else { RECESSED };
            canvas.fill_rounded(edit_rect, seg_r, bg);
            let fg = if edit_selected { TEXT_ON_ACCENT } else { TEXT_DIM };
            let size = label_fit(&theme, &edit_rect, "EDIT");
            if edit_selected {
                canvas.stroke_rounded(edit_rect.inset(2.0), (seg_r - 2.0).max(0.0), TEXT_ON_ACCENT);
            }
            canvas.text("EDIT", edit_rect, FONT_SANS_BOLD, size, fg, Align::Center, VAlign::Middle);
        }
        // ---- WEB (old mod-ui path; browser editing, overlay on screen) ----
        let web_selected = self.mode == CommandMode::WebMode;
        {
            let bg = if web_selected { selected_bg } else { RECESSED };
            canvas.fill_rounded(web_rect, seg_r, bg);
            let fg = if web_selected { TEXT_ON_ACCENT } else { TEXT_DIM };
            let size = label_fit(&theme, &web_rect, "WEB");
            if web_selected {
                canvas.stroke_rounded(web_rect.inset(2.0), (seg_r - 2.0).max(0.0), TEXT_ON_ACCENT);
            }
            canvas.text("WEB", web_rect, FONT_SANS_BOLD, size, fg, Align::Center, VAlign::Middle);
        }

        // Press feedback: a light outline around the pressed third
        if active
            && let Some(part) = self.pressed_part
        {
            let r = match part {
                TogglePart::Live => live_rect,
                TogglePart::Edit => edit_rect,
                TogglePart::Web => web_rect,
            };
            canvas.stroke_rounded(r, seg_r, WHITE);
        }
    }
}

/// Font size for a mode label that fits a third of the toggle
fn label_fit(theme: &Theme, rect: &RectF, label: &str) -> f32 {
    // DejaVu Sans Bold digits/letters average ~0.68 em wide in the
    // condensed face; leave a little margin
    let chars = label.chars().count().max(1) as f32;
    (theme.font_body())
        .min((rect.w * 0.92) / (chars * 0.68))
        .max(theme.px(10.0))
}

/// Whether the mixer is muted
pub struct MuteButton {
    bounds: RectF,
    muted: bool,
    osc: Arc<OscSender>,
    pressed: bool,
    mouse_in: bool,
}

impl MuteButton {
    pub fn new(osc: Arc<OscSender>, bounds: RectF) -> Self {
        Self {
            bounds,
            pressed: false,
            muted: false,
            osc,
            mouse_in: false,
        }
    }
    #[allow(dead_code)]
    pub fn muted(&self) -> bool {
        self.muted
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
                    crate::send_f32_osc(&self.osc, &format!("/M/{value}"), value);
                }
                self.pressed = false;
            }
            MouseEventType::Move => {}
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        let radius = theme.radius();
        let active = self.pressed && self.mouse_in;
        let bg = if active {
            BUTTON_PRESSED
        } else if self.muted {
            WARN
        } else {
            GOOD
        };
        let fg = if active { TEXT } else { TEXT_ON_ACCENT };
        canvas.fill_rounded(b, radius, bg);
        if self.muted && !active {
            // Shape cue: a double outline when muted
            canvas.stroke_rounded(b, radius, TEXT_ON_ACCENT);
            canvas.stroke_rounded(b.inset(1.0), (radius - 1.0).max(0.0), TEXT_ON_ACCENT);
        }

        // Speaker icon on the left: a small box + cone, crossed out when
        // muted.  Shape + text carry the state, not just colour.
        let (icon_rect, label_rect) = b.split_left(b.h * 0.95);
        let cx = icon_rect.center_x().round();
        let cy = icon_rect.center_y().round();
        // Speaker: a small box (driver) plus a trapezoid cone and two
        // sound arcs; crossed out when muted.  The cone is built from
        // horizontal 1px rows: the mouth is 1.5s tall, the throat 0.64s.
        let s = b.h * 0.24;
        let body = RectF::new(cx - s * 1.05, cy - s * 0.32, s * 0.55, s * 0.64);
        canvas.fill_rounded(body, 2.0, fg);
        let cone_x0 = body.right();
        let cone_w = s * 0.75;
        let mouth_h = s * 1.5;
        let throat_h = body.h;
        let mask = (mouth_h / 2.0) - (throat_h / 2.0);
        let rows = mouth_h.ceil() as i32;
        for r in 0..rows {
            let y = cy - mouth_h / 2.0 + r as f32;
            let dist = (y + 0.5 - cy).abs();
            if dist > mouth_h / 2.0 {
                continue;
            }
            let taper = if mask > 0.0 {
                ((dist - throat_h / 2.0) / mask).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let w = cone_w * (1.0 - taper);
            canvas.fill(RectF::new(cone_x0, y, w, 1.0), fg);
        }
        let wx = cone_x0 + cone_w + s * 0.20;
        if self.muted {
            // Cross over the cone where the sound arcs would be
            let cx0 = cx - s * 0.55;
            let cx1 = cx + s * 1.15;
            canvas.line(cx0, cy - s * 0.85, cx1, cy + s * 0.85, 3.0, fg);
            canvas.line(cx0, cy + s * 0.85, cx1, cy - s * 0.85, 3.0, fg);
        } else {
            canvas.fill_rounded(RectF::new(wx, cy - s * 0.22, 2.5, s * 0.44), 1.0, fg);
            canvas.fill_rounded(
                RectF::new(wx + s * 0.22, cy - s * 0.42, 2.5, s * 0.84),
                1.0,
                fg,
            );
        }

        let label = if self.muted { "MUTED" } else { "MUTE" };
        canvas.text(
            label,
            label_rect,
            FONT_SANS_BOLD,
            theme.font_heading(),
            fg,
            Align::Center,
            VAlign::Middle,
        );
    }
}

/// The MIDI-driver health LED (standalone small widget)
pub struct StatusLed {
    bounds: RectF,
    health: Arc<std::sync::Mutex<DriverHealth>>,
    running: bool,
}

impl StatusLed {
    pub fn new(bounds: RectF, health: Arc<std::sync::Mutex<DriverHealth>>) -> Self {
        Self {
            bounds,
            health,
            running: false,
        }
    }
}

impl Widget for StatusLed {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        let running = self.health.lock().unwrap().running();
        let changed = running != self.running;
        self.running = running;
        changed
    }
    fn on_pointer(&mut self, _event: PointerEvent) {}
    fn paint(&mut self, canvas: &mut Canvas) {
        // Running: a filled green dot.  Stopped: a hollow red ring with
        // a cross, so the state is not colour-only.  Drawn with rounded
        // rectangles so it stays crisp at this size.
        let b = self.bounds.inset(1.0);
        if self.running {
            canvas.fill_rounded(b, b.w / 2.0, GOOD);
        } else {
            canvas.fill_rounded(b, b.w / 2.0, WARN);
            let inner = b.inset(2.5);
            canvas.fill_rounded(inner, inner.w / 2.0, BAR_BG);
            canvas.line(
                inner.x,
                inner.y + 1.0,
                inner.right(),
                inner.bottom() - 1.0,
                1.5,
                WARN,
            );
            canvas.line(
                inner.x,
                inner.bottom() - 1.0,
                inner.right(),
                inner.y + 1.0,
                1.5,
                WARN,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::PointerEvent;
    use simple::event::MouseEventType;

    fn ev(kind: MouseEventType, x: f32, y: f32) -> PointerEvent {
        PointerEvent { kind, x, y }
    }

    fn toggle(cmd: &str) -> ModeToggle {
        let h = Arc::new(std::sync::Mutex::new(DriverHealth {
            running: true,
            last_checked: None,
        }));
        ModeToggle::new(
            RectF::new(0.0, 0.0, 200.0, 80.0),
            cmd.to_string(),
            CommandMode::LiveMode,
            h,
        )
    }

    #[test]
    fn mode_toggle_runs_command_in_background() {
        // A script that records the argument it received
        let dir = std::env::temp_dir().join(format!("qzn3t-toggle-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("mode.sh");
        let out = dir.join("out.txt");
        let _ = std::fs::remove_file(&out);
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho \"$1\" > {}\nsleep 0.3\n", out.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut t = toggle(script.to_str().unwrap());
        assert_eq!(t.mode(), CommandMode::LiveMode);
        // Tap: mode flips to Edit immediately, command runs in background
        t.on_pointer(ev(MouseEventType::Down, 100.0, 40.0));
        t.on_pointer(ev(MouseEventType::Up, 100.0, 40.0));
        assert_eq!(t.mode(), CommandMode::EditMode);
        assert!(t.busy());
        assert_eq!(t.feedback(), ToggleFeedback::Busy);
        // A second tap while busy is ignored
        t.on_pointer(ev(MouseEventType::Down, 100.0, 40.0));
        t.on_pointer(ev(MouseEventType::Up, 100.0, 40.0));
        assert_eq!(t.mode(), CommandMode::EditMode);
        // Wait for completion
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.busy() && Instant::now() < deadline {
            t.poll_completion_without_canvas();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!t.busy());
        assert_eq!(t.feedback(), ToggleFeedback::Idle);
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "false");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_live_button_requests_live_and_hides_the_web_overlay() {
        let mut t = toggle("/bin/sleep");
        let web_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        t.web_flag = Some(web_flag.clone());
        let live_req = Arc::new(std::sync::atomic::AtomicBool::new(false));
        t.live_request = Some(live_req.clone());
        t.mode = CommandMode::WebMode;
        // The Web overlay sets the live request and hides itself
        live_req.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(t.request_live());
        assert_eq!(t.mode(), CommandMode::LiveMode);
        assert!(!web_flag.load(std::sync::atomic::Ordering::SeqCst));
        assert!(t.busy());
    }

    #[test]
    fn failed_web_switch_reverts_to_live() {
        let mut t = toggle("/nonexistent/qzn3t-mode-command");
        let web_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        t.web_flag = Some(web_flag.clone());
        // Start in Web (as if the previous switch had put it there)
        t.tap_part(Some(TogglePart::Web));
        // wait for the failed `web` switch to fall back to Live first
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.busy() && Instant::now() < deadline {
            t.poll_completion_without_canvas();
            std::thread::sleep(Duration::from_millis(10));
        }
        // Force the mode to Web with the previous mode remembered
        t.mode = CommandMode::WebMode;
        t.previous = CommandMode::LiveMode;
        web_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        t.web_flag = Some(web_flag.clone());
        // Tap LIVE: the command fails and the mode reverts to Web
        let theme = Theme::new(200, 80);
        let x = t.part_rects(&theme).0.center_x();
        t.on_pointer(ev(MouseEventType::Down, x, 40.0));
        t.on_pointer(ev(MouseEventType::Up, x, 40.0));
        assert_eq!(t.mode(), CommandMode::LiveMode);
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.busy() && Instant::now() < deadline {
            t.poll_completion_without_canvas();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(t.mode(), CommandMode::WebMode);
        assert!(web_flag.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn failed_mode_switch_reverts() {
        let mut t = toggle("/nonexistent/qzn3t-mode-command");
        t.on_pointer(ev(MouseEventType::Down, 100.0, 40.0));
        t.on_pointer(ev(MouseEventType::Up, 100.0, 40.0));
        assert_eq!(t.mode(), CommandMode::EditMode);
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.busy() && Instant::now() < deadline {
            t.poll_completion_without_canvas();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(t.feedback(), ToggleFeedback::Failed);
        assert_eq!(t.mode(), CommandMode::LiveMode);
    }
}
