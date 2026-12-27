//! "Web" mode: the old `mod-ui` editing path, side by side with the local
//! touch-screen editor.
//!
//! Tapping **WEB** in the top-bar mode toggle runs the mode command with
//! the argument `web` (see `gui/qzn3t_mod_ui.sh`): `examples/mod-ui` stops
//! `mod-host`/`pd`, starts `mod-host` on port 5555 with the generated PEDALS
//! files loaded (`cfgEffects --generated`) and restarts `modep-mod-ui`.  The
//! real mod-ui (the `mod-ui/` git submodule) is served on port 80 by the
//! bridge wrapper `tools/mod-ui/mod-ui-bridge.py`: its pedalboard storage and
//! mod-host access are bridged onto the 120Pedal PEDALS JSON model
//! (`PEDALS/boards/*.json` + `switches.json`), so the browser's mod-ui, the
//! local editor (EDIT) and the main screen share the same boards.  When the
//! submodule/venv is unavailable the fallback editor `tools/pedal-web/mod-ui`
//! serves the same PEDALS files instead.  Meanwhile the Pi's screen shows
//! this full-screen overlay with the data a browser user is changing, polled
//! from `/proc` + systemd, the bridge state file, `PEDALS` and `mod-host`:
//!
//! - whether `mod-ui` and `mod-host` are running and the URL to open;
//! - the pedalboard currently open in mod-ui and its plugin chain (from
//!   `PEDALS/boards/*.json`, or mod-ui's `.ttl` when there are no JSON
//!   boards);
//! - every stored pedalboard (the browser's list), highlighting the open
//!   one;
//! - at the bottom, a **LIVE** button to go back to the pedal (it asks the
//!   mode toggle to run the mode command with `true`, which stops `mod-ui`
//!   and starts `examples/qzn3t`).
//!
//! The polling (files, `/proc`, mod-host) happens on a background thread so
//! the UI frame loop never blocks.

use crate::input::PointerEvent;
use crate::lv2::mod_host;
use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::theme::*;
use crate::widget::Widget;
use simple::event::MouseEventType;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often the poll thread refreshes the Web-mode data
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// A snapshot older than this is shown as "not responding"
pub const STALE_AFTER: Duration = Duration::from_secs(8);
/// `mod-ui`'s HTTP port
pub const WEB_PORT: u16 = 80;
/// `mod-ui`'s pedalboard directory (override with `$MOD_UI_PEDALBOARDS_DIR`)
pub const MOD_UI_PEDALBOARDS_DIR: &str = "/var/modep/pedalboards";

/// One plugin instance on a stored pedalboard
#[derive(Debug, Clone, PartialEq)]
pub struct WebPlugin {
    /// Plugin URI (`lv2:prototype`)
    pub uri: String,
    /// Control values (`ingen:value "<symbol>" <value>` → symbol, value)
    pub params: Vec<(String, String)>,
    /// Label from the board's `.ttl`, when present
    pub name: Option<String>,
}

/// One stored pedalboard as mod-ui sees it
#[derive(Debug, Clone, PartialEq)]
pub struct WebBoard {
    pub name: String,
    pub plugins: Vec<WebPlugin>,
    /// This is the board mod-host has loaded (or the newest written one)
    pub loaded: bool,
}

/// Everything the Web overlay shows at one moment
#[derive(Debug, Clone, PartialEq)]
pub struct WebSnapshot {
    pub mod_ui_running: bool,
    pub mod_host_running: bool,
    /// True when the stdlib fallback editor (tools/pedal-web/mod-ui) serves
    /// the page instead of the bridged mod-ui
    pub fallback: bool,
    /// Name of the loaded pedalboard (mod-host `pedalboard`/`preset`
    /// answer, or the most recently written board file)
    pub loaded_board: Option<String>,
    /// All stored pedalboards, sorted by name
    pub boards: Vec<WebBoard>,
    pub hostname: String,
    pub updated: Instant,
}

impl WebSnapshot {
    pub fn stale(&self) -> bool {
        self.updated.elapsed() >= STALE_AFTER
    }
    fn empty() -> Self {
        Self {
            mod_ui_running: false,
            mod_host_running: false,
            fallback: false,
            loaded_board: None,
            boards: Vec::new(),
            hostname: hostname(),
            updated: Instant::now() - STALE_AFTER,
        }
    }
}

/// The computer's short host name, for the "open in a browser" hint
pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "localhost".to_string())
}

/// True if a systemd unit is active (its cgroup is in `/proc/1/root`'s view:
/// read `/run/systemd` state via the `systemctl`-less check on `/proc/*/cgroup`
/// is unreliable, so ask systemd's unit state file directly when present)
pub fn unit_active(unit: &str) -> bool {
    // systemd keeps the state in /run/systemd/units/ (symlink into the
    // unit's cgroup); its presence means the unit is active
    Path::new(&format!("/run/systemd/units/invocation:{unit}")).exists()
}

/// True if a process with one of `names` as its comm name is running
/// (scans `/proc`, no external tools)
pub fn process_running(names: &[&str]) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str() else { continue };
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(Path::new("/proc").join(pid).join("comm")) else {
            continue;
        };
        let comm = String::from_utf8_lossy(&bytes);
        let comm = comm.trim_end_matches('\n');
        if names.contains(&comm) {
            return true;
        }
    }
    false
}

/// True if `pid` is a process whose command line (argv, NUL separated)
/// contains `needle` — e.g. `python3 … tools/pedal-web/mod-ui --port 80`.
pub fn cmdline_contains(needle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str() else { continue };
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(Path::new("/proc").join(pid).join("cmdline")) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        // argv elements are NUL separated; join with spaces and look for the
        // marker on a word boundary
        let joined = text.replace('\0', " ");
        if joined.split_whitespace().any(|w| w == needle || w.ends_with(needle)) {
            return true;
        }
    }
    false
}

/// mod-ui's HTTP address: `$MOD_UI_URL` or `http://<hostname>/`
pub fn web_url(hostname: &str) -> String {
    if let Ok(url) = std::env::var("MOD_UI_URL")
        && !url.is_empty()
    {
        return url;
    }
    if WEB_PORT == 80 {
        format!("http://{hostname}/")
    } else {
        format!("http://{hostname}:{WEB_PORT}/")
    }
}

