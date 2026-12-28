//! Front end for Qzn3t pedal
//! Designed to run on a touch screen
extern crate simple;
use crate::app::App;
use clap::Parser;
use controls::{CommandMode, DriverHealth, ModeToggle, MuteButton, StatusLed};
use effects::{EffectCard, EffectChannel, EffectStrip, effect_colour, effect_name};
use send_osc::OscSender;
use settings::{SettingsButton, SettingsOverlay, SettingsState, TunerControl};
use simple::hide_mouse;
use std::env;
use std::error::Error;
use std::fs::metadata;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tuner::{TunerOverlay, TunerReadout, TunerState};

mod app;
mod backlight;
mod controls;
mod editor;
mod effects;
mod input;
mod lv2;
mod meter;
mod rect;
mod restart;
mod send_osc;
mod settings;
mod theme;
mod tuner;
mod web_mode;
mod widget;

use input::PointerEvent;
use rect::{Align, Canvas, RectF, VAlign};
use theme::*;
use widget::{Scene, Widget};

/// Set by the SIGTERM/SIGINT/SIGHUP handler: the main loop exits on the
/// next iteration (see `main`).  A signal-handler boolean, nothing more.
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The top-bar height and side-button width, as fractions of the window
/// (reference layout: 1280x640).
pub const BAR_FRACTION: f32 = 0.20;
pub const BUTTON_FRACTION: f32 = 0.19;

/// Screen layout in physical pixels.  All widgets are positioned from
/// here, so the layout is testable without a window.
#[derive(Debug, Clone)]
pub struct Layout {
    pub bar: RectF,
    pub mode: RectF,
    pub tuner: RectF,
    /// The always-visible RESTART button (rightmost in the top bar)
    pub restart: RectF,
    pub settings: RectF,
    pub mute: RectF,
    /// The area below the top bar holding the effect cards
    pub body: RectF,
    /// One rectangle per effect card
    pub cards: Vec<RectF>,
}

/// Compute the layout for a window of `width` x `height` logical pixels
/// with `channels` effect slots.
pub fn layout(width: u16, height: u16, channels: usize) -> Layout {
    let theme = Theme::new(width, height);
    let gap = theme.gap();
    let bar_h = (BAR_FRACTION * height as f32).round();
    let bar = RectF::new(0.0, 0.0, width as f32, bar_h);
    let bar_inner = bar.inset(gap);
    let but_w = (BUTTON_FRACTION * width as f32).round();
    let (mode, rest) = bar_inner.split_left(but_w);
    // The RESTART button is the rightmost control, and is always visible
    // (also over the overlays, in its own pass-through layer above them)
    let restart = crate::restart::restart_bounds(&theme);
    let (rest, _spacer) = rest.split_right(restart.w + gap);
    let (rest, mute) = rest.split_right(but_w);
    // The settings gear button is square, just left of the mute button
    let gear_w = bar_inner.h.min(but_w);
    let (rest, settings) = rest.split_right(gear_w);
    let (rest, _spacer) = rest.split_right(gap);
    let (tuner, _) = rest.inset_xy(gap, 0.0).split_top(bar_inner.h);
    let body = RectF::new(0.0, bar_h, width as f32, height as f32 - bar_h);
    let area = body.inset(theme.pad());
    // Equal columns, but cards do not stretch wider than a comfortable
    // maximum (about 1/4 of the reference width): with one or two
    // effects the cards stay compact and are centred in the body.
    let max_card = theme.px(320.0);
    let mut cards = area.columns(channels, gap);
    if !cards.is_empty() && cards[0].w > max_card {
        let total = channels as f32 * max_card + (channels.saturating_sub(1)) as f32 * gap;
        let x0 = area.center_x() - total / 2.0;
        for (i, c) in cards.iter_mut().enumerate() {
            c.x = x0 + i as f32 * (max_card + gap);
            c.w = max_card;
        }
    }
    Layout {
        bar,
        mode,
        tuner,
        restart,
        settings,
        mute,
        body,
        cards,
    }
}

/// Monitor the PedalState file to see if the selected effect has been
/// changed.  In which case send a message to the main thread to
/// change the selected slider
/// (moved into `effects`; re-exported here for clarity)
#[allow(unused_imports)]
use effects::monitor_pedal_state;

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
    let mut pedals_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    pedals_dir.push("../PEDALS");
    pedals_dir.canonicalize().unwrap_or(pedals_dir)
}

/// Parse the pedals directory from the command line or environment
fn set_pedals_dir(explicit: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let dir = explicit
        .map(Into::into)
        .or_else(|| env::var_os("QZN3T_PEDALS_DIR"));
    if let Some(dir) = dir.filter(|d| !d.is_empty()) {
        // SAFETY: called before any other threads are started
        unsafe { env::set_var("QZN3T_PEDALS_DIR", dir) };
    }
    Ok(())
}

