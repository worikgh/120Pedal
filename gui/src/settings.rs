//! The Settings overlay: master volume, screen brightness, tuner on/off,
//! a Wi-Fi hotspot (SSID `120Pedal`, password from `.settings`), and a
//! "restart MIDI driver" action.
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
use std::time::{Duration, Instant};

/// How often the settings overlay re-reads the network interface addresses
const NET_ADDRESS_REFRESH: Duration = Duration::from_secs(2);

/// File holding GUI settings (JSON), next to `.state`
pub const SETTINGS_FILE: &str = ".settings";

/// SSID of the Wi-Fi hotspot the GUI can start ("120Pedal")
pub const HOTSPOT_SSID: &str = "120Pedal";
/// Default hotspot password (WPA2 passphrase, 8..=63 characters)
pub const HOTSPOT_DEFAULT_PASSWORD: &str = "120pedal";
/// NetworkManager connection profile the hotspot is started with
pub const HOTSPOT_CONNECTION: &str = "120Pedal";

/// Headphones mode JACK ports: the mixer's single mono output and the second
/// playback channel (left is wired by `cfgEffects`)
pub const HEADPHONES_SOURCE: &str = "qzn3t_mixer:output_1";
pub const HEADPHONES_SECOND: &str = "system:playback_2";

/// WPA2 passphrase length limits
pub const PASSWORD_MIN: usize = 8;
pub const PASSWORD_MAX: usize = 63;

/// True when `pw` is a usable WPA2 passphrase (8..=63 printable ASCII
/// characters, no whitespace-only)
pub fn valid_hotspot_password(pw: &str) -> bool {
    let n = pw.chars().count();
    (PASSWORD_MIN..=PASSWORD_MAX).contains(&n)
        && pw.chars().all(|c| c.is_ascii_graphic() || c == ' ')
}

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
    /// Whether the Wi-Fi hotspot (`120Pedal`) should be running.  Re-applied
    /// at start-up, like brightness.
    pub hotspot: bool,
    /// WPA2 passphrase for the hotspot (8..=63 characters; the SSID is
    /// fixed at `HOTSPOT_SSID`).
    pub hotspot_password: String,
    /// Headphones mode: the mixer's output is sent to both playback
    /// channels (`system:playback_1` and `system:playback_2`), so a mono
    /// signal is heard on both ears when headphones are plugged in.  The
    /// second connection is made/taken away with `jack_connect` /
    /// `jack_disconnect` and re-applied after a mixer restart.
    pub headphones: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            master: 1.0,
            tuner_enabled: true,
            brightness: None,
            hotspot: false,
            hotspot_password: HOTSPOT_DEFAULT_PASSWORD.to_string(),
            headphones: false,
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
        json.push_str(&format!(
            ",\"hotspot\":{},\"hotspot_password\":{},\"headphones\":{}}}",
            self.hotspot,
            json_string(&self.hotspot_password),
            self.headphones,
        ));
        let path = pedal_dir.join(SETTINGS_FILE);
        if let Err(e) = std::fs::write(&path, &json) {
            eprintln!("Error qzn3t_gui: cannot write {SETTINGS_FILE}: {e}");
        } else {
            // The file holds the hotspot password: keep it private
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}