/// The directory holding mod-ui's pedalboards
pub fn pedalboards_dir() -> PathBuf {
    std::env::var_os("MOD_UI_PEDALBOARDS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(MOD_UI_PEDALBOARDS_DIR))
}

/// The 120Pedal source of truth: `PEDALS/boards/*.json` + `switches.json`
/// (the `pedal_state` format the local editor and the web editor share).
/// The Web overlay shows the boards from here; mod-ui's `.ttl` pedalboards
/// directory is only read when there are no JSON boards.
pub fn pedal_state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("QZN3T_PEDALS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    PathBuf::from("PEDALS")
}

/// Read `PEDALS/boards/*.json` into WebBoards (name, plugins with their
/// parameter values, colour).  Mirrors `pedal_state::load_boards`.
pub fn read_json_boards(dir: &Path) -> Vec<WebBoard> {
    let mut boards = Vec::new();
    let bdir = dir.join("boards");
    let Ok(entries) = std::fs::read_dir(&bdir) else {
        return boards;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let Some(name) = v.get("name").and_then(|n| n.as_str()).map(str::to_string) else { continue };
        let mut plugins = Vec::new();
        if let Some(arr) = v.get("plugins").and_then(|p| p.as_array()) {
            for p in arr {
                let Some(uri) = p.get("uri").and_then(|u| u.as_str()) else { continue };
                let mut params = Vec::new();
                if let Some(obj) = p.get("params").and_then(|x| x.as_object()) {
                    for (k, val) in obj {
                        let s = match val {
                            serde_json::Value::Number(n) => n.to_string(),
                            serde_json::Value::String(s) => s.clone(),
                            _ => continue,
                        };
                        params.push((k.clone(), s));
                    }
                }
                plugins.push(WebPlugin {
                    uri: uri.to_string(),
                    params,
                    name: Some(crate::editor::short_uri_name(uri)),
                });
            }
        }
        boards.push(WebBoard { name, plugins, loaded: false });
    }
    boards.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    boards
}

/// The selected foot-switch's board from `PEDALS/.state` + `switches.json`
/// (the board the live route plays — what "loaded" means for 120Pedal).
pub fn selected_board_from_json(dir: &Path) -> Option<String> {
    let st = std::fs::read_to_string(dir.join(".state")).ok()?;
    let sv = serde_json::from_str::<serde_json::Value>(&st).ok()?;
    let sel = sv.get("selected").and_then(|s| s.as_u64())?;
    let sw = std::fs::read_to_string(dir.join("switches.json")).ok()?;
    let swv = serde_json::from_str::<serde_json::Value>(&sw).ok()?;
    for s in swv.get("slots").and_then(|s| s.as_array())? {
        if s.get("slot").and_then(|x| x.as_u64()) == Some(sel) {
            return s.get("board").and_then(|b| b.as_str()).map(str::to_string);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Reading mod-ui's stored pedalboards (ingen `.ttl`)
// ---------------------------------------------------------------------------

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

/// End of the Turtle token starting at `i`: `<URI>` and `"literal"` run to
/// their closer; anything else runs to whitespace (stopping before `;` / `,`
/// / `.` / `{` / `}`).
fn token_end(s: &str, i: usize) -> usize {
    let bytes = s.as_bytes();
    if i >= bytes.len() {
        return i;
    }
    match bytes[i] {
        b'<' => bytes[i + 1..]
            .iter()
            .position(|b| *b == b'>')
            .map(|p| i + 1 + p + 1)
            .unwrap_or(bytes.len()),
        b'"' => {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'"' {
                    return j + 1;
                }
                j += 1;
            }
            bytes.len()
        }
        _ => {
            let mut j = i;
            while j < bytes.len() && is_turtle_word_byte(bytes[j]) {
                if is_word_dot(bytes, j) {
                    break;
                }
                j += 1;
            }
            j.max(i + 1)
        }
    }
}

fn is_turtle_word_byte(b: u8) -> bool {
    !(b.is_ascii_whitespace() || matches!(b, b';' | b',' | b'{' | b'}' | b'[' | b']'))
}

/// A `.` ends a bare Turtle word unless it is a decimal point between digits
/// (`0.6`, `-2.5`)
fn is_word_dot(bytes: &[u8], j: usize) -> bool {
    bytes[j] == b'.'
        && !(j > 0
            && bytes[j - 1].is_ascii_digit()
            && bytes.get(j + 1).is_some_and(|b| b.is_ascii_digit()))
}

/// One parsed statement: predicate URI, and its object (a URI for
/// `<...>`/prefixed names, an unquoted literal for `"..."`, or the raw text
/// for `[ ... ]` blank nodes).
#[derive(Debug, Clone)]
struct PredObj {
    pred: String,
    obj: String,
    /// `obj` was a literal (not resolved through the prefix map)
    literal: bool,
}

/// The subset of Turtle that ingen / mod-ui pedalboards use: `@prefix`
/// declarations, blocks (`<subject> { ... }`, one per ingen node) and
/// top-level triples (ingen < 2 files have no blocks).  Blank nodes `[ ... ]`
/// are kept as raw text.
#[derive(Debug, Default)]
struct Turtle {
    prefixes: Vec<(String, String)>,
    /// Blocks in document order: (subject URI, statements)
    blocks: Vec<(String, Vec<PredObj>)>,
    /// Top-level triples in document order: (subject URI, predicate, object)
    top: Vec<(String, PredObj)>,
}

impl Turtle {
    fn parse(text: &str) -> Self {
        let mut out = Turtle::default();
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i].is_ascii_whitespace() || bytes[i] == b',' {
                i += 1;
                continue;
            }
            if bytes[i] == b'#' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if text[i..].starts_with("@prefix") {
                let line_end = text[i..].find('\n').map(|p| i + p).unwrap_or(bytes.len());
                let line = &text[i..line_end];
                let mut it = line.split_whitespace();
                let _ = it.next();
                if let (Some(p), Some(ns)) = (it.next(), it.next()) {
                    let p = p.trim_end_matches(':').trim_matches(|c| c == '<' || c == '>');
                    let ns = ns.trim_end_matches('.').trim_matches(|c| c == '<' || c == '>');
                    out.prefixes.push((p.to_string(), ns.to_string()));
                }
                i = line_end;
                continue;
            }
            // subject: `<uri>`, a prefixed name, or `[ ... ]` (blank node;
            // its statements are ignored: they carry no plugins for us)
            if bytes[i] == b'[' {
                i = skip_bracket(text, i);
                // continue reading this blank node's predicates as if it were
                // a subject (ignored) until the closing `.`
                continue;
            }
            let subj_end = token_end(text, i);
            let subject = out.resolve(&text[i..subj_end]);
            i = subj_end;
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b';') {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'{' {
                let (stmts, next) = out.parse_statements(text, i + 1, true);
                out.blocks.push((subject.clone(), stmts));
                i = next;
                // skip an optional trailing `.`
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'.' {
                    i += 1;
                }
            } else {
                let (stmts, next) = out.parse_statements(text, i, false);
                for st in stmts {
                    out.top.push((subject.clone(), st));
                }
                i = next;
            }
        }
        out
    }

    /// Parse `predicate object ; predicate object ... .` (inside a block
    /// when `block` is true, terminated by `}`; top-level terminated by `.`)
    fn parse_statements(&self, text: &str, mut i: usize, block: bool) -> (Vec<PredObj>, usize) {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut pred: Option<String> = None;
        while i < bytes.len() {
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b';' => {
                    pred = None;
                    i += 1;
                }
                b'.' => {
                    // a decimal point inside a number (`0.6`) is not a
                    // statement terminator
                    if i > 0
                        && bytes[i - 1].is_ascii_digit()
                        && bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit())
                    {
                        i += 1;
                        continue;
                    }
                    i += 1;
                    if !block {
                        break;
                    }
                }
                b'}' => {
                    i += 1;
                    break;
                }
                b'#' => {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                b'[' => {
                    let end = skip_bracket(text, i);
                    let raw = text[i..end].to_string();
                    if let Some(p) = &pred {
                        out.push(PredObj {
                            pred: p.clone(),
                            obj: raw,
                            literal: true,
                        });
                    }
                    i = end;
                }
                b'"' if pred.is_some() => {
                    let end = token_end(text, i);
                    if let Some(p) = &pred {
                        // A literal object may be followed by another object
                        // on the same statement (`ingen:value "DRIVE" 0.6`):
                        // keep the rest until `;` / `.` / `}` as the raw
                        // object text so callers can split it.
                        let literal = unquote(&text[i..end]);
                        if p == "ingen:value" || p.ends_with("#prototype") || p.ends_with("#label") || p.ends_with("#name") {
                            // single- or double-object predicates: keep the
                            // raw text until `;` / `.` / `}` (the value
                            // predicate takes a symbol and a number)
                            let mut j = end;
                            while j < bytes.len() {
                                if matches!(bytes[j], b';' | b'.' | b'}') {
                                    // a decimal point inside a number (`0.6`)
                                    // is not the statement terminator
                                    if bytes[j] == b'.'
                                        && j > 0
                                        && bytes[j - 1].is_ascii_digit()
                                        && bytes.get(j + 1).is_some_and(|b| b.is_ascii_digit())
                                    {
                                        j += 1;
                                        continue;
                                    }
                                    break;
                                }
                                j += 1;
                            }
                            out.push(PredObj {
                                pred: p.clone(),
                                obj: text[i..j].to_string(),
                                literal: true,
                            });
                            i = j;
                        } else {
                            out.push(PredObj {
                                pred: p.clone(),
                                obj: literal,
                                literal: true,
                            });
                            i = end;
                        }
                    }
                }
                b'"' => {
                    // a quoted prefixed name (`"foo:bar"`), e.g. a blank-node
                    // label, used as a predicate when none is pending
                    let end = token_end(text, i);
                    if pred.is_none() {
                        pred = Some(self.resolve(&text[i..end]));
                    }
                    i = end;
                }
                b'<' => {
                    let end = token_end(text, i);
                    let uri = self.resolve(&text[i..end]);
                    if let Some(p) = &pred {
                        out.push(PredObj {
                            pred: p.clone(),
                            obj: uri,
                            literal: true,
                        });
                    } else {
                        pred = Some(uri);
                    }
                    i = end;
                }
                b'a' if i + 1 >= bytes.len() || bytes[i + 1].is_ascii_whitespace() => {
                    // rdf:type
                    let uri = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type".to_string();
                    if pred.is_none() {
                        pred = Some(uri.clone());
                        i += 1;
                        // the object that follows is the class
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if i < bytes.len() && bytes[i] != b';' && bytes[i] != b'.' && bytes[i] != b'}' {
                            let e = token_end(text, i);
                            if let Some(p) = &pred {
                                out.push(PredObj {
                                    pred: p.clone(),
                                    obj: self.resolve(&text[i..e]),
                                    literal: true,
                                });
                            }
                            i = e;
                        }
                        pred = None;
                    }
                }
                _ => {
                    let end = token_end(text, i);
                    let tok = &text[i..end];
                    let uri = self.resolve(tok);
                    if pred.is_none() {
                        pred = Some(uri);
                    } else if let Some(p) = &pred {
                        let is_numeric = tok
                            .parse::<f64>()
                            .is_ok();
                        out.push(PredObj {
                            pred: p.clone(),
                            obj: if is_numeric { tok.to_string() } else { uri },
                            literal: true,
                        });
                    }
                    i = end;
                }
            }
        }
        (out, i)
    }

    /// Resolve `<...>` (strip brackets) or `prefix:name` to a URI
    fn resolve(&self, tok: &str) -> String {
        let tok = tok.trim();
        if tok.starts_with('<') && tok.ends_with('>') && tok.len() >= 2 {
            return tok[1..tok.len() - 1].to_string();
        }
        if !tok.starts_with('"')
            && let Some((p, name)) = tok.split_once(':')
            && let Some((_, ns)) = self.prefixes.iter().find(|(pre, _)| pre == p)
        {
            return format!("{ns}{name}");
        }
        tok.trim_matches('"').to_string()
    }

    /// Predicate URI, or `"ingen:value"` for the value predicate whose
    /// namespace is not declared in the file (ingen < 2 omits its `@prefix`)
    fn predicate(&self, tok: &str) -> String {
        let resolved = self.resolve(tok);
        let raw_local = tok.rsplit(':').next().unwrap_or(tok);
        let local = resolved.rsplit(['#', '/']).next().unwrap_or(&resolved);
        if raw_local == "value" && local == "value" && tok.contains(':') {
            return "ingen:value".to_string();
        }
        resolved
    }
}

