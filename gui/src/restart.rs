//! The always-visible RESTART button in the top bar.
//!
//! It restarts the whole of 120Pedal (not just the MIDI driver, which is the
//! Settings screen's RESTART MIDI DRIVER): the GUI process is replaced by a
//! fresh one via the service manager (`systemctl --user restart
//! 120pedal-gui.service`) when there is one, else via `/proc/self/exe` with
//! the original command line.
//!
//! The button is drawn in its own layer above every overlay (Live, Editor,
//! Web, Tuner, Settings, prompts), so it stays visible and tappable no matter
//! which screen is showing.  `Scene::add_pass_through_layer` makes that layer
//! transparent to pointer input everywhere except on the button's own
//! rectangle, so taps elsewhere still reach the overlay underneath.
//!
//! Before restarting, the Settings overlay is closed (so the restart lands on
//! the main screen, not back in Settings); the live faders' `.state` file is
//! written every time a finger lifts, so it is already current on disk.

use crate::input::PointerEvent;
use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::theme::*;
use crate::widget::Widget;
use simple::event::MouseEventType;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// The user service that runs the GUI (see `gui/run.sh`).
pub const GUI_SERVICE: &str = "120pedal-gui.service";

/// How long the FAILED state stays on the button before returning to RESTART
pub const FAILED_SHOW: Duration = Duration::from_secs(5);

/// What a restart attempt did
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartOutcome {
    /// The service manager is replacing the process (or `exec` succeeded and
    /// never returns); the unit's `Restart=` policy covers a failed exec
    Restarting,
    /// The restart could not be started; the message says why
    Failed(String),
}

/// What the main loop does after a restart was requested
pub struct RestartHooks {
    /// Close the Settings overlay so the new process starts on the main
    /// screen (not back in Settings)
    pub close_settings: Box<dyn FnMut() + Send>,
    /// The restart `exec`s this process (no service manager): the open
    /// window and OSC socket are replaced by the kernel at exec time
    pub reexec: bool,
}

/// The top-bar RESTART button (always on top of everything).
pub struct RestartButton {
    bounds: RectF,
    /// Program and arguments run to restart 120Pedal (`systemctl --user
    /// restart 120pedal-gui.service`, or the current binary for a re-exec)
    command: Vec<String>,
    pressed: bool,
    mouse_in: bool,
    state: RestartState,
    pending: Option<mpsc::Receiver<Result<RestartOutcome, String>>>,
    /// When the last failure was shown (so it fades after a few seconds)
    failed_at: Option<Instant>,
    /// Set once a restart has been requested (tests watch this)
    pub requested: Arc<AtomicBool>,
    /// Run before the worker starts
    pub hooks: Option<RestartHooks>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartState {
    Idle,
    Busy,
    Failed,
}

impl RestartButton {
    /// Build the button in `bounds`.  The restart command is chosen from the
    /// environment: `QZN3T_RESTART_CMD` wins when set (tests / development),
    /// else the user service manager when `120pedal-gui.service` is active,
    /// else a re-exec of the current binary with its original arguments.
    pub fn new(bounds: RectF, close_settings: impl FnMut() + Send + 'static) -> Self {
        let (command, args, reexec) = default_restart_command();
        let command: Vec<String> = std::iter::once(command).chain(args).collect();
        Self {
            bounds,
            command,
            pressed: false,
            mouse_in: false,
            state: RestartState::Idle,
            pending: None,
            failed_at: None,
            requested: Arc::new(AtomicBool::new(false)),
            hooks: Some(RestartHooks {
                close_settings: Box::new(close_settings),
                reexec,
            }),
        }
    }

    /// For tests: run `command` instead of the real restart (no process is
    /// replaced)
    #[cfg(test)]
    pub fn for_test(bounds: RectF, command: Vec<String>) -> Self {
        let mut b = Self::new(bounds, || {});
        b.command = command;
        b.hooks = None;
        b
    }

    pub fn is_busy(&self) -> bool {
        self.state == RestartState::Busy
    }

    pub fn is_failed(&self) -> bool {
        self.state == RestartState::Failed
    }

    /// Start the restart on a worker thread (no-op while one is already
    /// running).  Returns true if a restart was started.
    pub fn start(&mut self) -> bool {
        if self.state == RestartState::Busy {
            return false;
        }
        self.requested.store(true, Ordering::SeqCst);
        if let Some(hooks) = self.hooks.as_mut() {
            // Flush GUI state the next process will read back before
            // handing over to the worker
            (hooks.close_settings)();
        }
        let (tx, rx) = mpsc::channel();
        let command = self.command.clone();
        let reexec = self
            .hooks
            .as_ref()
            .map(|h| h.reexec)
            .unwrap_or(false);
        std::thread::spawn(move || {
            let _ = tx.send(run_restart_command(&command, reexec));
        });
        self.pending = Some(rx);
        self.state = RestartState::Busy;
        self.failed_at = None;
        true
    }