/// Send an OSC message
pub fn send_f32_osc(osc: &Arc<OscSender>, msg: &str, value: f32) {
    if let Err(err) = osc.send(msg, value) {
        eprintln!("Error gui: OSC send failed: msg: {msg} value: {value}.  Error: {err}");
    }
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

    #[arg(
        long,
        help = "With --screenshot: simulate a tap at x,y (in pixels) before painting the frame; repeatable"
    )]
    pub click: Vec<String>,

    #[arg(
        long,
        help = "With --screenshot: open the full-screen tuner overlay before painting"
    )]
    pub tuner_open: bool,

    #[arg(
        long,
        help = "With --screenshot: show sample tuner data (note, octave, cents) e.g. A,4,12"
    )]
    pub tuner_demo: Option<String>,

    #[arg(
        long,
        help = "With --screenshot: open the LV2 editor overlay at the Pedals screen"
    )]
    pub edit: bool,

    #[arg(
        long,
        help = "With --screenshot: open a board's plugin controls, e.g. --edit-controls \"Fuzz + Delay\".0"
    )]
    pub edit_controls: Option<String>,

    #[arg(
        long,
        help = "With --screenshot: open the Boards list in the editor"
    )]
    pub edit_boards: bool,

    #[arg(
        long,
        help = "With --screenshot: open the plugin Browse screen for a board (needs --catalogue data)"
    )]
    pub edit_browse: Option<String>,

    #[arg(
        long,
        help = "With --screenshot: scroll the editor list (Controls) down by this many pixels"
    )]
    pub edit_scroll: Option<f32>,

    #[arg(
        long,
        help = "Catalogue JSON file to use instead of the scan/cache (for screenshots and tests)"
    )]
    pub catalogue: Option<PathBuf>,

    #[arg(
        long,
        help = "Use the old mod-ui path when EDIT is tapped (the editor is the default)"
    )]
    pub mod_ui: bool,

    #[arg(
        long,
        help = "With --screenshot: open the Web (mod-ui) overlay"
    )]
    pub web: bool,

    #[arg(
        long,
        help = "With --screenshot: open the Settings overlay"
    )]
    pub settings_open: bool,

    #[arg(
        long,
        help = "Pedalboard directory the Web overlay reads (default: $MOD_UI_PEDALBOARDS_DIR or /var/modep/pedalboards)"
    )]
    pub mod_ui_pedalboards: Option<PathBuf>,

    #[arg(
        long,
        help = "mod-host protocol address (default: $MOD_HOST_ADDR or localhost:5555)"
    )]
    pub mod_host: Option<String>,

    #[arg(
        long,
        help = "UDP port for the mixer's /meter packets (default: $QZN3T_METER_PORT or 5201)"
    )]
    pub meter_port: Option<u16>,

    #[arg(
        long,
        help = "With --screenshot: show sample VU levels \"final_db,signal_db\" (env~ dB, 100 = full scale)"
    )]
    pub meter_demo: Option<String>,
}

/// Parse "x,y" into a pointer point
fn parse_point(s: &str) -> Result<(f32, f32), Box<dyn Error>> {
    let (x, y) = s
        .split_once(',')
        .ok_or_else(|| format!("expected x,y in --click, got {s:?}"))?;
    Ok((x.trim().parse()?, y.trim().parse()?))
}

/// Parse "A,4,12" into tuner data for --tuner-demo
fn parse_tuner_demo(s: &str) -> Result<tuner::TunerData, Box<dyn Error>> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 3 {
        return Err(format!("expected note,octave,cents in --tuner-demo, got {s:?}").into());
    }
    let note = match parts[0].trim().to_uppercase().as_str() {
        "A" => tuner::TunerNote::A,
        "AS" | "A#" => tuner::TunerNote::ASharp,
        "B" => tuner::TunerNote::B,
        "C" => tuner::TunerNote::C,
        "CS" | "C#" => tuner::TunerNote::CSharp,
        "D" => tuner::TunerNote::D,
        "DS" | "D#" => tuner::TunerNote::DSharp,
        "E" => tuner::TunerNote::E,
        "F" => tuner::TunerNote::F,
        "FS" | "F#" => tuner::TunerNote::FSharp,
        "G" => tuner::TunerNote::G,
        "GS" | "G#" => tuner::TunerNote::GSharp,
        other => return Err(format!("unknown note {other:?} in --tuner-demo").into()),
    };
    Ok(tuner::TunerData {
        note,
        octave: parts[1].trim().parse()?,
        cents_offset: parts[2].trim().parse()?,
    })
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

/// Paint the "Cannot start 120Pedal" screen with `message` wrapped to
/// the window width.  Returns the number of lines that did not fit.
fn paint_error_screen(canvas: &mut Canvas, message: &str) -> usize {
    let theme = canvas.theme();
    let full = RectF::new(0.0, 0.0, theme.width as f32, theme.height as f32);
    const FAIL_BG: Colour = [0x2a, 0x12, 0x12, 0xff];
    const FAIL_FG: Colour = [0xff, 0x8a, 0x8a, 0xff];
    canvas.clear(FAIL_BG);
    canvas.fill(full, FAIL_BG);

    let pad = theme.px(48.0);
    let area = full.inset(pad);
    let (title_rect, rest) = area.split_top(theme.px(64.0));
    canvas.text(
        "Cannot start 120Pedal",
        title_rect,
        FONT_SANS_BOLD,
        theme.font_large(),
        FAIL_FG,
        Align::Left,
        VAlign::Middle,
    );
    // Wrap the message into lines that fit the screen.  State-file
    // errors are a heading plus indented bullet points.
    let size = theme.font_body().max(theme.px(16.0));
    let max_w = rest.w;
    let mut lines: Vec<String> = Vec::new();
    for raw in message.lines() {
        let mut line = String::new();
        for word in raw.split_whitespace() {
            let candidate = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if canvas.text_width(&candidate, FONT_SANS, size) > max_w && !line.is_empty() {
                lines.push(line);
                line = word.to_string();
            } else {
                line = candidate;
            }
        }
        lines.push(line);
    }
    let line_h = size * 1.4;
    // `split_bottom` returns (rest, bottom): the body is the rest
    let (body, hint_rect) = rest.split_bottom(theme.px(56.0));
    let max_lines = ((body.h - theme.px(4.0)) / line_h).floor().max(1.0) as usize;
    for (i, text) in lines.iter().take(max_lines).enumerate() {
        let r = RectF::new(body.x, body.y + i as f32 * line_h, body.w, line_h);
        let indent = if text.starts_with('-') {
            theme.px(24.0)
        } else {
            0.0
        };
        canvas.text(
            text,
            RectF::new(r.x + indent, r.y, r.w - indent, r.h),
            FONT_SANS,
            size,
            TEXT,
            Align::Left,
            VAlign::Top,
        );
    }
    let mut overflow = 0;
    if lines.len() > max_lines {
        overflow = lines.len() - max_lines;
        let r = RectF::new(body.x, body.y + max_lines as f32 * line_h, body.w, line_h);
        canvas.text(
            &format!("... and {overflow} more line(s) (see the system log)"),
            r,
            FONT_SANS,
            size,
            TEXT_DIM,
            Align::Left,
            VAlign::Top,
        );
    }
    canvas.text(
        &format!(
            "Fix the problem and restart the GUI.  Pedals directory: {}",
            pedals_dir().display()
        ),
        hint_rect,
        FONT_SANS,
        theme.font_body().max(theme.px(15.0)),
        TEXT_DIM,
        Align::Left,
        VAlign::Bottom,
    );
    overflow
}