/// Encode a string as a JSON string literal
fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Decode a JSON string literal (the part between the quotes)
fn json_unquote(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(n) = u32::from_str_radix(&hex, 16)
                        && let Some(c) = char::from_u32(n)
                    {
                        out.push(c);
                    }
                }
                Some(other) => out.push(other),
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parse the tiny settings JSON
/// (`{"master":0.8,"tuner_enabled":true,"hotspot":false,"hotspot_password":"120pedal"}`)
pub fn parse_settings(text: &str) -> Result<Settings, String> {
    let trimmed = text.trim();
    let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(format!("expected a JSON object, got {trimmed:?}"));
    };
    let mut settings = Settings::default();
    // Split the object on `,` at the top level (quoted strings may contain
    // commas, e.g. a passphrase with punctuation)
    let mut entries: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for c in inner.chars() {
        if in_string {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            cur.push(c);
        } else if c == ',' {
            entries.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        entries.push(cur);
    }
    for part in entries {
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
            "hotspot" => {
                settings.hotspot = match value {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!("hotspot must be true or false, got {value:?}"));
                    }
                };
            }
            "hotspot_password" => {
                let Some(lit) = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                else {
                    return Err(format!(
                        "hotspot_password must be a string, got {value:?}"
                    ));
                };
                let pw = json_unquote(lit);
                if !valid_hotspot_password(&pw) {
                    return Err(format!(
                        "hotspot_password must be {PASSWORD_MIN}..={PASSWORD_MAX} printable characters"
                    ));
                }
                settings.hotspot_password = pw;
            }
            "headphones" => {
                settings.headphones = match value {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!(
                            "headphones must be true or false, got {value:?}"
                        ));
                    }
                };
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
    /// Program that talks to NetworkManager (tests override it)
    pub nmcli: String,
    /// Hotspot command in flight
    hotspot_pending: Option<Receiver<bool>>,
    /// The `.settings` value before the in-flight hotspot command (to revert
    /// the toggle when the command fails)
    hotspot_prev: bool,
    /// True while the hotspot is being started/stopped
    pub hotspot_busy: bool,
    /// Result of the last hotspot command: None = never, Some(ok)
    pub hotspot_ok: Option<bool>,
    /// Last hotspot error text (shown in the overlay)
    pub hotspot_error: Option<String>,
    /// IPv4 addresses of the network interfaces (`(interface, address)`),
    /// refreshed while the overlay is open
    pub net_addresses: Vec<(String, String)>,
    net_addresses_at: Option<Instant>,
    /// `jack_connect` program (tests override it); `jack_disconnect` is
    /// looked up next to it (or `QZN3T_JACK_DISCONNECT`)
    pub jack_connect: String,
    pub jack_disconnect: String,
    /// The headphones-mode JACK link is being (dis)connected
    headphones_pending: Option<Receiver<bool>>,
    /// True while the headphones link is being changed
    pub headphones_busy: bool,
    /// Last headphones link failure (shown in the overlay)
    pub headphones_error: Option<String>,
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
            nmcli: std::env::var("QZN3T_NMCLI")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "nmcli".to_string()),
            hotspot_pending: None,
            hotspot_prev: false,
            hotspot_busy: false,
            hotspot_ok: None,
            hotspot_error: None,
            net_addresses: Vec::new(),
            net_addresses_at: None,
            jack_connect: std::env::var("QZN3T_JACK_CONNECT")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "jack_connect".to_string()),
            jack_disconnect: std::env::var("QZN3T_JACK_DISCONNECT")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "jack_disconnect".to_string()),
            headphones_pending: None,
            headphones_busy: false,
            headphones_error: None,
        }
    }

    /// Connect or disconnect the mixer's output to/from the second playback
    /// channel (`system:playback_2`).  The first channel
    /// (`qzn3t_mixer:output_1 -> system:playback_1`) is wired by `cfgEffects`
    /// and stays; headphones mode only adds/removes the link to channel 2 so
    /// the mono mixer signal is heard in both ears.
    ///
    /// `jack_connect` / `jack_disconnect` are small command-line clients
    /// (no libjack dependency in the GUI).  Returns true when the link is in
    /// the requested state (a `jack_disconnect` of a link that was already
    /// gone is fine — `jack_disconnect` exits 1 with "already disconnected?"
    /// in that case).
    fn run_headphones_link(program: &str, second_program: &str, on: bool) -> Result<bool, String> {
        let (cmd, args): (&str, [&str; 2]) = if on {
            (program, [HEADPHONES_SOURCE, HEADPHONES_SECOND])
        } else {
            (second_program, [HEADPHONES_SOURCE, HEADPHONES_SECOND])
        };
        let output = std::process::Command::new(cmd)
            .args(args)
            .output()
            .map_err(|e| format!("cannot run {cmd}: {e}"))?;
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if output.status.success() {
            return Ok(true);
        }
        if !on && (err.contains("already disconnected") || out.contains("already disconnected")) {
            return Ok(true);
        }
        let msg = if err.is_empty() { out } else { err };
        Err(if msg.is_empty() {
            format!("{cmd} failed ({})", output.status)
        } else {
            msg
        })
    }

    /// Turn headphones mode on (mixer output also to `system:playback_2`)
    /// or off.  Saves the choice in `.settings` and updates the JACK graph
    /// on a worker thread (see `headphones_busy` / `headphones_error`).
    pub fn set_headphones(&mut self, on: bool) {
        if self.headphones_busy {
            return;
        }
        if self.settings.headphones != on {
            self.settings.headphones = on;
            self.settings.save(&self.pedal_dir);
        }
        self.start_headphones_link(on);
    }

    /// Re-apply the saved headphones setting (start-up and after a mode
    /// switch that restarted the mixer, which drops the link)
    pub fn apply_saved_headphones(&mut self) {
        if self.settings.headphones && !self.headphones_busy && self.headphones_pending.is_none() {
            self.start_headphones_link(true);
        }
    }

    fn start_headphones_link(&mut self, on: bool) {
        let connect = self.jack_connect.clone();
        let disconnect = self.jack_disconnect.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let ok = match Self::run_headphones_link(&connect, &disconnect, on) {
                Ok(ok) => ok,
                Err(e) => {
                    eprintln!("Error qzn3t_gui: headphones link: {e}");
                    false
                }
            };
            let _ = tx.send(ok);
        });
        self.headphones_pending = Some(rx);
        self.headphones_busy = true;
        self.headphones_error = None;
    }

    /// Wait for the headphones link worker (tests); returns its result
    pub fn wait_headphones(&mut self) -> Option<bool> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.headphones_busy && Instant::now() < deadline {
            self.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        self.poll();
        Some(self.headphones_error.is_none() && self.settings.headphones)
    }

    /// Re-read the interface IP addresses when they are stale (every
    /// `NET_ADDRESS_REFRESH` while the settings overlay is open)
    fn refresh_net_addresses(&mut self, now: Instant) {
        let due = self
            .net_addresses_at
            .map(|at| now.duration_since(at) >= NET_ADDRESS_REFRESH)
            .unwrap_or(true);
        if due {
            self.net_addresses = network_addresses();
            self.net_addresses_at = Some(now);
        }
    }

    /// Start the hotspot command in the background
    ///
    /// Enabling updates the `120Pedal` NetworkManager profile (SSID fixed,
    /// WPA2 passphrase from settings) and brings it up on `wlan0`; disabling
    /// brings it down.  `nmcli` is run through `sudo -n` because the GUI
    /// runs as a user service.
    fn run_hotspot(&mut self, enable: bool) {
        let nmcli = self.nmcli.clone();
        let password = self.settings.hotspot_password.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let ok = hotspot_command(&nmcli, enable, &password);
            let _ = tx.send(ok);
        });
        self.hotspot_pending = Some(rx);
        self.hotspot_busy = true;
        self.hotspot_ok = None;
        self.hotspot_error = None;
    }

    /// Run one `nmcli` invocation (through `sudo -n`), returning its exit
    /// status and trimmed output
    fn run_nmcli(nmcli: &str, args: &[&str]) -> Result<(bool, String), String> {
        let output = std::process::Command::new("sudo")
            .arg("-n")
            .arg(nmcli)
            .args(args)
            .output()
            .map_err(|e| format!("cannot run sudo -n {nmcli}: {e}"))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout).trim(),
            if output.stderr.is_empty() {
                String::new()
            } else {
                format!(" {}", String::from_utf8_lossy(&output.stderr).trim())
            }
        );
        Ok((output.status.success(), text))
    }

    /// Turn the Wi-Fi hotspot on or off.  Validates the password and
    /// remembers the choice in `.settings`; the `nmcli` work runs on a
    /// worker thread (see `hotspot_busy`/`hotspot_ok`/`hotspot_error`).
    pub fn set_hotspot(&mut self, enable: bool) {
        if self.hotspot_busy {
            return;
        }
        if enable && !valid_hotspot_password(&self.settings.hotspot_password) {
            self.hotspot_error = Some(format!(
                "password must be {PASSWORD_MIN}..={PASSWORD_MAX} characters"
            ));
            self.hotspot_ok = Some(false);
            return;
        }
        self.hotspot_prev = self.settings.hotspot;
        if self.settings.hotspot != enable {
            self.settings.hotspot = enable;
            self.settings.save(&self.pedal_dir);
        }
        self.run_hotspot(enable);
    }

    /// Start the hotspot at start-up when `.settings` says it should be on
    pub fn apply_saved_hotspot(&mut self) {
        if self.settings.hotspot && !self.hotspot_busy && self.hotspot_pending.is_none() {
            self.hotspot_prev = false;
            self.run_hotspot(true);
        }
    }

    /// Change the hotspot password and save it (the hotspot is restarted
    /// with the new passphrase when it is on)
    pub fn set_hotspot_password(&mut self, password: String) -> Result<(), String> {
        if !valid_hotspot_password(&password) {
            return Err(format!(
                "password must be {PASSWORD_MIN}..={PASSWORD_MAX} characters"
            ));
        }
        if self.settings.hotspot_password == password {
            return Ok(());
        }
        self.settings.hotspot_password = password;
        self.settings.save(&self.pedal_dir);
        if self.settings.hotspot && !self.hotspot_busy {
            self.hotspot_prev = true;
            self.run_hotspot(true);
        }
        Ok(())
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
        if open {
            // Show the current addresses immediately on open
            self.refresh_net_addresses(Instant::now());
        }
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
        crate::send_f32_osc(&self.osc, &format!("/M/{value}"), value);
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

    /// Poll the background restart and hotspot commands; returns true if
    /// the state changed
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if self.open {
            self.refresh_net_addresses(Instant::now());
        }
        if let Some(rx) = self.hotspot_pending.take() {
            match rx.try_recv() {
                Ok(ok) => {
                    self.hotspot_busy = false;
                    self.hotspot_ok = Some(ok);
                    if !ok {
                        // The toggle follows what is actually running
                        if self.settings.hotspot != self.hotspot_prev {
                            self.settings.hotspot = self.hotspot_prev;
                            self.settings.save(&self.pedal_dir);
                        }
                        if self.hotspot_error.is_none() {
                            self.hotspot_error = Some(if self.hotspot_prev {
                                "could not stop the hotspot".to_string()
                            } else {
                                "could not start the hotspot".to_string()
                            });
                        }
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => self.hotspot_pending = Some(rx),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.hotspot_busy = false;
                    self.hotspot_ok = Some(false);
                    self.hotspot_error = Some("hotspot command stopped".to_string());
                    changed = true;
                }
            }
        }
        if let Some(rx) = self.headphones_pending.take() {
            match rx.try_recv() {
                Ok(ok) => {
                    self.headphones_busy = false;
                    self.headphones_error = if ok {
                        None
                    } else {
                        Some(if self.settings.headphones {
                            "could not connect headphone channel".to_string()
                        } else {
                            "could not disconnect headphone channel".to_string()
                        })
                    };
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => self.headphones_pending = Some(rx),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.headphones_busy = false;
                    self.headphones_error = Some("headphones command stopped".to_string());
                    changed = true;
                }
            }
        }
        if !self.restart_busy {
            return changed;
        }
        let Some(rx) = self.restart_pending.take() else {
            return changed;
        };
        match rx.try_recv() {
            Ok(ok) => {
                self.restart_busy = false;
                self.restart_ok = Some(ok);
                changed = true;
            }
            Err(mpsc::TryRecvError::Empty) => self.restart_pending = Some(rx),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.restart_busy = false;
                self.restart_ok = Some(false);
                changed = true;
            }
        }
        changed
    }
}