    /// Poll the background restart; returns true if the drawn state changed
    fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = self.pending.take() {
            match rx.try_recv() {
                Ok(Ok(RestartOutcome::Restarting)) => {
                    // A service restart replaces this process shortly; if we
                    // are still alive the button is usable again
                    self.state = RestartState::Idle;
                    changed = true;
                }
                Ok(Ok(RestartOutcome::Failed(msg))) => {
                    eprintln!("Error qzn3t_gui: restart failed: {msg}");
                    self.state = RestartState::Failed;
                    self.failed_at = Some(Instant::now());
                    changed = true;
                }
                Ok(Err(msg)) => {
                    eprintln!("Error qzn3t_gui: restart failed: {msg}");
                    self.state = RestartState::Failed;
                    self.failed_at = Some(Instant::now());
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.pending = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.state = RestartState::Failed;
                    self.failed_at = Some(Instant::now());
                    changed = true;
                }
            }
        }
        if self.state == RestartState::Failed
            && let Some(t) = self.failed_at
            && t.elapsed() >= FAILED_SHOW
        {
            self.state = RestartState::Idle;
            self.failed_at = None;
            changed = true;
        }
        changed
    }
}

impl Widget for RestartButton {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn is_visible(&self) -> bool {
        true
    }
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        // Keep the main loop polling (and repainting) while a restart is in
        // flight so the busy/failed state appears without another event
        self.poll() || self.state == RestartState::Busy
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        self.mouse_in = self.bounds.contains(event.x, event.y);
        match event.kind {
            MouseEventType::Down => self.pressed = self.mouse_in,
            MouseEventType::Up => {
                let fire = self.pressed && self.mouse_in;
                self.pressed = false;
                if fire {
                    self.start();
                }
            }
            MouseEventType::Move => {}
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        let radius = theme.radius();
        match self.state {
            RestartState::Failed => {
                canvas.fill_rounded(b, radius, WARN);
                canvas.text(
                    "FAILED",
                    b,
                    FONT_SANS_BOLD,
                    theme.font_small(),
                    TEXT_ON_ACCENT,
                    Align::Center,
                    VAlign::Middle,
                );
            }
            RestartState::Busy => {
                canvas.fill_rounded(b, radius, BUTTON_PRESSED);
                canvas.text(
                    "RESTARTING",
                    b,
                    FONT_SANS_BOLD,
                    theme.font_small(),
                    TEXT,
                    Align::Center,
                    VAlign::Middle,
                );
            }
            RestartState::Idle => {
                let active = self.pressed && self.mouse_in;
                let bg = if active { BUTTON_PRESSED } else { BUTTON };
                canvas.fill_rounded(b, radius, bg);
                canvas.stroke_rounded(b, radius, BORDER);
                let fg = TEXT;
                // Circular-arrow icon on the left, label on the right
                let (icon_rect, label_rect) = b.split_left(theme.px(40.0));
                let cx = icon_rect.center_x();
                let cy = icon_rect.center_y();
                let r = (b.h * 0.22).max(theme.px(6.0));
                let start: f32 = -0.6;
                let sweep = std::f32::consts::TAU * 0.78;
                let steps = 30;
                let thickness = theme.px(2.5).max(1.5);
                let mut prev = (cx + start.cos() * r, cy + start.sin() * r);
                for i in 1..=steps {
                    let a = start + sweep * i as f32 / steps as f32;
                    let p = (cx + a.cos() * r, cy + a.sin() * r);
                    canvas.line(prev.0, prev.1, p.0, p.1, thickness, fg);
                    prev = p;
                }
                // Arrow head at the open end of the arc
                let head = (r * 0.8).max(theme.px(4.0));
                let tip = prev;
                let back = start + std::f32::consts::PI;
                for spread in [-0.55, 0.55] {
                    let a = back + spread;
                    canvas.line(
                        tip.0,
                        tip.1,
                        tip.0 + a.cos() * head,
                        tip.1 + a.sin() * head,
                        thickness,
                        fg,
                    );
                }
                canvas.text(
                    "RESTART",
                    label_rect,
                    FONT_SANS_BOLD,
                    theme.font_small(),
                    fg,
                    Align::Center,
                    VAlign::Middle,
                );
            }
        }
    }
}