/// Index just past the `]` matching the `[` at `i`
fn skip_bracket(text: &str, mut i: usize) -> usize {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            b'"' | b'<' => {
                i = token_end(text, i);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// Parse a mod-ui pedalboard `.ttl`: its plugins in chain order with their
/// control values.  Both layouts are read:
///
/// - **MOD pedalboard** (`<board>.pedalboard/<board>.ttl`, the current
///   mod-ui): top-level blocks `<effect_N> { lv2:prototype <uri> ;
///   pedal:instanceNumber N ; ... }` and `<effect_N/SYMBOL> { ingen:value
///   <number> }` for the control ports;
/// - **ingen graph** (older mod-ui / ingen files): plugin blocks with
///   `ingen:value "<symbol>" <value>`, or the flat triple form.
///
/// Unsupported constructs are ignored.
pub fn parse_pedalboard_ttl(text: &str) -> Vec<WebPlugin> {
    let ttl = Turtle::parse(text);
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut names: HashMap<String, String> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut proto: HashMap<String, String> = HashMap::new();
    let mut instance_no: HashMap<String, i64> = HashMap::new();
    // Raw `ingen:value` objects per subject (see the pairing below)
    let mut values: HashMap<String, Vec<String>> = HashMap::new();
    // `<effect_N/SYMBOL>` → (plugin subject, symbol)
    let mut port_owner: Vec<(String, String, String)> = Vec::new();

    let touch = |subject: &String, order: &mut Vec<String>| {
        if !order.iter().any(|s| s == subject) {
            order.push(subject.clone());
        }
    };
    let mut add = |subject: &String, st: &PredObj| match ttl.predicate(&st.pred).as_str() {
        "http://www.w3.org/2000/01/rdf-schema#label" => {
            if !st.literal || st.obj.starts_with('[') {
                return;
            }
            labels
                .entry(subject.clone())
                .or_insert_with(|| first_object(st.obj.trim()));
        }
        "http://lv2plug.in/ns/lv2core#name" => {
            if !st.literal {
                return;
            }
            names
                .entry(subject.clone())
                .or_insert_with(|| first_object(st.obj.trim()));
        }
        "http://lv2plug.in/ns/lv2core#prototype" => {
            if !st.obj.starts_with('[') && !st.obj.is_empty() {
                proto.insert(subject.clone(), st.obj.clone());
            }
        }
        "http://moddevices.com/ns/modpedal#instanceNumber" => {
            if let Ok(n) = st.obj.trim().parse::<i64>() {
                instance_no.insert(subject.clone(), n);
            }
        }
        v if v.ends_with("#value") => {
            let objs = turtle_tokens(&st.obj)
                .into_iter()
                .map(|t| t.trim_matches('"').to_string())
                .filter(|t| !t.is_empty() && !t.starts_with('['))
                .collect::<Vec<_>>();
            values.entry(subject.clone()).or_default().extend(objs);
        }
        _ => {}
    };
    for (subject, stmts) in &ttl.blocks {
        touch(subject, &mut order);
        for st in stmts {
            add(subject, st);
        }
    }
    for (subject, st) in &ttl.top {
        touch(subject, &mut order);
        add(subject, st);
    }
    // Control ports: `<effect_N/SYMBOL>` subjects (block or top-level form)
    // belong to `<effect_N>` (the part before the first `/`)
    for subject in ttl.top.iter().map(|(s, _)| s).chain(ttl.blocks.iter().map(|(s, _)| s)) {
        if proto.contains_key(subject) {
            continue;
        }
        if let Some((owner, sym)) = subject.split_once('/')
            && proto.contains_key(owner)
            && !port_owner.iter().any(|(s, _, _)| s == subject)
        {
            port_owner.push((subject.clone(), owner.to_string(), sym.to_string()));
        }
    }
    // Order plugins: by `pedal:instanceNumber` when present (mod-ui's
    // instance numbers are the chain order), otherwise document order.
    let mut plugins_order: Vec<String> = order
        .iter()
        .filter(|s| proto.contains_key(*s))
        .cloned()
        .collect();
    if plugins_order.iter().all(|s| instance_no.contains_key(s)) {
        plugins_order.sort_by_key(|s| instance_no[s]);
    }
    let mut plugins: Vec<WebPlugin> = plugins_order
        .iter()
        .map(|s| {
            let mut params: Vec<(String, String)> = whole_subject_values(&mut values, s);
            // port values: `<effect_N/SYMBOL>` → (symbol, value)
            for (port_subject, owner, sym) in &port_owner {
                if owner != s {
                    continue;
                }
                let vals = values.remove(port_subject).unwrap_or_default();
                if let Some(v) = vals.last() {
                    params.push((sym.clone(), v.clone()));
                }
            }
            WebPlugin {
                uri: proto[s].clone(),
                params,
                name: names.get(s).cloned().or_else(|| labels.get(s).cloned()),
            }
        })
        .collect();
    // Keep document order when there are no instance numbers at all
    if plugins.len() == 1 && plugins_order.len() == 1 {
        plugins.truncate(1);
    }
    plugins
}

/// Pair the collected objects of `ingen:value` on a whole-subject plugin:
/// either `"symbol" <value>` pairs or separate `"symbol"` then `<value>`.
fn whole_subject_values(
    values: &mut HashMap<String, Vec<String>>,
    subject: &str,
) -> Vec<(String, String)> {
    let raw = values.remove(subject).unwrap_or_default();
    let mut params: Vec<(String, String)> = Vec::new();
    let mut it = raw.into_iter().peekable();
    while let Some(tok) = it.next() {
        if tok.parse::<f64>().is_ok() {
            // a number without a symbol: glue to the previous value if the
            // value was split (`-2.` + `0`), else ignore
            if let Some(last) = params.last_mut()
                && last.1.parse::<f64>().is_err()
            {
                last.1.push_str(&tok);
            }
            continue;
        }
        let val = it.next().unwrap_or_default();
        // value split as `0` then `6` (older parser): join the fraction
        let val = if val.parse::<i64>().is_ok()
            && let Some(next) = it.peek()
            && next.parse::<i64>().is_ok()
            && next.len() <= 4
        {
            let v = it.next().unwrap();
            format!("{val}.{v}")
        } else {
            val
        };
        params.push((tok, val));
    }
    params
}

/// The first object token of a raw literal object (`"Boss DS1" extra` →
/// `Boss DS1`)
fn first_object(s: &str) -> String {
    let toks = turtle_tokens(s);
    toks.first().map(|t| t.trim_matches('"').to_string()).unwrap_or_default()
}

/// Split raw Turtle object text into tokens (`"quoted strings"` and bare
/// words)
fn turtle_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let end = token_end(s, i);
        out.push(s[i..end].to_string());
        i = end;
    }
    out
}