/// Show an error full-screen for a few seconds, then exit with status 1.
///
/// If the dashboard window already exists (a later start-up failure such
/// as the OSC port being in use, or the mode command failing), the
/// message is drawn over that window.  Otherwise a window is opened just
/// for the message; if SDL cannot open one (headless, no display) the
/// message goes to stderr only.
fn show_error_and_exit(
    canvas: Option<&mut Canvas>,
    dim: Option<(u16, u16)>,
    screenshot: Option<&Path>,
    message: &str,
) -> ! {
    eprintln!("Error qzn3t_gui: {message}");
    let paint = |canvas: &mut Canvas| {
        paint_error_screen(canvas, message);
        canvas.app.window.next_frame();
        if let Some(path) = screenshot
            && let Ok(pixels) = canvas.app.window.read_logical_pixels()
        {
            let _ = write_bmp(path, canvas.app.width, canvas.app.height, &pixels);
        }
    };
    if let Some(canvas) = canvas {
        paint(canvas);
        if screenshot.is_none() {
            std::thread::sleep(Duration::from_secs(8));
        }
        exit(1)
    }
    let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let app = App::try_new("Qzn3t", dim).expect("Error gui: cannot open the window");
        let mut canvas = Canvas::new(app);
        paint(&mut canvas);
        if screenshot.is_none() {
            std::thread::sleep(Duration::from_secs(8));
        }
    }));
    if painted.is_err() {
        eprintln!("Error qzn3t_gui: {message} (could not draw the message on screen)");
    }
    exit(1)
}

/// Check the mode command is executable; returns a readable reason if not
fn check_command(command: &str) -> Option<String> {
    #[cfg(unix)]
    match metadata(command) {
        Ok(meta) => {
            if meta.permissions().mode() & 0o111 == 0 {
                Some(format!(
                    "Mode command {command} is not executable (check its permissions or --cmd)"
                ))
            } else {
                None
            }
        }
        Err(e) => Some(format!("Mode command {command} not found: {e}")),
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        None
    }
}