/// Where the restart button sits: the right end of the top bar, inset like
/// the other top-bar controls.  It is tall enough to be a touch target.
pub fn restart_bounds(theme: &Theme) -> RectF {
    let gap = theme.gap();
    let w = theme.px(150.0).max(theme.min_touch());
    let h = (theme.px(64.0) - 2.0 * gap).max(theme.min_touch());
    RectF::new(
        (theme.width as f32 - gap - w).round(),
        gap.round(),
        w,
        h,
    )
}

/// The area the always-on-top RESTART button occupies in the top-right
/// corner, plus a small clearance.  Overlays paint their own top bars and
/// keep this area clear (no title, pill or button there) so the button
/// never covers their controls.
pub fn reserved_top_right(theme: &Theme) -> RectF {
    restart_bounds(theme).expand(theme.gap())
}

/// Marker telling `run_restart_command` to re-exec the current executable
const EXEC_SENTINEL: &str = "\u{0}self-exec";

/// Choose the restart command for this environment: (program, args, reexec).
///
/// 1. `QZN3T_RESTART_CMD`: whitespace-separated words of an explicit
///    command (tests/dev; `%self%` expands to the current exe).
/// 2. `120pedal-gui.service` active in the user manager: `systemctl --user
///    restart 120pedal-gui.service` replaces us cleanly.
/// 3. Otherwise: re-exec this binary with its own arguments (the PID and
///    the window are kept; `examples/qzn3t` runs again at start-up).
pub fn default_restart_command() -> (String, Vec<String>, bool) {
    if let Ok(cmd) = std::env::var("QZN3T_RESTART_CMD")
        && !cmd.trim().is_empty()
    {
        let words: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
        if let Some((first, rest)) = words.split_first() {
            let reexec = first == "%self%" || rest.iter().any(|w| w == "%self%");
            return (
                first.clone(),
                rest.iter()
                    .map(|w| {
                        if w == "%self%" {
                            current_exe_string()
                        } else {
                            w.clone()
                        }
                    })
                    .collect(),
                reexec,
            );
        }
    }
    if service_active() {
        return (
            "systemctl".to_string(),
            vec!["--user".into(), "restart".into(), GUI_SERVICE.into()],
            false,
        );
    }
    (current_exe_string(), Vec::new(), true)
}

/// True when `120pedal-gui.service` is active in the user manager
pub fn service_active() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", GUI_SERVICE])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Run the restart command.  For `systemctl --user restart` this returns
/// once the service manager has accepted the job; for a re-exec it calls
/// `exec` in this process and only returns on failure.
pub fn run_restart_command(command: &[String], reexec: bool) -> Result<RestartOutcome, String> {
    let Some((program, args)) = command.split_first() else {
        return Err("no restart command configured".to_string());
    };
    if reexec {
        return exec_self(program, args);
    }
    match std::process::Command::new(program).args(args).status() {
        Ok(s) if s.success() => Ok(RestartOutcome::Restarting),
        Ok(s) => Err(format!("{program} exited with {s}")),
        Err(e) => Err(format!("cannot run {program}: {e}")),
    }
}

/// Replace this process with the executable at `program`.  Only returns on
/// error.
#[cfg(unix)]
fn exec_self(program: &str, args: &[String]) -> Result<RestartOutcome, String> {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(program).args(args).exec();
    Err(format!("cannot re-exec {program}: {err}"))
}

#[cfg(not(unix))]
fn exec_self(_program: &str, _args: &[String]) -> Result<RestartOutcome, String> {
    Err("re-exec is not supported on this platform".to_string())
}