/// Read every stored pedalboard in mod-ui's pedalboards directory.
///
/// mod-ui stores each board as `<name>.pedalboard/<name>.ttl` (a folder, with
/// `manifest.ttl`, `addressings.json`, `snapshots.json`); older layouts have
/// plain `<name>.ttl` files.  Both are read.
pub fn read_pedalboard_dir(dir: &Path) -> Vec<WebBoard> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut boards = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name;
        let ttl_path;
        if path.is_dir() && path.extension().and_then(|e| e.to_str()) == Some("pedalboard") {
            // `<name>.pedalboard/<name>.ttl`
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if stem.is_empty() {
                continue;
            }
            name = stem.clone();
            ttl_path = path.join(format!("{stem}.ttl"));
            if !ttl_path.is_file() {
                continue;
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("ttl") {
            name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            ttl_path = path.clone();
        } else {
            continue;
        }
        if name.is_empty() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&ttl_path) else {
            continue;
        };
        boards.push(WebBoard {
            name,
            plugins: parse_pedalboard_ttl(&text),
            loaded: false,
        });
    }
    boards.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    boards
}

/// Ask the running mod-host which pedalboard is loaded (`pedalboard` /
/// `preset` commands; `None` if the build does not answer with a name)
pub fn query_loaded_board(host_addr: &str) -> Option<String> {
    let mut c = mod_host::ModHost::open(host_addr).ok()?;
    for cmd in ["pedalboard", "preset"] {
        if let Ok(r) = c.request(cmd)
            && r.ok()
            && let Some((_, name)) = r.raw.trim().split_once(' ')
        {
            let name = name.trim().trim_matches('"').to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

/// The mod-ui bridge's state file (`$MOD_UI_STATE_FILE`, default
/// `~/.cache/120pedal/mod-ui/state.json`): written every second by
/// tools/mod-ui/mod-ui-bridge.py (`{"mod_ui_running":true,"mod_host_running":
/// true,"fallback":false,"open_board":"...","selected_board":"...",
/// "boards":[...]}`), removed when the bridge stops.  A state file older
/// than STALE_AFTER is ignored (a dead bridge left it behind).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModUiState {
    pub mod_ui_running: bool,
    pub mod_host_running: bool,
    /// True when the fallback editor (tools/pedal-web/mod-ui) serves the page
    pub fallback: bool,
    /// The PEDALS board open in mod-ui (the auditioned / edited board)
    pub open_board: Option<String>,
    /// The selected foot-switch's board (PEDALS `.state` + `switches.json`)
    pub selected_board: Option<String>,
    pub boards: Vec<String>,
}

/// Path of the bridge's state file
pub fn mod_ui_state_path() -> PathBuf {
    if let Some(p) = std::env::var_os("MOD_UI_STATE_FILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(dir) = std::env::var_os("MOD_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("state.json");
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    cache.join("120pedal").join("mod-ui").join("state.json")
}

/// Read the bridge state file; `None` when missing, unparsable or stale.
pub fn read_mod_ui_state() -> Option<ModUiState> {
    let path = mod_ui_state_path();
    let text = std::fs::read_to_string(&path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let updated = v.get("updated").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    if now - updated > STALE_AFTER.as_secs_f64() + 2.0 {
        return None;
    }
    Some(ModUiState {
        mod_ui_running: v.get("mod_ui_running").and_then(|x| x.as_bool()).unwrap_or(false),
        mod_host_running: v.get("mod_host_running").and_then(|x| x.as_bool()).unwrap_or(false),
        fallback: v.get("fallback").and_then(|x| x.as_bool()).unwrap_or(false),
        open_board: v.get("open_board").and_then(|x| x.as_str()).map(str::to_string),
        selected_board: v.get("selected_board").and_then(|x| x.as_str()).map(str::to_string),
        boards: v
            .get("boards")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|b| b.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
    })
}

/// Take one snapshot of the Web-mode data (blocking; runs on the poll thread)
pub fn take_snapshot(host_addr: &str, boards_dir: &Path) -> WebSnapshot {
    // The web editor runs as `modep-mod-ui.service`: the real mod-ui (the
    // `mod-ui/` submodule) through the bridge wrapper `tools/mod-ui/
    // mod-ui-bridge.py` (it renames its process to `mod-ui` via
    // set_process_name, like the stock mod-ui did), or — when the submodule /
    // venv is unavailable — the stdlib-Python fallback `tools/pedal-web/
    // mod-ui` (`python3 … --port 80`).  Check the unit's
    // `/run/systemd/units/invocation:modep-mod-ui.service`, the bridge's
    // state file (`$MOD_UI_STATE_FILE`, ~/.cache/120pedal/mod-ui/state.json)
    // and the process names / command lines (so it is shown ON even if
    // started by hand for a test).
    let state = read_mod_ui_state();
    let mod_ui_running = state.as_ref().is_some_and(|s| s.mod_ui_running)
        || unit_active("modep-mod-ui")
        || process_running(&["mod-ui", "mod-ui.py", "mod_ui", "modep_mod_ui"])
        || process_running(&["120pedal-mod-ui"])
        || cmdline_contains("tools/mod-ui/mod-ui-bridge.py")
        || cmdline_contains("tools/pedal-web/mod-ui")
        || cmdline_contains("tools/mod-ui/start.sh");
    // mod-host: a live `mod-host` process, or the bridge's state file (which
    // is written every second by the editor that talks to it) — when the
    // bridge is alive its view is the authoritative one
    let mod_host_running = match state.as_ref() {
        Some(s) if s.mod_ui_running => s.mod_host_running,
        _ => process_running(&["mod-host"]),
    };
    // 120Pedal keeps its boards in PEDALS/boards/*.json (the same files the
    // local editor, the web editor and the generator use); mod-ui's `.ttl`
    // pedalboards directory is the fallback when there are no JSON boards.
    let json_dir = pedal_state_dir();
    let mut boards = read_json_boards(&json_dir);
    let from_json = !boards.is_empty();
    if !from_json {
        boards = read_pedalboard_dir(boards_dir);
    }
    // The bridge (or the fallback editor) writes the board open in the
    // editor and the selected switch's board to its state file; only ask
    // mod-host (`pedalboard`/`preset`) when that is not available: mod-host
    // does not answer those and each would block the poll for 2 s.
    let mut loaded = if let Some(open) = state.as_ref().and_then(|s| s.open_board.clone()) {
        Some(open)
    } else if let Some(sel) = state.as_ref().and_then(|s| s.selected_board.clone()) {
        Some(sel)
    } else if mod_host_running && !from_json {
        query_loaded_board(host_addr)
    } else {
        None
    };
    if from_json && loaded.is_none() {
        // no state file: the selected switch's board
        loaded = selected_board_from_json(&json_dir);
    }
    let loaded = loaded.or_else(|| {
        if from_json {
            // JSON boards have no mod-ui `.ttl` files to look at; nothing
            // else to guess from
            return None;
        }
        // No `pedalboard` answer: mod-ui writes the active board's `.ttl` on
        // every change, so the most recently modified board is the one in
        // use.
        let mut best: Option<(std::time::SystemTime, String)> = None;
        for b in &boards {
            let mut path = boards_dir.join(format!("{}.ttl", b.name));
            let dir = boards_dir.join(format!("{}.pedalboard", b.name));
            if !path.exists() {
                path = dir.join(format!("{}.ttl", b.name));
            }
            if let Ok(meta) = std::fs::metadata(&path)
                && let Ok(t) = meta.modified()
                && best.as_ref().is_none_or(|(bt, _)| t > *bt)
            {
                best = Some((t, b.name.clone()));
            }
        }
        best.map(|(_, n)| n)
    });
    if let Some(name) = &loaded {
        for b in &mut boards {
            if b.name.eq_ignore_ascii_case(name) {
                b.loaded = true;
            }
        }
    }
    WebSnapshot {
        mod_ui_running,
        mod_host_running,
        fallback: state.as_ref().is_some_and(|s| s.fallback),
        loaded_board: loaded,
        boards,
        hostname: hostname(),
        updated: Instant::now(),
    }
}

// ---------------------------------------------------------------------------
// Poll thread
// ---------------------------------------------------------------------------

fn spawn_poller(
    host_addr: String,
    boards_dir: PathBuf,
) -> (Arc<Mutex<WebSnapshot>>, std::thread::JoinHandle<()>) {
    let latest = Arc::new(Mutex::new(WebSnapshot::empty()));
    let latest2 = latest.clone();
    let handle = std::thread::Builder::new()
        .name("web-mode-poller".into())
        .spawn(move || {
            loop {
                let snap = take_snapshot(&host_addr, &boards_dir);
                if let Ok(mut guard) = latest2.lock() {
                    *guard = snap;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        })
        .expect("spawn web-mode poller");
    (latest, handle)
}

// ---------------------------------------------------------------------------
// The overlay widget
// ---------------------------------------------------------------------------

/// Full-screen Web-mode overlay
pub struct WebOverlay {
    bounds: RectF,
    /// Poll thread handle (dropped when the overlay is dropped)
    _poller: std::thread::JoinHandle<()>,
    snapshot: Arc<Mutex<WebSnapshot>>,
    /// True while Web mode is the active mode (overlay visible)
    pub active: bool,
    /// Shared flag set by the mode toggle while WEB is the selected mode
    pub web_flag: Option<Arc<AtomicBool>>,
    /// Set once on the first update (snapshots before the poll thread has
    /// produced its first one still paint the "no update" state)
    started: bool,
    /// Set when the LIVE button is tapped; the mode toggle polls and clears it
    pub live_flag: Option<Arc<AtomicBool>>,
    /// The snapshot timestamp the widget last redrew for
    shown_at: Instant,
    /// Rows scrolled past in the pedalboard list
    scroll_rows: usize,
    pressed_live: bool,
    /// The "NO UPDATE" pill state painted last (repaint on a change)
    painted_stale: bool,
}

impl WebOverlay {
    pub fn new(bounds: RectF, host_addr: String, boards_dir: PathBuf) -> Self {
        let (snapshot, handle) = spawn_poller(host_addr, boards_dir);
        Self {
            bounds,
            _poller: handle,
            snapshot,
            active: false,
            web_flag: None,
            started: false,
            live_flag: None,
            shown_at: Instant::now() - STALE_AFTER,
            scroll_rows: 0,
            pressed_live: false,
            painted_stale: true,
        }
    }

    /// Show/hide the overlay (Web mode on/off)
    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    pub fn snapshot(&self) -> WebSnapshot {
        self.snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| WebSnapshot::empty())
    }

    /// Geometry of the footer LIVE button
    pub fn live_button(&self, theme: &Theme) -> RectF {
        let footer_h = theme.px(60.0);
        let inner = self.bounds.inset_xy(theme.pad(), theme.gap());
        RectF::new(
            inner.x,
            inner.bottom() - footer_h,
            theme.px(190.0),
            footer_h,
        )
    }
}

impl Widget for WebOverlay {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn is_visible(&self) -> bool {
        self.active
    }
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        let mut changed = false;
        if let Some(flag) = &self.web_flag {
            let want = flag.load(Ordering::SeqCst);
            if want != self.active {
                self.active = want;
                changed = true;
            }
        }
        if !self.started {
            self.started = true;
            changed = true;
        }
        if !self.active {
            return changed;
        }
        if let Ok(g) = self.snapshot.lock()
            && g.updated != self.shown_at
        {
            self.shown_at = g.updated;
            changed = true;
        }
        // The header shows a "NO UPDATE" pill when the snapshot goes stale;
        // repaint on the transition so the pill appears/disappears
        let stale = self.shown_at.elapsed() >= STALE_AFTER;
        if stale != self.painted_stale {
            self.painted_stale = stale;
            changed = true;
        }
        changed
    }
    fn on_pointer(&mut self, event: PointerEvent) {
        if !self.active {
            return;
        }
        let theme = Theme::new(self.bounds.w.round() as u16, self.bounds.h.round() as u16);
        let live = self.live_button(&theme);
        match event.kind {
            MouseEventType::Down => self.pressed_live = live.contains(event.x, event.y),
            MouseEventType::Up => {
                if self.pressed_live && live.contains(event.x, event.y) {
                    if let Some(flag) = &self.live_flag {
                        flag.store(true, Ordering::SeqCst);
                    }
                    self.active = false;
                }
                self.pressed_live = false;
            }
            MouseEventType::Move => {}
        }
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let snap = self.snapshot();
        let stale = snap.stale();
        canvas.fill(self.bounds, BG);

        // ---- top bar: title, status pills ----
        let top = RectF::new(0.0, 0.0, self.bounds.w, theme.px(64.0));
        canvas.fill(top, BAR_BG);
        canvas.fill(RectF::new(0.0, top.bottom() - 1.0, self.bounds.w, 1.0), BORDER);
        let inner = top.inset_xy(theme.pad(), theme.gap());
        let (title, rest) = inner.split_left(inner.w * 0.30);
        canvas.text(
            if snap.fallback { "WEB EDIT (fallback)" } else { "WEB EDIT (mod-ui)" },
            title,
            FONT_SANS_BOLD,
            theme.font_heading(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        let pill_h = theme.px(26.0);
        // Keep the status pills clear of the always-on-top RESTART button
        let reserved = crate::restart::reserved_top_right(&theme);
        let mut x = (rest.right() - reserved.w).max(title.right() + theme.px(8.0));
        let mut pills: Vec<(String, Colour, bool)> = Vec::new();
        if stale {
            pills.push(("NO UPDATE".to_string(), WARN, true));
        }
        pills.push((
            if snap.mod_host_running { "mod-host ON" } else { "mod-host OFF" }.to_string(),
            if snap.mod_host_running { GOOD } else { RECESSED },
            snap.mod_host_running,
        ));
        pills.push((
            if snap.mod_ui_running { "mod-ui ON" } else { "mod-ui OFF" }.to_string(),
            if snap.mod_ui_running { GOOD } else { RECESSED },
            snap.mod_ui_running,
        ));
        if snap.fallback && snap.mod_ui_running {
            pills.push(("FALLBACK".to_string(), WARN, false));
        }
        for (label, bg, bright) in pills {
            let w = theme.px(118.0);
            let r = RectF::new(x - w, inner.center_y() - pill_h / 2.0, w, pill_h);
            canvas.fill_rounded(r, pill_h / 2.0, bg);
            canvas.text(
                &label,
                r,
                FONT_SANS_BOLD,
                theme.font_small(),
                if bright { TEXT_ON_ACCENT } else { TEXT_DIM },
                Align::Center,
                VAlign::Middle,
            );
            x -= w + theme.px(8.0);
        }

        // ---- body ----
        let body = RectF::new(0.0, top.bottom(), self.bounds.w, self.bounds.h - top.h);
        let area = body.inset_xy(theme.pad(), theme.gap());
        let footer_h = theme.px(60.0);
        let (main, header_label) = area.split_bottom(footer_h + theme.gap());
        let _ = header_label;
        let footer = RectF::new(area.x, area.bottom() - footer_h, area.w, footer_h);
        let card_r = theme.radius();

        // Left card: loaded pedalboard's plugin chain
        let left_w = (main.w - theme.gap()) * 0.55;
        let (left, right) = main.split_left(left_w);
        let right = RectF::new(left.right() + theme.gap(), right.y, right.w, right.h);
        canvas.fill_rounded(left, card_r, BAR_BG);
        canvas.stroke_rounded(left, card_r, BORDER);
        canvas.fill_rounded(right, card_r, BAR_BG);
        canvas.stroke_rounded(right, card_r, BORDER);

        let lin = left.inset(theme.px(12.0));
        let (ltitle, lrest) = lin.split_top(theme.px(40.0));
        let loaded_name = snap
            .loaded_board
            .clone()
            .unwrap_or_else(|| "No pedalboard loaded".to_string());
        let loaded_board = snap.boards.iter().find(|b| b.loaded);
        let count_text = loaded_board
            .map(|b| format!("{} plugin(s)", b.plugins.len()))
            .unwrap_or_default();
        canvas.text(
            &loaded_name,
            RectF::new(ltitle.x, ltitle.y, ltitle.w - theme.px(120.0), ltitle.h),
            FONT_SANS_BOLD,
            theme.font_heading(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        canvas.text(
            &count_text,
            RectF::new(ltitle.right() - theme.px(120.0), ltitle.y, theme.px(120.0), ltitle.h),
            FONT_SANS_BOLD,
            theme.font_small(),
            TEXT_DIM,
            Align::Right,
            VAlign::Middle,
        );
        let loaded_plugins: &[WebPlugin] = loaded_board.map(|b| b.plugins.as_slice()).unwrap_or(&[]);
        let mut cy = lrest.y;
        let row_step = theme.px(50.0);
        for (i, p) in loaded_plugins.iter().enumerate() {
            if cy + row_step > lrest.bottom() {
                break;
            }
            let row = RectF::new(lrest.x, cy, lrest.w, row_step - theme.px(6.0));
            canvas.fill_rounded(row, theme.radius() * 0.8, PANEL);
            canvas.stroke_rounded(row, theme.radius() * 0.8, BORDER);
            let num = RectF::new(row.x, row.y, theme.px(34.0), row.h);
            canvas.text(
                &format!("{}", i + 1),
                num,
                FONT_SANS_BOLD,
                theme.font_body(),
                ACCENT,
                Align::Center,
                VAlign::Middle,
            );
            let name = p
                .name
                .clone()
                .unwrap_or_else(|| crate::editor::short_uri_name(&p.uri));
            canvas.text(
                &name,
                RectF::new(num.right(), row.y, row.w - num.w - theme.px(8.0), row.h),
                FONT_SANS_BOLD,
                theme.font_body(),
                TEXT,
                Align::Left,
                VAlign::Middle,
            );
            cy += row_step;
            for (k, v) in p.params.iter().take(3) {
                if cy + theme.px(20.0) > lrest.bottom() {
                    break;
                }
                let k_rect = RectF::new(lrest.x + theme.px(40.0), cy, lrest.w * 0.58, theme.px(20.0));
                let v_rect = RectF::new(k_rect.right(), cy, lrest.w * 0.36, theme.px(20.0));
                canvas.text(k, k_rect, FONT_SANS, theme.font_small(), TEXT_DIM, Align::Left, VAlign::Middle);
                canvas.text(v, v_rect, FONT_SANS_BOLD, theme.font_small(), TEXT, Align::Right, VAlign::Middle);
                cy += theme.px(20.0);
            }
        }
        if loaded_plugins.is_empty() {
            canvas.text(
                "The pedalboard loaded in mod-host is shown here.\nOpen the web editor in a browser to edit it.",
                RectF::new(lrest.x, lrest.y + theme.px(8.0), lrest.w, theme.px(80.0)),
                FONT_SANS,
                theme.font_body(),
                TEXT_DIM,
                Align::Left,
                VAlign::Top,
            );
        }

        // Right card: the browser URL and the stored pedalboards
        let rin = right.inset(theme.px(12.0));
        let (rtitle, rrest) = rin.split_top(theme.px(40.0));
        canvas.text(
            "EDIT IN A BROWSER",
            rtitle,
            FONT_SANS_BOLD,
            theme.font_heading(),
            TEXT,
            Align::Left,
            VAlign::Middle,
        );
        let (url_row, list) = rrest.split_top(theme.px(44.0));
        canvas.fill_rounded(url_row, theme.radius() * 0.8, RECESSED);
        canvas.stroke_rounded(url_row, theme.radius() * 0.8, INFO);
        canvas.text(
            &web_url(&snap.hostname),
            url_row.inset_xy(theme.px(12.0), 0.0),
            FONT_SANS_BOLD,
            theme.font_body(),
            INFO,
            Align::Left,
            VAlign::Middle,
        );
        let list_title = RectF::new(list.x, list.y + theme.px(6.0), list.w, theme.px(28.0));
        canvas.text(
            &format!("PEDALBOARDS ({})", snap.boards.len()),
            list_title,
            FONT_SANS_BOLD,
            theme.font_small(),
            TEXT_DIM,
            Align::Left,
            VAlign::Middle,
        );
        let rows = RectF::new(
            list.x,
            list_title.bottom() + theme.px(4.0),
            list.w,
            (list.bottom() - list_title.bottom() - theme.px(4.0)).max(0.0),
        );
        let row_h = theme.px(42.0);
        let visible = (rows.h / row_h).floor().max(1.0) as usize;
        if let Some(idx) = snap.boards.iter().position(|b| b.loaded) {
            if idx < self.scroll_rows {
                self.scroll_rows = idx;
            } else if idx >= self.scroll_rows + visible {
                self.scroll_rows = idx + 1 - visible;
            }
        }
        let max_scroll = snap.boards.len().saturating_sub(visible);
        self.scroll_rows = self.scroll_rows.min(max_scroll);
        let mut y = rows.y;
        for b in snap.boards.iter().skip(self.scroll_rows).take(visible) {
            let row = RectF::new(rows.x, y, rows.w, row_h - theme.px(4.0));
            canvas.fill_rounded(row, theme.radius() * 0.8, if b.loaded { PANEL } else { RECESSED });
            canvas.stroke_rounded(row, theme.radius() * 0.8, if b.loaded { GOOD } else { BORDER });
            let name_w = (row.w - theme.px(140.0)).max(0.0);
            canvas.text(
                &b.name,
                RectF::new(row.x + theme.px(10.0), row.y, name_w, row.h),
                FONT_SANS_BOLD,
                theme.font_small(),
                if b.loaded { TEXT } else { TEXT_DIM },
                Align::Left,
                VAlign::Middle,
            );
            canvas.text(
                &format!("{} fx", b.plugins.len()),
                RectF::new(row.right() - theme.px(130.0), row.y, theme.px(52.0), row.h),
                FONT_SANS,
                theme.font_small(),
                TEXT_DIM,
                Align::Right,
                VAlign::Middle,
            );
            if b.loaded {
                let badge = RectF::new(
                    row.right() - theme.px(70.0),
                    row.center_y() - theme.px(10.0),
                    theme.px(60.0),
                    theme.px(20.0),
                );
                canvas.fill_rounded(badge, theme.px(4.0), GOOD);
                canvas.text(
                    "LIVE",
                    badge,
                    FONT_SANS_BOLD,
                    theme.px(11.0),
                    TEXT_ON_ACCENT,
                    Align::Center,
                    VAlign::Middle,
                );
            }
            y += row_h;
        }
        if snap.boards.is_empty() {
            canvas.text(
                "No pedalboards stored",
                RectF::new(rows.x, rows.y, rows.w, theme.px(30.0)),
                FONT_SANS,
                theme.font_body(),
                TEXT_DIM,
                Align::Left,
                VAlign::Top,
            );
        }

        // ---- footer: LIVE button + hint ----
        let live = self.live_button(&theme);
        let bg = if self.pressed_live { BUTTON_PRESSED } else { WARN };
        canvas.fill_rounded(live, theme.radius(), bg);
        canvas.text(
            "LIVE",
            live,
            FONT_SANS_BOLD,
            theme.font_heading(),
            if self.pressed_live { TEXT } else { TEXT_ON_ACCENT },
            Align::Center,
            VAlign::Middle,
        );
        let hint = RectF::new(
            live.right() + theme.px(16.0),
            footer.y,
            footer.right() - live.right() - theme.px(16.0),
            footer.h,
        );
        canvas.text(
            "Tap LIVE to stop the web editor and return to the pedals.  Changes made in the browser are saved to PEDALS.",
            hint,
            FONT_SANS,
            theme.font_body(),
            TEXT_DIM,
            Align::Left,
            VAlign::Middle,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"@prefix atom: <http://lv2plug.in/ns/ext/atom#> .
@prefix ingen: <http://dpedal.xyz/ns/ingen#> .
@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

<http://example.org/pedalboard> a ingen:Graph ;
    rdfs:label "My Board" .

<http://example.org/pedalboard#plugin_0> {
    a ingen:Plugin ;
    rdfs:label "Boss DS1" ;
    lv2:prototype <http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_> ;
    ingen:value "DRIVE" 0.6 ;
    ingen:value "LEVEL" -2.0 .
}

<http://example.org/pedalboard#plugin_1> {
    a ingen:Plugin ;
    lv2:prototype <http://example.org/delay> .
}
"#;

    #[test]
    fn parses_plugins_from_pedalboard_ttl() {
        let plugins = parse_pedalboard_ttl(SAMPLE);
        assert_eq!(plugins.len(), 2, "{plugins:?}");
        assert_eq!(
            plugins[0].uri,
            "http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_"
        );
        assert_eq!(plugins[0].name.as_deref(), Some("Boss DS1"));
        assert_eq!(
            plugins[0].params,
            vec![
                ("DRIVE".to_string(), "0.6".to_string()),
                ("LEVEL".to_string(), "-2.0".to_string()),
            ]
        );
        assert_eq!(plugins[1].uri, "http://example.org/delay");
    }

    pub(super) const MOD_TTL: &str = r#"@prefix ingen: <http://drobilla.net/ns/ingen#> .
@prefix lv2:   <http://lv2plug.in/ns/lv2core#> .
@prefix pedal: <http://moddevices.com/ns/modpedal#> .

<effect_10>
    lv2:prototype <http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_> ;
    pedal:instanceNumber 4 ;
    a ingen:Block .

<effect_10/DRIVE>
    ingen:value 0.500000 ;
    a lv2:ControlPort .

<effect_10/LEVEL>
    ingen:value -2.000000 ;
    a lv2:ControlPort .

<effect_12>
    lv2:prototype <http://example.org/delay> ;
    pedal:instanceNumber 2 ;
    a ingen:Block .

<effect_12/TIME>
    ingen:value 400.000000 ;
    a lv2:ControlPort .
"#;

    #[test]
    fn parses_mod_pedalboard_ttl_in_instance_order_with_port_values() {
        let plugins = parse_pedalboard_ttl(MOD_TTL);
        assert_eq!(plugins.len(), 2, "{plugins:?}");
        // instanceNumber 2 (delay) comes before instanceNumber 4 (bossds1)
        let names: Vec<&str> = plugins.iter().map(|p| p.uri.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "http://example.org/delay",
                "http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_",
            ],
            "ordered by pedal:instanceNumber: {plugins:?}"
        );
        let delay = &plugins[0];
        assert_eq!(delay.params, vec![("TIME".to_string(), "400.000000".to_string())]);
        let bosses = &plugins[1];
        let drive = bosses.params.iter().find(|(k, _)| k == "DRIVE").unwrap();
        assert_eq!(drive.1, "0.500000");
        let level = bosses.params.iter().find(|(k, _)| k == "LEVEL").unwrap();
        assert_eq!(level.1, "-2.000000");
    }

    #[test]
    fn web_overlay_visibility_and_live_button() {
        let dir = std::env::temp_dir().join(format!("qzn3t-web-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let mut ov = WebOverlay::new(
            RectF::new(0.0, 0.0, 1280.0, 640.0),
            "127.0.0.1:1".into(),
            dir.clone(),
        );
        ov.live_flag = Some(flag.clone());
        assert!(!ov.is_visible());
        ov.set_active(true);
        assert!(ov.is_visible());
        let theme = Theme::new(1280, 640);
        let live = ov.live_button(&theme);
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: live.center_x(), y: live.center_y() });
        ov.on_pointer(PointerEvent { kind: MouseEventType::Up, x: live.center_x(), y: live.center_y() });
        assert!(flag.load(Ordering::SeqCst));
        assert!(!ov.is_visible());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_pedalboards_from_directory() {
        let dir = std::env::temp_dir().join(format!("qzn3t-webpb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // old layout: a plain .ttl file
        std::fs::write(dir.join("Board A.ttl"), SAMPLE).unwrap();
        // mod-ui layout: <name>.pedalboard/<name>.ttl
        let folder = dir.join("pedal_1.pedalboard");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("pedal_1.ttl"), MOD_TTL).unwrap();
        std::fs::write(folder.join("manifest.ttl"), "") .unwrap();
        let boards = read_pedalboard_dir(&dir);
        assert_eq!(boards.len(), 2, "{boards:?}");
        // sorted by name: Board A before pedal_1
        assert_eq!(boards[0].name, "Board A");
        assert_eq!(boards[0].plugins.len(), 2);
        assert_eq!(boards[1].name, "pedal_1");
        assert_eq!(boards[1].plugins.len(), 2);
        assert!(boards.iter().all(|b| !b.loaded), "loaded is decided by the snapshot");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Serialise the tests that steer the process environment (the state
    /// file / PEDALS lookups): without it the snapshot tests would see the
    /// live system's state file and PEDALS directory.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct TestEnv {
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl TestEnv {
        /// Point the state-file and PEDALS lookups at temp paths: `state`
        /// None = no state file (missing), Some(text) = that JSON.
        fn new(name: &str, state: Option<&str>, pedals: Option<&Path>) -> (Self, PathBuf) {
            let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::env::temp_dir().join(format!("qzn3t-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let state_path = dir.join("state.json");
            if let Some(text) = state {
                std::fs::write(&state_path, text).unwrap();
            }
            // SAFETY: serialised by ENV_LOCK
            unsafe {
                std::env::set_var("MOD_UI_STATE_FILE", &state_path);
                if let Some(p) = pedals {
                    std::env::set_var("QZN3T_PEDALS_DIR", p);
                } else {
                    std::env::set_var("QZN3T_PEDALS_DIR", dir.join("no-pedals"));
                }
            }
            (Self { _guard: guard }, dir)
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            // SAFETY: serialised by ENV_LOCK (held until after this)
            unsafe {
                std::env::remove_var("MOD_UI_STATE_FILE");
                std::env::remove_var("QZN3T_PEDALS_DIR");
            }
        }
    }

    #[test]
    fn snapshot_uses_the_mod_pedalboard_folder() {
        let (_env, dir) = TestEnv::new("websnap", None, None);
        let folder = dir.join("My Board.pedalboard");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("My Board.ttl"), MOD_TTL).unwrap();
        // port 1: nothing listens, so mod-host queries fail harmlessly
        let snap = take_snapshot("127.0.0.1:1", &dir);
        assert_eq!(snap.boards.len(), 1);
        assert_eq!(snap.boards[0].name, "My Board");
        assert!(snap.boards[0].loaded, "the newest board is the loaded one");
        assert_eq!(snap.boards[0].plugins.len(), 2);
        assert!(!snap.stale());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_json_boards_and_selected_from_pedals() {
        let dir = std::env::temp_dir().join(format!("qzn3t-jsonweb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("boards")).unwrap();
        std::fs::write(dir.join("boards/Overdrive.json"), r#"{"version":1,"name":"Overdrive","plugins":[{"uri":"http://x/amp","params":{"DRIVE":0.5}}]}"#).unwrap();
        std::fs::write(dir.join("switches.json"), r#"{"version":1,"slots":[{"slot":1,"board":"Overdrive"}]}"#).unwrap();
        std::fs::write(dir.join(".state"), r#"{"selected":1}"#).unwrap();
        let boards = read_json_boards(&dir);
        assert_eq!(boards.len(), 1);
        assert_eq!(boards[0].name, "Overdrive");
        assert_eq!(boards[0].plugins[0].uri, "http://x/amp");
        assert_eq!(boards[0].plugins[0].params, vec![("DRIVE".to_string(), "0.5".to_string())]);
        assert_eq!(selected_board_from_json(&dir).as_deref(), Some("Overdrive"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_reads_the_bridge_state_and_pedals_json() {
        let ped = std::env::temp_dir().join(format!("qzn3t-webstate-pedals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ped);
        std::fs::create_dir_all(ped.join("boards")).unwrap();
        std::fs::write(ped.join("boards/Overdrive.json"), r##"{"version":1,"name":"Overdrive","colour":"#e55353","plugins":[{"uri":"http://x/amp","params":{"DRIVE":0.5}}]}"##).unwrap();
        std::fs::write(ped.join("boards/Fuzz.json"), r#"{"version":1,"name":"Fuzz","plugins":[{"uri":"http://x/fuzz","params":{}}]}"#).unwrap();
        std::fs::write(ped.join("switches.json"), r#"{"version":1,"slots":[{"slot":1,"board":"Overdrive"}]}"#).unwrap();
        std::fs::write(ped.join(".state"), r#"{"selected":1}"#).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let text = format!(
            r#"{{"pid":1,"updated":{now},"mod_ui_running":true,"mod_host_running":false,"fallback":false,"open_board":"Fuzz","selected_board":"Overdrive","boards":["Fuzz","Overdrive"]}}"#
        );
        let (_env, _dir) = TestEnv::new("webstate", Some(&text), Some(&ped));
        let snap = take_snapshot("127.0.0.1:1", &std::env::temp_dir());
        assert!(snap.mod_ui_running);
        // the state file's view overrides the process list (mod-host stopped)
        assert!(!snap.mod_host_running);
        assert!(!snap.fallback);
        assert_eq!(snap.loaded_board.as_deref(), Some("Fuzz"));
        assert_eq!(snap.boards.len(), 2);
        let fuzz = snap.boards.iter().find(|b| b.name == "Fuzz").unwrap();
        assert!(fuzz.loaded, "the board open in mod-ui is the loaded one");
        let od = snap.boards.iter().find(|b| b.name == "Overdrive").unwrap();
        assert!(!od.loaded);
        assert_eq!(od.plugins[0].uri, "http://x/amp");
        let _ = std::fs::remove_dir_all(&ped);
    }

    #[test]
    fn reads_the_bridge_state_file() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let text = format!(
            r#"{{"pid":1,"updated":{now},"mod_ui_running":true,"mod_host_running":true,"fallback":false,"open_board":"Overdrive","selected_board":"Overdrive Delay","boards":["Overdrive","Overdrive Delay"]}}"#
        );
        let (_env, dir) = TestEnv::new("bridge-state", Some(&text), None);
        let path = mod_ui_state_path();
        let st = read_mod_ui_state().expect("state file read");
        assert!(st.mod_ui_running && st.mod_host_running && !st.fallback);
        assert_eq!(st.open_board.as_deref(), Some("Overdrive"));
        assert_eq!(st.selected_board.as_deref(), Some("Overdrive Delay"));
        assert_eq!(st.boards, vec!["Overdrive".to_string(), "Overdrive Delay".to_string()]);
        // stale file: ignored
        std::fs::write(&path, r#"{"updated":1,"mod_ui_running":true}"#).unwrap();
        assert!(read_mod_ui_state().is_none());
        // gone: None
        std::fs::remove_file(&path).unwrap();
        assert!(read_mod_ui_state().is_none());
        drop(_env);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmdline_contains_matches_the_bridge_wrapper() {
        // our own command line contains this test binary's path, not the
        // wrapper; a path that cannot appear in any argv must be false
        assert!(!cmdline_contains("tools/mod-ui/mod-ui-bridge.py-does-not-exist"));
        // and the test binary's own path (argv[0] of this process) is found
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap().to_string();
        assert!(cmdline_contains(&name), "own argv[0] {} not found", name);
    }
}