/// The starting point
fn inner_main() -> Result<(), Box<dyn Error>> {
    let mut args = CmdArgs::parse();
    set_pedals_dir(args.pedals_dir.take())?;
    if let Some(dir) = args.mod_ui_pedalboards.take() {
        // SAFETY: called before any other threads are started
        unsafe { env::set_var("MOD_UI_PEDALBOARDS_DIR", dir) };
    }

    // The command that starts the qzn3t pedals (or mod-ui)
    let command = args.cmd;

    // The width and height of the window, if supplied, otherwise
    // default to full screen
    let dim: Option<(u16, u16)> = match (args.width, args.height) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    };

    // Check `command` is executable before anything else
    if let Some(reason) = check_command(&command) {
        show_error_and_exit(None, dim, args.screenshot.as_deref(), &reason);
    }

    // Read and validate the PedalState file *before* anything is
    // started.  A bad (or missing) state file is fatal: the error is
    // drawn on screen and the program exits straight away.
    let pedals_path = pedals_dir();
    let pedal_state = match pedal_state::load_state_required(&pedals_path) {
        Ok(state) => state,
        Err(err) => {
            eprintln!("Error qzn3t_gui: {err}");
            show_error_and_exit(None, dim, args.screenshot.as_deref(), &err.to_string());
        }
    };

    // Optional per-slot names/colours (`PEDALS/.names`).  A malformed
    // file is also fatal at start-up, like the state file.
    let slot_names = match pedal_state::load_names(&pedals_path) {
        Ok(names) => names,
        Err(err) => {
            show_error_and_exit(None, dim, args.screenshot.as_deref(), &err.to_string());
        }
    };
    // The Live cards' names and colours come from `switches.json` + boards/
    // when those exist (the local editor's files); `.names` is the fallback.
    let slot_names = if let Ok(boards) = pedal_state::load_boards(&pedals_path)
        && let Ok(assignment) = pedal_state::load_assignment(&pedals_path)
        && boards.iter().any(|b| assignment.slots.iter().any(|s| s.board.as_deref() == Some(b.name.as_str())))
    {
        Some(editor::names_from_boards(&assignment, &boards))
    } else {
        slot_names
    };

    // Main window.  SDL failure (no display) can only go to stderr.
    let app = match App::try_new("Qzn3t", dim) {
        Ok(app) => app,
        Err(err) => {
            eprintln!("Error qzn3t_gui: {err}");
            exit(1);
        }
    };
    hide_mouse();
    let mut canvas = Canvas::new(app);
    let theme = canvas.theme();
    let lay = layout(theme.width, theme.height, pedal_state.choices.len());

    // MIDI-driver health, shared by the LED in the mode toggle and the
    // status dot in the top bar
    let health = Arc::new(Mutex::new(DriverHealth::new()));

    // The local LV2 editor (overlay, opened from the EDIT half of the
    // Live/Edit toggle).  It talks to the running mod-host directly so the
    // audio is not stopped while editing.
    let mod_host_addr = args
        .mod_host
        .clone()
        .or_else(|| env::var("MOD_HOST_ADDR").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| format!("127.0.0.1:{}", lv2::mod_host::MOD_HOST_PORT));
    let mut editor_state = lv2::EditorState::load(&pedals_path, &mod_host_addr);
    if let Some(path) = &args.catalogue {
        // Explicit catalogue fixture (screenshots/tests): skip the scan
        match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| lv2::catalogue::parse_catalogue(&t).map_err(|e| e.to_string())) {
            Ok(cat) => editor_state.catalogue.set_ready(cat),
            Err(e) => eprintln!("Error qzn3t_gui: --catalogue {}: {e}", path.display()),
        }
    }

    // The mode toggle.  It runs the command once at start-up to bring
    // the pedals up in Live mode.  Tapping EDIT opens the local editor
    // overlay; the old mod-ui command path stays available with --mod-ui.
    let editor_open_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let web_active_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let web_live_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut main_button = ModeToggle::new(lay.mode, command, CommandMode::LiveMode, health.clone());
    main_button.editor_flag = Some(editor_open_flag.clone());
    main_button.editor_enabled = !args.mod_ui;
    main_button.web_flag = Some(web_active_flag.clone());
    main_button.live_request = Some(web_live_flag.clone());
    let live_epoch = Arc::new(std::sync::atomic::AtomicU32::new(0));
    main_button.live_epoch = Some(live_epoch.clone());
    let pedal_state_for_levels = pedal_state.clone();
    if !main_button.run_command() {
        show_error_and_exit(
            Some(&mut canvas),
            dim,
            args.screenshot.as_deref(),
            &format!(
                "Mode command {} failed to start the pedals (argument \"true\")",
                main_button.command()
            ),
        );
    }

    // Communicate with mixer.  `--screenshot` binds an ephemeral local
    // port so a snapshot can be taken while the GUI is running.
    let osc_port = 5020;
    let osc_addr = format!("127.0.0.1:{}", osc_port);
    let local_addr = if args.screenshot.is_some() {
        "127.0.0.1:0"
    } else {
        "127.0.0.1:5200"
    };
    let osc = match OscSender::new(local_addr, &osc_addr) {
        Ok(o) => o,
        Err(err) => show_error_and_exit(
            Some(&mut canvas),
            dim,
            args.screenshot.as_deref(),
            &format!(
                "Cannot open the OSC connection to the mixer at {osc_addr} (is the GUI already running?): {err}"
            ),
        ),
    };
    let osc = Arc::new(osc);

    // Settings (master volume, tuner on/off, hotspot, restart MIDI driver)
    // live in `PEDALS/.settings`; the tuner detector follows the tuner switch.
    let tuner_control = Arc::new(Mutex::new(TunerControl { enabled: true }));
    let restart_script = pedals_path
        .parent()
        .map(|repo| repo.join("examples/sinco_pedal"))
        .unwrap_or_else(|| PathBuf::from("examples/sinco_pedal"));
    let settings_state = Arc::new(Mutex::new(SettingsState::new(
        pedals_path.clone(),
        osc.clone(),
        restart_script.to_string_lossy().into_owned(),
        tuner_control.clone(),
    )));
    // Re-apply the saved hotspot setting (starts the `120Pedal` access
    // point in the background when `.settings` says it should be on)
    if let Ok(mut st) = settings_state.lock() {
        st.apply_saved_hotspot();
        // Headphones mode: add the second playback channel link when saved
        // on (the mode command above has just started the mixer)
        st.apply_saved_headphones();
    }
    let settings_button = SettingsButton::new(lay.settings, settings_state.clone());

    // Always-visible RESTART button (its own pass-through layer above every
    // overlay, added at the end below).  Tapping it restarts 120Pedal; the
    // Settings overlay is closed first (the overlay clears its own keyboard
    // state when it sees itself closed) so the new process lands on the
    // main screen.
    let settings_state_for_restart = settings_state.clone();
    let restart_button = restart::RestartButton::new(lay.restart, move || {
        if let Ok(mut st) = settings_state_for_restart.lock() {
            st.set_open(false);
        }
    });

    // VU meter under the RESTART button: listens for the mixer's OSC
    // `/meter <final_db> <signal_db>` packets (UDP 127.0.0.1:5201, or
    // `$QZN3T_METER_PORT`; an ephemeral port with --screenshot unless one is
    // given).  It lives in the same always-on-top pass-through layer as the
    // RESTART button, so it stays visible on every screen.
    let meter_state = Arc::new(Mutex::new(meter::MeterState::new()));
    let meter_port = args
        .meter_port
        .or_else(|| env::var("QZN3T_METER_PORT").ok().and_then(|p| p.parse().ok()))
        .unwrap_or_else(|| if args.screenshot.is_some() { 0 } else { meter::METER_PORT });
    let (_meter_listener, _meter_bound) =
        meter::spawn_listener(meter_state.clone(), meter_port);
    let vu_meter = meter::VuMeter::new(meter::meter_bounds(&theme), meter_state.clone());

    // Tuner state is shared between the compact read-out and the
    // full-screen overlay
    let tuner_state = Arc::new(Mutex::new(TunerState::new_controlled(tuner_control)));
    let tuner_readout = TunerReadout::new(lay.tuner, tuner_state.clone());

    let mute_button = MuteButton::new(osc.clone(), lay.mute);

    // Status LED: a small dot in the gap between the tuner and the
    // mute button, sitting in the top bar
    // It sits at the right edge of the tuner strip so it reads as part
    // of the status area rather than touching the mute button.
    let led_size = theme.px(14.0);
    let gap_x = lay.tuner.right() + (lay.mute.x - lay.tuner.right()) / 2.0;
    let led_bounds = RectF::new(
        (gap_x - led_size / 2.0).round(),
        (lay.tuner.center_y() - led_size / 2.0).round(),
        led_size,
        led_size,
    );
    let status_led = StatusLed::new(led_bounds, health.clone());

    // Effect cards: one per channel, in slot order.  The card's index
    // is the slot number from the state (they need not be 1..n).  A board's
    // own volume (`boards/<name>.json`) wins over the `.state` fallback.
    let slot_boards = effects::slot_boards(&pedals_path);
    let mut cards = Vec::new();
    for (i, (slot, volume)) in pedal_state.choices.iter().enumerate() {
        let slot = *slot;
        let volume = slot_boards
            .get(&slot)
            .and_then(|(_, v)| *v)
            .unwrap_or(*volume);
        let channel = std::rc::Rc::new(EffectChannel::new(osc.clone(), volume, slot));
        let card = EffectCard::new(
            lay.cards[i],
            &theme,
            effect_name(slot, slot_names.as_ref()),
            effect_colour(slot, slot_names.as_ref()),
            channel,
        );
        cards.push(card);
    }
    let effects_strip = EffectStrip::new(lay.body, pedal_state, cards, pedals_path.clone());

    // Main screen: the effect strip is painted first, the top-bar
    // widgets on top of it.
    let widgets: Vec<Box<dyn Widget>> = vec![
        Box::new(effects_strip),
        Box::new(main_button),
        Box::new(tuner_readout),
        Box::new(status_led),
        Box::new(settings_button),
        Box::new(mute_button),
    ];
    let mut scene = Scene::new(widgets);

    // Full-screen tuner overlay (tap the read-out to open, anywhere to
    // close)
    let overlay = TunerOverlay::new(
        RectF::new(0.0, 0.0, theme.width as f32, theme.height as f32),
        tuner_state.clone(),
    );
    scene.add_overlay(vec![Box::new(overlay)]);

    // Full-screen Settings overlay (opened from the gear button)
    let settings_overlay = SettingsOverlay::new(
        RectF::new(0.0, 0.0, theme.width as f32, theme.height as f32),
        settings_state.clone(),
    );
    // The tuner overlay is added first so settings sits above it if both
    // were open; only the topmost visible overlay receives input and
    // paints.
    scene.add_overlay(vec![Box::new(settings_overlay)]);

    // Full-screen LV2 editor overlay (opened from EDIT; the EDIT flag is set
    // by the mode toggle's widget)
    let mut editor_overlay = editor::EditorOverlay::new(
        RectF::new(0.0, 0.0, theme.width as f32, theme.height as f32),
        editor_state,
    );
    editor_overlay.open_flag = Some(editor_open_flag.clone());
    if args.edit || args.edit_boards || args.edit_controls.is_some() || args.edit_browse.is_some() {
        editor_overlay.open();
        if args.edit_boards {
            editor_overlay.screen = editor::Screen::Boards;
        }
        if let Some(spec) = &args.edit_browse {
            editor_overlay.screen = editor::Screen::Browse { board: spec.clone() };
        }
        if let Some(spec) = &args.edit_controls {
            // "<board>.<plugin index>"
            if let Some((board, idx)) = spec.rsplit_once('.')
                && let Ok(idx) = idx.parse::<usize>()
            {
                editor_overlay.screen = editor::Screen::Controls {
                    board: board.to_string(),
                    plugin: idx,
                };
                editor_overlay.state.open_controls(board, idx);
            }
        }
        if let Some(px) = args.edit_scroll {
            editor_overlay.set_scroll(px);
        }
    }
    scene.add_overlay(vec![Box::new(editor_overlay)]);

    // Full-screen Web-mode overlay (shown while WEB is the active mode; it
    // presents mod-ui's pedalboards, the mod-host state and the browser URL).
    // Added last so it sits above the editor and tuner while active.
    let mut web_overlay = web_mode::WebOverlay::new(
        RectF::new(0.0, 0.0, theme.width as f32, theme.height as f32),
        mod_host_addr.clone(),
        web_mode::pedalboards_dir(),
    );
    web_overlay.live_flag = Some(web_live_flag.clone());
    web_overlay.web_flag = Some(web_active_flag.clone());
    if args.web {
        web_overlay.set_active(true);
        web_active_flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    scene.add_overlay(vec![Box::new(web_overlay)]);

    // The RESTART button and the VU meter are always visible: a pass-through
    // layer above every overlay, so they paint on top of all screens but
    // only the button claims taps (the meter takes none).
    scene.add_pass_through_layer(vec![Box::new(vu_meter), Box::new(restart_button)]);

    // Paint the background (top bar colour) then update the widgets so
    // their initial state is current before the first paint.
    canvas.clear(BAR_BG);
    if let Ok(mut h) = health.lock() {
        h.poll();
    }
    scene.update(&mut canvas);
    scene.paint(&mut canvas);
    if args.screenshot.is_none() {
        canvas.app.window.present_frame();
    }

    if let Some(path) = args.screenshot {
        // Headless snapshot: apply scripted interactions, paint one
        // frame and write it as a BMP
        if let Some(demo) = args.tuner_demo.as_deref() {
            let data = parse_tuner_demo(demo)?;
            tuner_state.lock().unwrap().set_data(Some(data));
        }
        if args.tuner_open {
            tuner_state.lock().unwrap().set_overlay(true);
        }
        if args.settings_open {
            settings_state.lock().unwrap().set_open(true);
        }
        let meter_demo_sample = match args.meter_demo.as_deref() {
            // "<final_db>,<signal_db>" env~ dB (100 = full scale)
            Some(demo) => {
                let parts: Vec<&str> = demo.split(',').collect();
                if parts.len() != 2 {
                    return Err(format!(
                        "expected final_db,signal_db in --meter-demo, got {demo:?}"
                    )
                    .into());
                }
                let final_db: f32 = parts[0].trim().parse()?;
                let signal_db: f32 = parts[1].trim().parse()?;
                Some(meter::MeterSample {
                    final_db,
                    signal_db,
                })
            }
            None => None,
        };
        for click in &args.click {
            let (x, y) = parse_point(click)?;
            scene.tap(x, y);
        }
        // Give any background mode switch triggered by the scripted taps
        // time to finish so the snapshot shows the settled state
        // (EDIT, or SWITCH FAILED).
        std::thread::sleep(Duration::from_millis(300));
        for _ in 0..50 {
            // The meter data goes stale after 500 ms; refresh the demo
            // sample while the settle loop runs so the snapshot shows it
            if let Some(sample) = meter_demo_sample {
                meter_state.lock().unwrap().push(sample);
            }
            scene.update(&mut canvas);
            std::thread::sleep(Duration::from_millis(60));
        }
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

    // Dirty-flag repaint: the screen is only redrawn (and presented)
    // when something changed — a pointer event, a state/tuner/health
    // change, or an overlay opening/closing.  Between changes the loop
    // sleeps in SDL_WaitEventTimeout (up to IDLE_WAIT_MS) instead of
    // redrawing at 60 fps, which keeps a Raspberry Pi free for audio.
    const IDLE_WAIT_MS: u32 = 100;
    let mut needs_paint = false;
    // The mixer levels are re-sent when a mode switch back to Live finishes
    // (the mode command restarts `qzn3t_mixer`, which then runs from its
    // defaults until the GUI pushes its faders and master volume again)
    let mut last_live_epoch = 0u32;
    // Audition (edit bus, mixer input 9) follows the selected switch's
    // volume fader so a board heard while editing is as loud as it is on the
    // pedal.  `last_bus_level` is the value last sent as OSC `/v/9`.
    let mut last_bus_level: Option<f32> = None;
    loop {
        // SIGTERM (systemd stop/restart, shutdown, logout): exit cleanly
        // instead of blocking systemd until it SIGKILLs the whole cgroup,
        // which used to freeze the GUI for the stop timeout and then pull
        // mod-host / the mixer out from under JACK mid-buffer (xrun storm).
        if STOP.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        // Wait for input while idle unless a repaint is already due
        if !needs_paint {
            let alive = canvas.app.window.wait_event(IDLE_WAIT_MS);
            if !alive {
                break;
            }
        }
        while canvas.app.window.has_event() {
            let e = canvas.app.window.next_event();
            if let Some(pe) = PointerEvent::from_event(&e) {
                scene.pointer(pe);
                needs_paint = true;
            }
        }
        // Refresh the MIDI-driver health before the widgets poll it
        let health_changed = match health.lock() {
            Ok(mut h) => h.poll(),
            Err(_) => false,
        };
        let changed = scene.update(&mut canvas);
        let epoch = live_epoch.load(std::sync::atomic::Ordering::SeqCst);
        if epoch != last_live_epoch {
            last_live_epoch = epoch;
            resend_mixer_levels(&osc, &pedals_path, &settings_state, &pedal_state_for_levels);
            // The Live mode (re)started the mixer: re-apply the headphones
            // mode's link to the second playback channel
            if let Ok(mut st) = settings_state.lock() {
                st.apply_saved_headphones();
            }
        }
        // Keep the edit-bus (audition) level at the selected switch's fader
        // volume
        {
            // `.state`'s choices are kept in step with the boards' volumes by
            // `EffectStrip` (the fader values), so this is the selected
            // switch's board volume too.
            let st = pedal_state::read_state(&pedals_path)
                .ok()
                .flatten()
                .unwrap_or_else(|| pedal_state_for_levels.clone());
            let bus_level = st
                .selected
                .and_then(|sel| st.choices.iter().find(|(slot, _)| *slot == sel).map(|(_, v)| *v))
                .unwrap_or(0.5);
            if last_bus_level != Some(bus_level) {
                last_bus_level = Some(bus_level);
                send_f32_osc(&osc, &format!("/v/9"), bus_level);
            }
        }
        if needs_paint || changed || health_changed {
            // The strip paints the body background; the bar area keeps the
            // cleared colour.
            scene.paint(&mut canvas);
            canvas.app.window.present_frame();
            needs_paint = false;
        }
        if !canvas.app.window.is_running() {
            break;
        }
    }
    Ok(())
}

/// Push the current per-channel volumes (`.state`) and master volume
/// (`.settings`) to a freshly (re)started mixer
fn resend_mixer_levels(
    osc: &Arc<OscSender>,
    pedals_path: &Path,
    settings_state: &Arc<Mutex<SettingsState>>,
    fallback: &pedal_state::PedalState,
) {
    let state = pedal_state::read_state(pedals_path)
        .ok()
        .flatten()
        .unwrap_or_else(|| fallback.clone());
    let slot_boards = effects::slot_boards(pedals_path);
    for (slot, volume) in &state.choices {
        let volume = slot_boards
            .get(slot)
            .and_then(|(_, v)| *v)
            .unwrap_or(*volume);
        send_f32_osc(osc, &format!("/v/{slot}"), volume);
    }
    let master = settings_state
        .lock()
        .map(|s| s.settings.master)
        .unwrap_or(1.0);
    send_f32_osc(osc, &format!("/M/{master}"), master);
}

fn main() {
    eprintln!("DBG gui: PID {}", std::process::id());
    // Catch SIGTERM/SIGINT/SIGHUP and set `STOP`; the main loop checks it
    // at most `IDLE_WAIT_MS` later and exits, closing the SDL window and
    // letting the process teardown (run.sh exits too).  Threads with
    // blocking waits are detached, so process::exit does not wait for them.
    #[cfg(unix)]
    {
        let _ = ctrlc::set_handler(|| {
            STOP.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }
    if let Err(err) = inner_main() {
        eprintln!("Error qzn3t_gui: inner_main: {err}");
    }
}

#[cfg(test)]
mod editor_flag_tests {
    use super::*;
    use simple::event::MouseEventType;

    fn toggle_with_editor(enabled: bool) -> (ModeToggle, Arc<std::sync::atomic::AtomicBool>) {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let health = Arc::new(Mutex::new(DriverHealth::new()));
        let mut toggle = ModeToggle::new(
            RectF::new(0.0, 0.0, 300.0, 80.0),
            "/bin/true".to_string(),
            CommandMode::LiveMode,
            health,
        );
        toggle.editor_flag = Some(flag.clone());
        toggle.editor_enabled = enabled;
        (toggle, flag)
    }

    #[test]
    fn tapping_edit_sets_the_editor_flag_and_keeps_live_running() {
        let (mut toggle, flag) = toggle_with_editor(true);
        let theme = Theme::new(300, 80);
        let x = toggle.part_rects(&theme).1.center_x();
        let down = PointerEvent { kind: MouseEventType::Down, x, y: 40.0 };
        let up = PointerEvent { kind: MouseEventType::Up, x, y: 40.0 };
        toggle.on_pointer(down);
        toggle.on_pointer(up);
        // The editor opens; the mode stays Live and no command was started
        assert!(flag.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(toggle.mode(), CommandMode::LiveMode);
        assert!(!toggle.busy());
    }

    #[test]
    fn tapping_edit_without_the_editor_runs_the_mod_ui_command() {
        let (mut toggle, flag) = toggle_with_editor(false);
        let theme = Theme::new(300, 80);
        let x = toggle.part_rects(&theme).1.center_x();
        let down = PointerEvent { kind: MouseEventType::Down, x, y: 40.0 };
        let up = PointerEvent { kind: MouseEventType::Up, x, y: 40.0 };
        toggle.on_pointer(down);
        toggle.on_pointer(up);
        assert!(!flag.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(toggle.mode(), CommandMode::EditMode);
    }

    #[test]
    fn tapping_web_runs_the_command_with_web_argument_and_sets_the_web_flag() {
        let (mut toggle, flag) = toggle_with_editor(true);
        let web_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        toggle.web_flag = Some(web_flag.clone());
        // WEB is the right third
        let theme = Theme::new(300, 80);
        let x = toggle.part_rects(&theme).2.center_x();
        let down = PointerEvent { kind: MouseEventType::Down, x, y: 40.0 };
        let up = PointerEvent { kind: MouseEventType::Up, x, y: 40.0 };
        toggle.on_pointer(down);
        toggle.on_pointer(up);
        assert!(!flag.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(toggle.mode(), CommandMode::WebMode);
        assert!(web_flag.load(std::sync::atomic::Ordering::SeqCst));
        assert!(toggle.busy());
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use pedal_state::{PedalState, read_state};
    use simple::event::MouseEventType;

    #[test]
    fn top_bar_widgets_fit_and_do_not_overlap() {
        for (w, h) in [(1280, 640), (800, 480), (1920, 1080)] {
            let l = layout(w, h, 4);
            let theme = Theme::new(w, h);
            assert!(l.bar.contains_rect(&l.mode));
            assert!(l.bar.contains_rect(&l.tuner));
            assert!(l.bar.contains_rect(&l.mute));
            assert!(l.bar.contains_rect(&l.settings));
            assert!(l.bar.contains_rect(&l.restart));
            assert!(l.mode.right() <= l.tuner.x);
            assert!(l.tuner.right() <= l.settings.x);
            assert!(l.settings.right() <= l.mute.x);
            assert!(l.mute.right() <= l.restart.x);
            assert!(l.restart.right() <= w as f32);
            assert!(
                l.settings.right() <= l.mute.x && !l.settings.contains_rect(&l.tuner),
                "settings overlaps the tuner at {w}x{h}"
            );
            assert!(
                l.mode.h >= theme.min_touch(),
                "mode button too short at {w}x{h}"
            );
            assert!(
                l.mute.h >= theme.min_touch(),
                "mute button too short at {w}x{h}"
            );
            assert!(
                l.restart.h >= theme.min_touch(),
                "restart button too short at {w}x{h}"
            );
            assert!(!l.cards.is_empty());
            for (i, c) in l.cards.iter().enumerate() {
                assert!(c.y >= l.bar.bottom());
                assert!(c.h > 0.0 && c.w > 0.0);
                assert!(l.body.contains_rect(c));
                if i > 0 {
                    assert!(l.cards[i - 1].right() < c.x);
                }
            }
        }
    }

    #[test]
    fn cards_have_space_for_header_and_fader() {
        let (w, h) = (1280, 640);
        let l = layout(w, h, 4);
        let theme = Theme::new(w, h);
        let osc = Arc::new(OscSender::new("127.0.0.1:0", "127.0.0.1:5020").unwrap());
        for (i, r) in l.cards.iter().enumerate() {
            let ch = std::rc::Rc::new(EffectChannel::new(osc.clone(), 0.5, (i + 1) as u8));
            let card = EffectCard::new(*r, &theme, format!("Effect {}", i + 1), None, ch);
            // Card content fits
            let fader = card.fader_rect();
            assert!(r.contains_rect(&fader));
            // The fader is tall: it uses the space the step buttons had
            assert!(
                fader.h > r.h * 0.55,
                "fader height {} in card {}",
                fader.h,
                r.h
            );
            // Header, value row and fader do not overlap
            let header = card
                .bounds()
                .inset_xy(theme.gap() * 0.75, theme.gap() * 0.5);
            let (header, _rest) = header.split_top(theme.px(effects::HEADER_H));
            let value_row_bottom = header.bottom() + theme.px(effects::VALUE_ROW_H);
            assert!(header.bottom() <= fader.y, "header overlaps fader");
            assert!(value_row_bottom <= fader.y, "value row overlaps fader");
        }
    }

    #[test]
    fn strip_writes_state_after_drag_release() {
        let dir = std::env::temp_dir().join(format!("qzn3t-strip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = PedalState {
            selected: Some(1),
            choices: vec![(1, 0.5), (2, 0.25)],
        };
        std::fs::write(
            dir.join(".state"),
            r#"{"selected":1,"choices":[[1,0.5],[2,0.25]]}"#,
        )
        .unwrap();
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = rx.local_addr().unwrap().port();
        let osc = Arc::new(OscSender::new("127.0.0.1:0", &format!("127.0.0.1:{port}")).unwrap());
        let theme = Theme::new(1280, 640);
        let l = layout(1280, 640, 2);
        let mut cards = Vec::new();
        for (i, (slot, volume)) in state.choices.iter().enumerate() {
            let slot = *slot;
            cards.push(EffectCard::new(
                l.cards[i],
                &theme,
                format!("Effect {slot}"),
                None,
                std::rc::Rc::new(EffectChannel::new(osc.clone(), *volume, slot)),
            ));
        }
        let mut strip = EffectStrip::new(l.body, state.clone(), cards, dir.clone());
        // First poll: selection comes from the initial state (no Canvas
        // needed for the polling logic)
        strip.poll_for_test();
        assert!(strip.cards()[0].is_selected());
        assert!(!strip.cards()[1].is_selected());
        // Drag card 2's fader to the top and release: the state file is
        // rewritten
        let f = strip.cards()[1].fader_rect();
        let down = |x, y| PointerEvent {
            kind: MouseEventType::Down,
            x,
            y,
        };
        let mv = |x, y| PointerEvent {
            kind: MouseEventType::Move,
            x,
            y,
        };
        let up = |x, y| PointerEvent {
            kind: MouseEventType::Up,
            x,
            y,
        };
        strip.on_pointer(down(f.center_x(), f.y + 1.0));
        strip.on_pointer(mv(f.center_x(), f.y + 1.0));
        // While dragging the state file still has the old value
        assert!((read_state(&dir).unwrap().unwrap().choices[1].1 - 0.25).abs() < 1e-6);
        strip.on_pointer(up(f.center_x(), f.y + 1.0));
        strip.poll_for_test();
        let written = read_state(&dir).unwrap().unwrap();
        assert!(
            (written.choices[1].1 - 1.0).abs() < 0.02,
            "written {:?}",
            written.choices
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_blocks_base_and_closes_on_tap() {
        let state = Arc::new(Mutex::new(TunerState::new_without_detector()));
        let bounds = RectF::new(0.0, 0.0, 1280.0, 640.0);
        let readout = TunerReadout::new(RectF::new(300.0, 10.0, 600.0, 100.0), state.clone());
        let overlay = TunerOverlay::new(bounds, state.clone());
        let mut scene = Scene::new(vec![Box::new(readout)]);
        scene.add_overlay(vec![Box::new(overlay)]);
        assert!(!scene.overlay_visible());
        // Tap the read-out: the overlay opens
        scene.tap(600.0, 50.0);
        assert!(scene.overlay_visible());
        // Tap anywhere else: only the overlay gets it and it closes
        scene.tap(50.0, 500.0);
        assert!(!scene.overlay_visible());
        // Read-out still works after closing
        scene.tap(600.0, 50.0);
        assert!(scene.overlay_visible());
        let _ = MouseEventType::Up;
    }
}