/// Path of the running executable as a string
fn current_exe_string() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "qzn3t-gui".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use crate::widget::Scene;

    fn tap(b: &mut RestartButton) {
        let r = b.bounds;
        let x = r.center_x();
        let y = r.center_y();
        b.on_pointer(PointerEvent { kind: MouseEventType::Down, x, y });
        b.on_pointer(PointerEvent { kind: MouseEventType::Up, x, y });
    }

    fn wait_idle(b: &mut RestartButton) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while b.is_busy() && Instant::now() < deadline {
            b.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!b.is_busy(), "restart worker did not finish");
    }

    #[test]
    fn bounds_fit_in_the_window_at_every_size() {
        for (w, h) in [(1280u16, 640u16), (800, 480), (1920, 1080)] {
            let t = Theme::new(w, h);
            let r = restart_bounds(&t);
            assert!(r.x >= 0.0 && r.y >= 0.0);
            assert!(r.right() <= w as f32, "{w}x{h}: {r:?}");
            assert!(r.bottom() <= h as f32 * 0.2 + 1.0, "{w}x{h}: {r:?}");
            assert!(r.h >= t.min_touch(), "{w}x{h}: button too short: {r:?}");
        }
    }

    #[test]
    fn tapping_starts_in_background_and_shows_busy_then_idle() {
        let dir = std::env::temp_dir().join(format!("qzn3t-restart-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("restart.sh");
        let marker = dir.join("ran");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho ran > {}\nsleep 0.2\n", marker.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut b = RestartButton::for_test(
            RectF::new(1000.0, 8.0, 180.0, 60.0),
            vec![script.to_string_lossy().into_owned()],
        );
        assert!(!b.is_busy());
        tap(&mut b);
        assert!(b.requested.load(Ordering::SeqCst));
        assert!(b.is_busy(), "busy while the worker runs");
        // A second tap while busy is ignored
        b.requested.store(false, Ordering::SeqCst);
        tap(&mut b);
        assert!(!b.requested.load(Ordering::SeqCst));
        wait_idle(&mut b);
        assert!(!b.is_failed());
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_restart_shows_failed_then_returns_to_idle() {
        let mut b = RestartButton::for_test(
            RectF::new(1000.0, 8.0, 180.0, 60.0),
            vec!["/nonexistent/qzn3t-restart".to_string()],
        );
        tap(&mut b);
        wait_idle(&mut b);
        assert!(b.is_failed());
        // After FAILED_SHOW has elapsed the button returns to idle
        b.failed_at = Some(Instant::now() - FAILED_SHOW - Duration::from_millis(1));
        assert!(b.poll());
        assert!(!b.is_failed());
    }

    #[test]
    fn hooks_run_before_the_restart_starts() {
        let called = Arc::new(AtomicBool::new(false));
        let c2 = called.clone();
        let mut b = RestartButton::new(RectF::new(1000.0, 8.0, 180.0, 60.0), move || {
            c2.store(true, Ordering::SeqCst)
        });
        // Avoid the real systemctl in the test: replace the command
        b.command = vec!["/bin/true".to_string()];
        b.hooks.as_mut().unwrap().reexec = false;
        b.on_pointer(PointerEvent { kind: MouseEventType::Down, x: 1090.0, y: 38.0 });
        assert!(!called.load(Ordering::SeqCst), "not until the finger lifts");
        b.on_pointer(PointerEvent { kind: MouseEventType::Up, x: 1090.0, y: 38.0 });
        assert!(called.load(Ordering::SeqCst), "flushed before the restart");
        wait_idle(&mut b);
    }

    #[test]
    fn top_layer_button_stays_visible_and_tappable_over_every_overlay() {
        // A full-screen overlay with one action button (like the tuner /
        // settings overlays: most taps do nothing, one button closes it)
        struct Overlay {
            r: RectF,
            open: Arc<AtomicBool>,
            button: RectF,
            clicks: Arc<std::sync::atomic::AtomicUsize>,
            pressed: bool,
        }
        impl Widget for Overlay {
            fn bounds(&self) -> RectF {
                self.r
            }
            fn is_visible(&self) -> bool {
                self.open.load(Ordering::SeqCst)
            }
            fn on_pointer(&mut self, e: PointerEvent) {
                match e.kind {
                    MouseEventType::Down => self.pressed = self.button.contains(e.x, e.y),
                    MouseEventType::Up => {
                        if self.pressed && self.button.contains(e.x, e.y) {
                            self.clicks.fetch_add(1, Ordering::SeqCst);
                            self.open.store(false, Ordering::SeqCst);
                        }
                        self.pressed = false;
                    }
                    MouseEventType::Move => {}
                }
            }
            fn paint(&mut self, _c: &mut Canvas) {}
        }
        let theme = Theme::new(1280, 640);
        let bounds = restart_bounds(&theme);
        let open = Arc::new(AtomicBool::new(true));
        let clicks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let overlay_button = RectF::new(40.0, 560.0, 160.0, 56.0);
        let mut scene = Scene::new(vec![]);
        scene.add_overlay(vec![Box::new(Overlay {
            r: RectF::new(0.0, 0.0, 1280.0, 640.0),
            open: open.clone(),
            button: overlay_button,
            clicks: clicks.clone(),
            pressed: false,
        })]);
        let rb = RestartButton::for_test(bounds, vec!["/bin/true".to_string()]);
        let requested = rb.requested.clone();
        // The restart button sits in a pass-through layer above every overlay
        scene.add_pass_through_layer(vec![Box::new(rb)]);
        // Tapping the button reaches it and not the overlay underneath
        scene.tap(bounds.center_x(), bounds.center_y());
        assert!(requested.load(Ordering::SeqCst));
        assert!(open.load(Ordering::SeqCst), "the overlay must stay open");
        // Tapping anywhere else still reaches the overlay (here its button)
        scene.tap(overlay_button.center_x(), overlay_button.center_y());
        assert_eq!(clicks.load(Ordering::SeqCst), 1);
        assert!(!open.load(Ordering::SeqCst));
    }
}