/// IPv4 addresses of the network interfaces as `(interface, address)`,
/// loopback excluded, interfaces without an address skipped, sorted by name.
/// Runs `ip -4 -o addr show` (no extra crates needed).
pub fn network_addresses() -> Vec<(String, String)> {
    let output = match std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
    {
        Ok(o) if o.status.success() => o,
        Ok(_) => return Vec::new(),
        Err(_) => return Vec::new(),
    };
    parse_ip_addr(&String::from_utf8_lossy(&output.stdout))
}

/// Parse `ip -4 -o addr show` output lines like
/// `2: eth0    inet 192.168.1.116/24 brd ... scope ... eth0\ ...`
pub fn parse_ip_addr(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        // "<index>: <iface>    inet <addr>/<prefix> ..."
        let Some((idx_part, rest)) = line.split_once(':') else {
            continue;
        };
        if idx_part.trim().parse::<u32>().is_err() {
            continue;
        }
        let mut fields = rest.split_whitespace();
        let Some(iface) = fields.next() else {
            continue;
        };
        // `eth0@if12` in containers: keep the interface name proper
        let iface = iface.split('@').next().unwrap_or(iface);
        if iface == "lo" {
            continue;
        }
        let Some(kind) = fields.next() else {
            continue;
        };
        if kind != "inet" {
            continue;
        }
        let Some(cidr) = fields.next() else {
            continue;
        };
        let addr = cidr.split('/').next().unwrap_or("").to_string();
        if addr.is_empty() {
            continue;
        }
        if !out.iter().any(|(n, _)| n == iface) {
            out.push((iface.to_string(), addr));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Start or stop the `120Pedal` hotspot with `nmcli` (runs on a worker
/// thread).  Enabling creates or updates the profile (SSID fixed, WPA2
/// passphrase, `wlan0`, shared IPv4) and brings it up; disabling brings the
/// profile down.
pub fn hotspot_command(nmcli: &str, enable: bool, password: &str) -> bool {
    let run = |args: &[&str]| -> Result<(bool, String), String> {
        SettingsState::run_nmcli(nmcli, args)
    };
    if !enable {
        // `-w 30`: deactivating an AP can take longer than nmcli's 10 s default
        let (ok, out) = match run(&["-w", "30", "connection", "down", HOTSPOT_CONNECTION]) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Error qzn3t_gui: hotspot: {e}");
                return false;
            }
        };
        if !ok {
            eprintln!("Error qzn3t_gui: hotspot down failed: {out}");
        }
        return ok;
    }
    // Create (or update) the connection profile: SSID `120Pedal`, WPA2 PSK
    let has_profile = match run(&["-t", "-f", "NAME", "connection", "show"]) {
        Ok((ok, out)) => ok && out.lines().any(|l| l.trim() == HOTSPOT_CONNECTION),
        Err(e) => {
            eprintln!("Error qzn3t_gui: hotspot: {e}");
            return false;
        }
    };
    let setup: Vec<&str> = if has_profile {
        vec![
            "connection",
            "modify",
            HOTSPOT_CONNECTION,
            "802-11-wireless.ssid",
            HOTSPOT_SSID,
            "802-11-wireless-security.key-mgmt",
            "wpa-psk",
            "802-11-wireless-security.psk",
            password,
            "ipv4.method",
            "shared",
        ]
    } else {
        vec![
            "connection",
            "add",
            "type",
            "wifi",
            "con-name",
            HOTSPOT_CONNECTION,
            "ifname",
            "wlan0",
            "autoconnect",
            "no",
            "802-11-wireless.mode",
            "ap",
            "802-11-wireless.band",
            "bg",
            "802-11-wireless.ssid",
            HOTSPOT_SSID,
            "802-11-wireless-security.key-mgmt",
            "wpa-psk",
            "802-11-wireless-security.psk",
            password,
            "ipv4.method",
            "shared",
        ]
    };
    match run(&setup) {
        Ok((true, _)) => {}
        Ok((false, out)) => {
            eprintln!("Error qzn3t_gui: hotspot profile setup failed: {out}");
            return false;
        }
        Err(e) => {
            eprintln!("Error qzn3t_gui: hotspot: {e}");
            return false;
        }
    }
    match run(&["-w", "30", "connection", "up", HOTSPOT_CONNECTION]) {
        Ok((ok, out)) => {
            if !ok {
                eprintln!("Error qzn3t_gui: hotspot up failed: {out}");
            }
            ok
        }
        Err(e) => {
            eprintln!("Error qzn3t_gui: hotspot: {e}");
            false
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

/// Geometry of the on-screen keyboard for the hotspot password
struct PasswordKeyboard {
    panel: RectF,
    title: RectF,
    field: RectF,
    keys: Vec<(char, RectF)>,
    backspace: RectF,
    cancel: RectF,
    ok: RectF,
}

/// Which control inside the overlay is being touched
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    MasterSlider,
    BrightnessSlider,
    TunerToggle,
    HeadphonesToggle,
    HotspotToggle,
    HotspotPassword,
    Restart,
    Close,
    /// Key of the on-screen keyboard for the hotspot password
    PasswordKey(usize),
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
    headphones_label: RectF,
    headphones_toggle: RectF,
    hotspot_label: RectF,
    hotspot_toggle: RectF,
    hotspot_status: RectF,
    hotspot_password: RectF,
    /// "Network" label and the area listing interface IP addresses
    network_label: RectF,
    network_list: RectF,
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
    /// Hotspot password being edited: `None` when the keyboard is closed
    pub password_buf: Option<String>,
    /// Error from the last password attempt (shown under the field)
    pub password_error: Option<String>,
}

impl SettingsOverlay {
    pub fn new(bounds: RectF, state: Arc<Mutex<SettingsState>>) -> Self {
        Self {
            bounds,
            state,
            active: None,
            password_buf: None,
            password_error: None,
        }
    }

    /// On-screen keyboard layout for the password prompt: the key rects with
    /// their characters, plus OK / Cancel / Backspace buttons
    fn password_keyboard(&self, theme: &Theme) -> PasswordKeyboard {
        let b = self.bounds;
        let w = (b.w * 0.66).min(theme.px(900.0)).max(340.0);
        let h = (b.h * 0.82).min(theme.px(560.0)).max(280.0);
        let panel = RectF::new(b.center_x() - w / 2.0, b.center_y() - h / 2.0, w, h);
        let inner = panel.inset(theme.px(20.0));
        let (title, rest) = inner.split_top(theme.px(40.0));
        let (field, rest) = rest.split_top(theme.px(48.0));
        let rest = RectF::new(rest.x, rest.y + theme.px(8.0), rest.w, rest.h - theme.px(8.0));
        let (keys_area, buttons) = rest.split_bottom(theme.px(56.0));
        let buttons = RectF::new(
            buttons.x,
            buttons.y - theme.px(6.0),
            buttons.w,
            theme.px(56.0),
        );
        let rows: Vec<&str> = vec![
            "abcdefghijklm",
            "nopqrstuvwxyz",
            "0123456789-_.",
            "!@#$%&*+=?,",
        ];
        let cols = 13usize;
        let gap = theme.px(4.0);
        let kh = (keys_area.h - gap * (rows.len() as f32 - 1.0)) / rows.len() as f32;
        let kw = (keys_area.w - gap * (cols as f32 - 1.0)) / cols as f32;
        let mut keys = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            for (c, ch) in row.chars().enumerate() {
                let rect = RectF::new(
                    keys_area.x + c as f32 * (kw + gap),
                    keys_area.y + r as f32 * (kh + gap),
                    kw,
                    kh,
                );
                keys.push((ch, rect));
            }
        }
        // Bottom buttons: Backspace (left), Cancel, OK (right)
        let (bs, rest) = buttons.split_left(theme.px(140.0));
        let (rest, ok) = rest.split_right(theme.px(130.0));
        let (cancel, _) = rest.split_right(theme.px(130.0));
        PasswordKeyboard {
            panel,
            title,
            field,
            keys,
            backspace: bs.inset_xy(theme.px(4.0), theme.px(4.0)),
            cancel: RectF::new(cancel.x + theme.px(4.0), cancel.y, cancel.w - theme.px(4.0), cancel.h).inset_xy(0.0, theme.px(4.0)),
            ok: RectF::new(ok.x + theme.px(4.0), ok.y, ok.w - theme.px(4.0), ok.h).inset_xy(0.0, theme.px(4.0)),
        }
    }

    fn press_password_key(&mut self, theme: &Theme, x: f32, y: f32) {
        let kb = self.password_keyboard(theme);
        if kb.ok.contains(x, y) {
            let pw = self.password_buf.clone().unwrap_or_default();
            let result = self.state.lock().unwrap().set_hotspot_password(pw);
            match result {
                Ok(()) => {
                    self.password_buf = None;
                    self.password_error = None;
                }
                Err(e) => self.password_error = Some(e),
            }
            return;
        }
        if kb.cancel.contains(x, y) {
            self.password_buf = None;
            self.password_error = None;
            return;
        }
        if kb.backspace.contains(x, y) {
            if let Some(buf) = &mut self.password_buf {
                buf.pop();
            }
            return;
        }
        for (ch, rect) in &kb.keys {
            if rect.contains(x, y) {
                if let Some(buf) = &mut self.password_buf
                    && buf.chars().count() < PASSWORD_MAX
                {
                    buf.push(*ch);
                }
                return;
            }
        }
    }

    fn controls(&self, theme: &Theme) -> Controls {
        let w = (theme.width as f32 * 0.62).min(theme.px(820.0)).max(300.0);
        let h = (theme.height as f32 * 0.86).min(theme.px(600.0)).max(260.0);
        let b = self.bounds;
        let panel = RectF::new(b.center_x() - w / 2.0, b.center_y() - h / 2.0, w, h);
        let inner = panel.inset(theme.px(28.0));
        let (title, rest) = inner.split_top(theme.px(46.0));
        let gap = theme.px(8.0);
        let row_h = theme.px(54.0);
        let next_row = |rest: RectF| -> RectF {
            RectF::new(rest.x, rest.y + gap, rest.w, rest.h - gap)
        };

        // Master volume
        let (master_row, rest) = rest.split_top(row_h);
        let (master_label, master_right) = master_row.split_left(theme.px(170.0));
        let (master_slider, master_value) = master_right.split_right(theme.px(84.0));
        let master_slider = master_slider.inset_xy(theme.px(10.0), theme.px(18.0));

        // Screen brightness (same layout as master volume)
        let rest = next_row(rest);
        let (brightness_row, rest) = rest.split_top(row_h);
        let (brightness_label, brightness_right) = brightness_row.split_left(theme.px(170.0));
        let (brightness_slider, brightness_value) = brightness_right.split_right(theme.px(84.0));
        let brightness_slider = brightness_slider.inset_xy(theme.px(10.0), theme.px(18.0));

        // Tuner toggle
        let rest = next_row(rest);
        let (tuner_row, rest) = rest.split_top(row_h);
        let (tuner_label, tuner_right) = tuner_row.split_left(theme.px(170.0));
        let toggle_w = theme.px(84.0);
        let toggle_h = theme.px(38.0);
        let tuner_toggle = RectF::new(
            tuner_right.x,
            tuner_row.center_y() - toggle_h / 2.0,
            toggle_w,
            toggle_h,
        );

        // Headphones toggle: send the mixer output to both playback channels
        // (label with a headphones icon | toggle ON/OFF)
        let rest = next_row(rest);
        let (headphones_row, rest) = rest.split_top(row_h);
        let (headphones_label, headphones_right) = headphones_row.split_left(theme.px(170.0));
        let headphones_toggle = RectF::new(
            headphones_right.x,
            headphones_row.center_y() - toggle_h / 2.0,
            toggle_w,
            toggle_h,
        );

        // Hotspot toggle: label | toggle ON/OFF | SSID + password (tap to
        // edit the password)
        let rest = next_row(rest);
        let (hotspot_row, rest) = rest.split_top(row_h);
        let (hotspot_label, hotspot_right) = hotspot_row.split_left(theme.px(170.0));
        let hotspot_toggle = RectF::new(
            hotspot_right.x,
            hotspot_row.center_y() - toggle_h / 2.0,
            toggle_w,
            toggle_h,
        );
        let (hotspot_state, hotspot_info) = hotspot_right.split_left(theme.px(116.0));
        let _ = hotspot_state;
        let info_x = hotspot_info.x.max(hotspot_toggle.right() + theme.px(60.0));
        let info_w = (hotspot_row.right() - info_x).max(0.0);
        let hotspot_status = RectF::new(
            info_x,
            hotspot_row.y + theme.px(2.0),
            info_w,
            hotspot_row.h * 0.48,
        );
        let hotspot_password = RectF::new(
            info_x,
            hotspot_row.y + hotspot_row.h * 0.50,
            info_w,
            hotspot_row.h * 0.46,
        );

        // Network interface IP addresses (two lines high when needed)
        let rest = next_row(rest);
        let (network_row, rest) = rest.split_top(row_h);
        let (network_label, network_list) = network_row.split_left(theme.px(170.0));

        // Restart MIDI driver
        let rest = next_row(rest);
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
            headphones_label,
            headphones_toggle,
            hotspot_label,
            hotspot_toggle,
            hotspot_status,
            hotspot_password,
            network_label,
            network_list,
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
        } else if c.headphones_toggle.expand(theme.px(8.0)).contains(x, y) {
            Some(Part::HeadphonesToggle)
        } else if c.hotspot_toggle.expand(theme.px(8.0)).contains(x, y) {
            Some(Part::HotspotToggle)
        } else if c.hotspot_password.expand(theme.px(4.0)).contains(x, y) {
            Some(Part::HotspotPassword)
        } else if c.restart_btn.contains(x, y) {
            Some(Part::Restart)
        } else if c.close_btn.contains(x, y) {
            Some(Part::Close)
        } else {
            None
        }
    }

    fn paint_password_keyboard(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        canvas.fill(b, [0x08, 0x09, 0x0c, 0xff]);
        let kb = self.password_keyboard(&theme);
        canvas.fill_rounded(kb.panel, theme.radius(), BAR_BG);
        canvas.stroke_rounded(kb.panel, theme.radius(), BORDER);
        canvas.text(
            "HOTSPOT PASSWORD",
            kb.title,
            FONT_SANS_BOLD,
            theme.font_heading(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        // The field shows the password in clear while it is being typed
        canvas.fill_rounded(kb.field, theme.radius() * 0.8, RECESSED);
        canvas.stroke_rounded(kb.field, theme.radius() * 0.8, ACCENT);
        let shown = self.password_buf.clone().unwrap_or_default();
        let shown = if shown.is_empty() {
            format!("{PASSWORD_MIN}..={PASSWORD_MAX} characters")
        } else {
            shown
        };
        canvas.text(
            &shown,
            kb.field.inset_xy(theme.px(12.0), 0.0),
            FONT_SANS_BOLD,
            theme.font_body(),
            if self.password_buf.as_deref().unwrap_or("").is_empty() {
                TEXT_DIM
            } else {
                TEXT
            },
            Align::Left,
            VAlign::Middle,
        );
        if let Some(err) = &self.password_error {
            canvas.text(
                err,
                RectF::new(
                    kb.field.x,
                    kb.field.bottom() + theme.px(2.0),
                    kb.field.w,
                    theme.px(16.0),
                ),
                FONT_SANS,
                theme.px(12.0),
                WARN,
                Align::Left,
                VAlign::Top,
            );
        }
        for (ch, rect) in &kb.keys {
            canvas.fill_rounded(*rect, theme.radius() * 0.6, BUTTON);
            canvas.stroke_rounded(*rect, theme.radius() * 0.6, BORDER);
            canvas.text(
                &ch.to_string(),
                *rect,
                FONT_SANS_BOLD,
                theme.font_body(),
                TEXT,
                Align::Center,
                VAlign::Middle,
            );
        }
        for (rect, label, bg) in [
            (kb.backspace, "DEL", BUTTON),
            (kb.cancel, "CANCEL", BUTTON),
            (kb.ok, "OK", GOOD),
        ] {
            canvas.fill_rounded(rect, theme.radius() * 0.8, bg);
            if bg == BUTTON {
                canvas.stroke_rounded(rect, theme.radius() * 0.8, BORDER);
            }
            canvas.text(
                label,
                rect,
                FONT_SANS_BOLD,
                theme.font_small(),
                if bg == GOOD { TEXT_ON_ACCENT } else { TEXT },
                Align::Center,
                VAlign::Middle,
            );
        }
    }
}

/// Draw a headphones symbol inside `rect`: a headband arc with two ear cups
/// below its ends (drawn with lines / filled rounded rects / circles)
fn paint_headphones_icon(canvas: &mut Canvas, rect: RectF, colour: Colour, on: bool) {
    let theme = canvas.theme();
    let cx = rect.center_x();
    let cy = rect.center_y();
    let r = rect.h.min(rect.w) * 0.36;
    let width = theme.px(3.5);
    // Headband: upper half circle from the left to the right side
    let steps = 18;
    let mut prev: Option<(f32, f32)> = None;
    for i in 0..=steps {
        let a = std::f32::consts::PI + i as f32 * std::f32::consts::PI / steps as f32;
        let p = (cx + a.cos() * r, cy + a.sin() * r);
        if let Some(q) = prev {
            canvas.line(q.0, q.1, p.0, p.1, width, colour);
        }
        prev = Some(p);
    }
    // Ear cups: small rounded rectangles at the bottom of each side
    let cup_w = (r * 0.50).max(theme.px(6.0));
    let cup_h = (r * 0.80).max(theme.px(10.0));
    let top = cy + r * 0.22;
    let left = RectF::new(cx - r - cup_w * 0.5, top, cup_w, cup_h);
    let right = RectF::new(cx + r - cup_w * 0.5, top, cup_w, cup_h);
    canvas.fill_rounded(left, cup_w * 0.45, colour);
    canvas.fill_rounded(right, cup_w * 0.45, colour);
    // A small "sound" dot in each cup when on (the cups read as hollow otherwise)
    if on {
        canvas.fill_circle(left.center_x(), left.center_y(), cup_w * 0.18, TEXT_ON_ACCENT);
        canvas.fill_circle(right.center_x(), right.center_y(), cup_w * 0.18, TEXT_ON_ACCENT);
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
        // While the password keyboard is open it owns all input
        if self.password_buf.is_some() {
            if event.kind == MouseEventType::Down {
                self.press_password_key(&theme, event.x, event.y);
            }
            return;
        }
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
                    Some(Part::HeadphonesToggle) => {
                        let mut st = self.state.lock().unwrap();
                        let on = st.settings.headphones;
                        st.set_headphones(!on);
                    }
                    Some(Part::HotspotToggle) => {
                        let mut st = self.state.lock().unwrap();
                        let on = st.settings.hotspot;
                        st.set_hotspot(!on);
                    }
                    Some(Part::HotspotPassword) => {
                        let pw = self.state.lock().unwrap().settings.hotspot_password.clone();
                        self.password_buf = Some(pw);
                        self.password_error = None;
                    }
                    Some(Part::Restart) => {
                        self.state.lock().unwrap().start_restart();
                    }
                    Some(Part::PasswordKey(_)) | Some(Part::Close) | None => {}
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
        let mut st = self.state.lock().unwrap();
        if !st.is_open() {
            // Closed from outside (e.g. the top-bar RESTART button): drop
            // any half-open password keyboard so the next open starts clean
            if self.password_buf.is_some() {
                self.password_buf = None;
                self.password_error = None;
            }
            self.active = None;
        }
        st.poll()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        if self.password_buf.is_some() {
            self.paint_password_keyboard(canvas);
            return;
        }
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

        // Headphones toggle: a headphones icon + label, the switch, ON/OFF
        // (and a short description of what it does)
        {
            let h_on = st.settings.headphones;
            let label = c.headphones_label;
            let icon_w = theme.px(30.0);
            let icon = RectF::new(label.x, label.center_y() - icon_w / 2.0, icon_w, icon_w);
            paint_headphones_icon(canvas, icon, if h_on { TEXT } else { TEXT_DIM }, h_on);
            let text_rect = RectF::new(icon.right() + theme.px(8.0), label.y, label.w - icon_w - theme.px(8.0), label.h);
            canvas.text(
                "Headphones",
                text_rect,
                FONT_SANS_BOLD,
                theme.font_body(),
                TEXT,
                Align::Left,
                VAlign::Middle,
            );
            let t = c.headphones_toggle;
            let tr = t.h / 2.0;
            let (bg, edge) = if st.headphones_busy {
                (BUTTON_PRESSED, BORDER)
            } else if h_on {
                (GOOD, BORDER)
            } else {
                (RECESSED, BORDER)
            };
            canvas.fill_rounded(t, tr, bg);
            canvas.stroke_rounded(t, tr, edge);
            let knob_x = if h_on { t.right() - tr } else { t.x + tr };
            canvas.fill_circle(knob_x, t.center_y(), tr - theme.px(5.0), TEXT);
            let state_label = RectF::new(t.right() + theme.px(14.0), t.y, theme.px(90.0), t.h);
            let (text, colour) = if st.headphones_busy {
                ("...", TEXT)
            } else if h_on {
                ("ON", TEXT)
            } else {
                ("OFF", TEXT_DIM)
            };
            canvas.text(text, state_label, FONT_SANS_BOLD, theme.font_body(), colour, Align::Left, VAlign::Middle);
            let info = RectF::new(t.right() + theme.px(70.0), t.y, (c.headphones_label.x + c.title.w - (t.right() + theme.px(70.0))).max(0.0), t.h);
            let hint = if let Some(err) = &st.headphones_error {
                (err.clone(), WARN)
            } else {
                ("output to both channels".to_string(), if h_on { TEXT } else { TEXT_DIM })
            };
            let shown = crate::editor::fit_text(canvas, &hint.0, &hint.0, FONT_SANS, theme.font_small(), info.w);
            canvas.text(&shown, info, FONT_SANS, theme.font_small(), hint.1, Align::Left, VAlign::Middle);
        }

        // Wi-Fi hotspot: toggle, state, SSID and the (masked) password
        canvas.text(
            "Hotspot",
            c.hotspot_label,
            FONT_SANS_BOLD,
            theme.font_body(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        {
            let t = c.hotspot_toggle;
            let on = st.settings.hotspot;
            let tr = t.h / 2.0;
            let (bg, edge) = if st.hotspot_busy {
                (BUTTON_PRESSED, BORDER)
            } else if on {
                (GOOD, BORDER)
            } else {
                (RECESSED, BORDER)
            };
            canvas.fill_rounded(t, tr, bg);
            canvas.stroke_rounded(t, tr, edge);
            let knob_x = if on { t.right() - tr } else { t.x + tr };
            canvas.fill_circle(knob_x, t.center_y(), tr - theme.px(5.0), TEXT);
            let state_label = RectF::new(t.right() + theme.px(10.0), t.y, theme.px(90.0), t.h);
            let (text, colour) = if st.hotspot_busy {
                ("...", TEXT)
            } else if on {
                ("ON", TEXT)
            } else {
                ("OFF", TEXT_DIM)
            };
            canvas.text(text, state_label, FONT_SANS_BOLD, theme.font_body(), colour, Align::Left, VAlign::Middle);
            // SSID on the first line, masked password on the second
            canvas.text(
                &format!("SSID {HOTSPOT_SSID}"),
                c.hotspot_status,
                FONT_SANS,
                theme.font_small(),
                if on { TEXT } else { TEXT_DIM },
                Align::Left,
                VAlign::Middle,
            );
            let pw = &st.settings.hotspot_password;
            let masked = "•".repeat(pw.chars().count());
            let pw_rect = c.hotspot_password;
            let edit_hint = crate::editor::fit_text(
                canvas,
                &format!("password {masked}  (tap to change)"),
                &format!("pw {masked}  (tap)"),
                FONT_SANS,
                theme.font_small(),
                pw_rect.w,
            );
            canvas.text(
                &edit_hint,
                pw_rect,
                FONT_SANS,
                theme.font_small(),
                if on { TEXT } else { TEXT_DIM },
                Align::Left,
                VAlign::Middle,
            );
            if let Some(ok) = st.hotspot_ok
                && !st.hotspot_busy
                && !ok
            {
                let msg = st
                    .hotspot_error
                    .clone()
                    .unwrap_or_else(|| "hotspot command failed".to_string());
                canvas.text(
                    &msg,
                    RectF::new(
                        c.restart_btn.x,
                        c.hotspot_toggle.bottom() + theme.px(2.0),
                        c.close_btn.x - c.restart_btn.x - theme.px(8.0),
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

        // Network interface IP addresses
        canvas.text(
            "Network",
            c.network_label,
            FONT_SANS_BOLD,
            theme.font_body(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        {
            let rect = c.network_list;
            if st.net_addresses.is_empty() {
                canvas.text(
                    "no IPv4 address",
                    rect,
                    FONT_SANS,
                    theme.font_small(),
                    TEXT_DIM,
                    Align::Left,
                    VAlign::Middle,
                );
            } else {
                // One line per interface, e.g. "eth0  192.168.1.116"; only
                // as many lines as fit in the row are shown
                let line_h = theme.px(16.0);
                let max_lines = ((rect.h / line_h).floor() as usize).max(1);
                let n = st.net_addresses.len();
                let shown = if max_lines < 2 {
                    n.min(max_lines)
                } else if n > max_lines {
                    max_lines - 1
                } else {
                    n
                };
                let name_w = theme.px(96.0);
                let start_y = rect.y + (rect.h - shown.max(1) as f32 * line_h) / 2.0;
                for (i, (iface, addr)) in st.net_addresses.iter().take(shown).enumerate() {
                    let y = start_y + i as f32 * line_h;
                    let name_rect = RectF::new(rect.x, y, name_w, line_h);
                    let addr_rect = RectF::new(rect.x + name_w, y, rect.w - name_w, line_h);
                    canvas.text(
                        iface,
                        name_rect,
                        FONT_SANS,
                        theme.font_small(),
                        TEXT_DIM,
                        Align::Left,
                        VAlign::Middle,
                    );
                    canvas.text(
                        addr,
                        addr_rect,
                        FONT_SANS_BOLD,
                        theme.font_small(),
                        TEXT,
                        Align::Left,
                        VAlign::Middle,
                    );
                }
                if n > shown {
                    let extra = n - shown;
                    let y = start_y + shown as f32 * line_h;
                    canvas.text(
                        &format!("+{extra} more"),
                        RectF::new(rect.x, y, rect.w, line_h),
                        FONT_SANS,
                        theme.font_small(),
                        TEXT_DIM,
                        Align::Left,
                        VAlign::Middle,
                    );
                }
            }
        }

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
        // Hotspot: off by default with the default SSID/password
        let s = parse_settings(r#"{"master":1,"hotspot":true,"hotspot_password":"my secret 1"}"#).unwrap();
        assert!(s.hotspot);
        assert_eq!(s.hotspot_password, "my secret 1");
        let s = parse_settings(r#"{"master":1,"hotspot_password":"abc,def\"ghi"}"#).unwrap();
        assert_eq!(s.hotspot_password, "abc,def\"ghi");
        assert!(!parse_settings(r#"{"master":1,"hotspot":true,"hotspot_password":"short"}"#).is_ok());
        assert!(!parse_settings(r#"{"master":1,"hotspot":1}"#).is_ok());
        // Brightness: optional percentage 1..=100
        let s = parse_settings(r#"{"master":0.8,"tuner_enabled":true,"brightness":50}"#).unwrap();
        assert_eq!(s.brightness, Some(50.0));
        assert_eq!(parse_settings(r#"{"master":1}"#).unwrap().brightness, None);
        assert!(parse_settings(r#"{"brightness":0}"#).is_err());
        assert!(parse_settings(r#"{"brightness":101}"#).is_err());
        assert!(parse_settings(r#"{"brightness":"high"}"#).is_err());
        // Headphones mode: off unless saved on
        assert!(!Settings::default().headphones);
        assert!(!parse_settings(r#"{"master":1}"#).unwrap().headphones);
        assert!(parse_settings(r#"{"master":1,"headphones":true}"#).unwrap().headphones);
        assert!(!parse_settings(r#"{"master":1,"headphones":false}"#).unwrap().headphones);
        assert!(parse_settings(r#"{"master":1,"headphones":1}"#).is_err());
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
            hotspot: true,
            hotspot_password: "s3cret-pass".to_string(),
            headphones: true,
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
                assert_eq!(m.addr, "/M/0.4");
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
            ..Settings::default()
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

    #[test]
    fn parses_ip_addr_output() {
        let text = "1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever\n\
                    2: eth0    inet 192.168.1.116/24 brd 192.168.1.255 scope global dynamic noprefixroute eth0\\       valid_lft 544sec preferred_lft 544sec\n\
                    3: wlan0@if5    inet 10.42.0.1/24 brd 10.42.0.255 scope global wlan0\\       valid_lft forever preferred_lft forever\n\
                    4: wlan1    inet6 fe80::1/64 scope link\n";
        let addrs = parse_ip_addr(text);
        assert_eq!(
            addrs,
            vec![
                ("eth0".to_string(), "192.168.1.116".to_string()),
                ("wlan0".to_string(), "10.42.0.1".to_string()),
            ]
        );
        assert!(parse_ip_addr("").is_empty());
    }

    #[test]
    fn hotspot_password_validation() {
        assert!(valid_hotspot_password("12345678"));
        assert!(valid_hotspot_password("a password with spaces"));
        assert!(!valid_hotspot_password("1234567"));
        assert!(!valid_hotspot_password(&"x".repeat(64)));
        assert!(!valid_hotspot_password("tab\there"));
        assert!(!valid_hotspot_password("new\nline"));
    }

    /// A fake `nmcli` script that logs its arguments and succeeds/fails on
    /// request
    fn fake_nmcli(dir: &Path, log: &Path, fail_on: Option<&str>) -> String {
        let script = dir.join("nmcli");
        let body = format!(
            "#!/bin/sh\necho \"$@\" >> {log}\ncase \"$*\" in\n  *{fail}*) echo \"error: boom\" >&2; exit 1 ;;\nesac\nexit 0\n",
            log = log.display(),
            fail = fail_on.unwrap_or("__never_fail__"),
        );
        std::fs::write(&script, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The GUI runs nmcli through `sudo -n`; point a fake sudo at the
        // script's directory by making `sudo` a script that drops `-n` and
        // runs the command with the fake nmcli first on PATH
        script.to_string_lossy().into_owned()
    }

    fn wait_hotspot(st: &mut SettingsState) {
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while st.hotspot_busy && Instant::now() < deadline {
            st.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        st.poll();
    }

    #[test]
    fn hotspot_toggle_runs_nmcli_and_persists() {
        let dir = temp_dir("hotspot");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let log = dir.join("nmcli.log");
        let _ = std::fs::remove_file(&log);
        // Fake nmcli: any command succeeds except "connection up" to test
        // the success path here
        let fake = fake_nmcli(&dir, &log, None);
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner);
        st.nmcli = fake;
        assert!(!st.settings.hotspot);
        st.set_hotspot(true);
        assert!(st.hotspot_busy);
        assert!(st.settings.hotspot);
        assert!(Settings::load(&dir).hotspot);
        wait_hotspot(&mut st);
        assert_eq!(st.hotspot_ok, Some(true), "{:?}", st.hotspot_error);
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("connection add type wifi con-name 120Pedal"), "{logged}");
        assert!(logged.contains("802-11-wireless.ssid 120Pedal"), "{logged}");
        assert!(logged.contains("802-11-wireless-security.psk 120pedal"), "{logged}");
        assert!(logged.contains("connection up 120Pedal"), "{logged}");
        // Off: brings the profile down
        let _ = std::fs::remove_file(&log);
        st.set_hotspot(false);
        wait_hotspot(&mut st);
        assert_eq!(st.hotspot_ok, Some(true));
        assert!(!st.settings.hotspot);
        assert!(std::fs::read_to_string(&log).unwrap().contains("connection down 120Pedal"));
        // A failing command reverts the toggle and reports the error
        let fake_fail = fake_nmcli(&dir, &log, Some("connection up"));
        st.nmcli = fake_fail;
        st.set_hotspot(true);
        wait_hotspot(&mut st);
        assert_eq!(st.hotspot_ok, Some(false));
        assert!(!st.settings.hotspot, "toggle reverted");
        assert!(!Settings::load(&dir).hotspot);
        assert!(st.hotspot_error.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotspot_password_change_saves_and_is_validated() {
        let dir = temp_dir("hotspotpw");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let log = dir.join("nmcli.log");
        let _ = std::fs::remove_file(&log);
        let fake = fake_nmcli(&dir, &log, None);
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner);
        st.nmcli = fake;
        assert!(st.set_hotspot_password("short".into()).is_err());
        assert_eq!(st.settings.hotspot_password, HOTSPOT_DEFAULT_PASSWORD);
        st.set_hotspot_password("newpass-123".into()).unwrap();
        assert_eq!(Settings::load(&dir).hotspot_password, "newpass-123");
        // Changing the password while the hotspot is on restarts it with
        // the new passphrase
        st.set_hotspot(true);
        wait_hotspot(&mut st);
        let _ = std::fs::remove_file(&log);
        st.set_hotspot_password("another-pass".into()).unwrap();
        wait_hotspot(&mut st);
        let logged = std::fs::read_to_string(&log).unwrap();
        // The fake nmcli reports no existing profile, so the profile is
        // (re)created with the new passphrase and brought up
        assert!(logged.contains("802-11-wireless.ssid 120Pedal"), "{logged}");
        assert!(logged.contains("802-11-wireless-security.psk another-pass"), "{logged}");
        assert!(logged.contains("connection up 120Pedal"), "{logged}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotspot_password_keyboard_edits_and_saves() {
        let dir = temp_dir("hotspotkb");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let state = Arc::new(Mutex::new(SettingsState::new(
            dir.clone(),
            osc,
            "/bin/true".into(),
            tuner,
        )));
        state.lock().unwrap().set_open(true);
        let bounds = RectF::new(0.0, 0.0, 1280.0, 640.0);
        let theme = Theme::new(1280, 640);
        let mut ov = SettingsOverlay::new(bounds, state.clone());
        let c = ov.controls(&theme);
        // Tap the password line: the keyboard opens with the current value
        let p = c.hotspot_password;
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: p.center_x(), y: p.center_y() });
        assert_eq!(ov.password_buf.as_deref(), Some(HOTSPOT_DEFAULT_PASSWORD));
        // Clear it with backspace and type a new password (keys 'a', 'b', ...)
        let kb = ov.password_keyboard(&theme);
        for _ in 0..HOTSPOT_DEFAULT_PASSWORD.len() {
            let b = kb.backspace;
            ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: b.center_x(), y: b.center_y() });
        }
        assert_eq!(ov.password_buf.as_deref(), Some(""));
        for ch in "abcdefgh".chars() {
            let (_, r) = kb.keys.iter().find(|(c, _)| *c == ch).unwrap();
            ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: r.center_x(), y: r.center_y() });
        }
        assert_eq!(ov.password_buf.as_deref(), Some("abcdefgh"));
        // OK saves
        let ok = kb.ok;
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: ok.center_x(), y: ok.center_y() });
        assert!(ov.password_buf.is_none());
        assert_eq!(state.lock().unwrap().settings.hotspot_password, "abcdefgh");
        assert_eq!(Settings::load(&dir).hotspot_password, "abcdefgh");
        // A too-short password is refused and the keyboard stays open
        let p = c.hotspot_password;
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: p.center_x(), y: p.center_y() });
        for _ in 0..3 {
            ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: kb.backspace.center_x(), y: kb.backspace.center_y() });
        }
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: ok.center_x(), y: ok.center_y() });
        assert!(ov.password_buf.is_some());
        assert!(ov.password_error.is_some());
        assert_eq!(state.lock().unwrap().settings.hotspot_password, "abcdefgh");
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: kb.cancel.center_x(), y: kb.cancel.center_y() });
        assert!(ov.password_buf.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotspot_toggle_pointer_tap_switches_setting() {
        let dir = temp_dir("hotspotptr");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let log = dir.join("nmcli.log");
        let fake = fake_nmcli(&dir, &log, None);
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner);
        st.nmcli = fake;
        let state = Arc::new(Mutex::new(st));
        let bounds = RectF::new(0.0, 0.0, 1280.0, 640.0);
        let theme = Theme::new(1280, 640);
        let mut ov = SettingsOverlay::new(bounds, state.clone());
        let c = ov.controls(&theme);
        let t = c.hotspot_toggle;
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: t.center_x(), y: t.center_y() });
        assert!(state.lock().unwrap().settings.hotspot);
        assert!(state.lock().unwrap().hotspot_busy);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fake `jack_connect` / `jack_disconnect`: append their arguments to a
    /// log (and optionally exit non-zero on connect)
    fn fake_jack(dir: &Path, log: &Path, fail_connect: bool) -> (String, String) {
        let connect = dir.join("jack_connect");
        let disconnect = dir.join("jack_disconnect");
        std::fs::write(
            &connect,
            format!(
                "#!/bin/sh\necho \"connect $*\" >> {log}\n{fail}\nexit 0\n",
                log = log.display(),
                fail = if fail_connect { "echo \"could not connect\" >&2; exit 1" } else { ":" },
            ),
        )
        .unwrap();
        std::fs::write(
            &disconnect,
            format!(
                "#!/bin/sh\necho \"disconnect $*\" >> {log}\ncase \"$*\" in *already*) exit 0 ;; esac\nexit 0\n",
                log = log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&connect, &disconnect] {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        (
            connect.to_string_lossy().into_owned(),
            disconnect.to_string_lossy().into_owned(),
        )
    }

    #[test]
    fn headphones_toggle_links_both_channels_and_persists() {
        let dir = temp_dir("headphones");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let log = dir.join("jack.log");
        let (jc, jd) = fake_jack(&dir, &log, false);
        let mut st = SettingsState::new(dir.clone(), osc.clone(), "/bin/true".into(), tuner.clone());
        st.jack_connect = jc.clone();
        st.jack_disconnect = jd.clone();
        assert!(!st.settings.headphones);

        // On: connects the mixer output to the second playback channel and
        // saves the setting
        st.set_headphones(true);
        assert!(st.settings.headphones);
        assert!(st.headphones_busy);
        assert!(Settings::load(&dir).headphones, "saved in .settings");
        assert_eq!(st.wait_headphones(), Some(true));
        assert!(st.headphones_error.is_none(), "{:?}", st.headphones_error);
        let logged = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            logged.trim(),
            format!("connect {HEADPHONES_SOURCE} {HEADPHONES_SECOND}"),
            "{logged}"
        );

        // Off: disconnects it and saves the setting
        st.set_headphones(false);
        assert!(!st.settings.headphones);
        assert!(!Settings::load(&dir).headphones);
        assert_eq!(st.wait_headphones(), Some(false));
        assert!(st.headphones_error.is_none(), "{:?}", st.headphones_error);
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains(&format!("disconnect {HEADPHONES_SOURCE} {HEADPHONES_SECOND}")),
            "{logged}"
        );

        // A saved "on" is re-applied at start-up (apply_saved_headphones)
        Settings {
            headphones: true,
            ..Settings::default()
        }
        .save(&dir);
        let _ = std::fs::remove_file(&log);
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner);
        st.jack_connect = jc;
        st.jack_disconnect = jd;
        assert!(st.settings.headphones);
        st.apply_saved_headphones();
        assert_eq!(st.wait_headphones(), Some(true));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            logged.trim(),
            format!("connect {HEADPHONES_SOURCE} {HEADPHONES_SECOND}"),
            "{logged}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headphones_link_failure_is_reported() {
        let dir = temp_dir("headphones-fail");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let log = dir.join("jack.log");
        let (jc, jd) = fake_jack(&dir, &log, true);
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner);
        st.jack_connect = jc;
        st.jack_disconnect = jd;
        st.set_headphones(true);
        assert_eq!(st.wait_headphones(), Some(false));
        assert!(st.headphones_error.is_some());
        // The toggle still reflects what the user chose (saved in .settings)
        assert!(st.settings.headphones);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headphones_toggle_pointer_tap_switches_setting() {
        let dir = temp_dir("headphonesptr");
        let (osc, _rx) = osc_receiver();
        let tuner = Arc::new(Mutex::new(TunerControl { enabled: true }));
        let log = dir.join("jack.log");
        let (jc, jd) = fake_jack(&dir, &log, false);
        let mut st = SettingsState::new(dir.clone(), osc, "/bin/true".into(), tuner);
        st.jack_connect = jc;
        st.jack_disconnect = jd;
        let state = Arc::new(Mutex::new(st));
        let bounds = RectF::new(0.0, 0.0, 1280.0, 640.0);
        let theme = Theme::new(1280, 640);
        let mut ov = SettingsOverlay::new(bounds, state.clone());
        let c = ov.controls(&theme);
        let t = c.headphones_toggle;
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: t.center_x(), y: t.center_y() });
        assert!(state.lock().unwrap().settings.headphones);
        assert!(state.lock().unwrap().headphones_busy);
        let r = state.lock().unwrap().wait_headphones();
        assert_eq!(r, Some(true));
        // The toggle is inside the panel and the panel fits the screen
        assert!(c.panel.contains(t.center_x(), t.center_y()));
        assert!(c.panel.y >= 0.0 && c.panel.bottom() <= bounds.bottom());
        // The row sits between Tuner and Hotspot
        assert!(c.tuner_toggle.center_y() < t.center_y());
        assert!(t.center_y() < c.hotspot_toggle.center_y());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
