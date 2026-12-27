//! Pedalboards and the foot-switch assignment.
//!
//! Two kinds of JSON files in the pedals directory (`PEDALS/`):
//!
//! `PEDALS/boards/<file>.json` — one pedalboard (any number of these):
//! ```json
//! {
//!   "version": 1,
//!   "name": "Fuzz + Delay",
//!   "colour": "#e55353",
//!   "volume": 0.7,
//!   "plugins": [
//!     {"uri": "http://...", "params": {"DRIVE": 0.6, "BYPASS": 1.0}}
//!   ],
//!   "pipes": []
//! }
//! ```
//! `PEDALS/switches.json` — which board each foot-switch slot has:
//! ```json
//! {"version": 1, "slots": [{"slot": 1, "board": "Fuzz + Delay"},
//!                          {"slot": 2, "board": null}]}
//! ```
//!
//! The number of switch slots is *not* fixed: it is the list of `slot` entries
//! in `switches.json`, which in turn must match the switch slots declared by
//! the pedal configuration (`midi_driver/examples/pedal.cfg`: the `j LV2 N ...`
//! and `j MONO N ...` lines).  Boards are independent of switches and can be
//! assigned to any switch, to several switches, or to none.
//!
//! The generated runtime files (`Initialise`, `pedal_N`, `.names`) are
//! produced by [`emit_files`] from the assignment and the boards.

use crate::{StateError, is_hex_colour};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// One LV2 plugin instance in a board chain.
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct Plugin {
    /// LV2 plugin URI
    pub uri: String,
    /// Control-port values by symbol (raw port units, as `mod-host` takes them)
    #[serde(default)]
    pub params: BTreeMap<String, f32>,
}

/// A Jack connection between two chain endpoints.
///
/// Each end is either a plugin endpoint (`"<plugin index>/<port>"`, e.g.
/// `"0/in"`, `"1/out"`) or a system endpoint (`"capture_1"`, `"playback_1"`).
/// The activation pipes (`system:capture_1 -> board`, `board -> system:playback_1`)
/// are implicit in a serial chain; `pipes` is only for non-serial graphs or
/// to override the implicit order.
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct Pipe(pub String, pub String);

/// One pedalboard: a chain of plugins with their parameters.
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct Board {
    pub version: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    #[serde(default)]
    pub plugins: Vec<Plugin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipes: Vec<Pipe>,
    /// Volume of the board on the mixer, 0.0..=1.0.  It belongs to the
    /// board (not to the switch/effect slot): the main screen's fader writes
    /// it here, and a switch using this board gets this volume.  `None` =
    /// no volume stored yet (fall back to `.state`'s `choices`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
    /// Additive fields 120Pedal does not use itself, kept verbatim through a
    /// load/save round-trip: the mod-ui bridge stores each plugin's canvas
    /// position as `layout: [[x, y], ...]` and the pedalboard canvas as
    /// `size: {"w": .., "h": ..}` in the board JSON.  The local editor ignores
    /// them but must not drop them when it saves the board.
    #[serde(flatten)]
    pub extras: BTreeMap<String, serde_json::Value>,
}

impl Board {
    pub fn new(name: &str) -> Self {
        Self {
            version: 1,
            name: name.to_string(),
            colour: None,
            plugins: Vec::new(),
            pipes: Vec::new(),
            volume: None,
            extras: BTreeMap::new(),
        }
    }

    /// The board's volume clamped to 0.0..=1.0 (the mixer takes that range)
    pub fn volume_or(&self, default: f32) -> f32 {
        self.volume.unwrap_or(default).clamp(0.0, 1.0)
    }
}

/// The board (or none) on one foot switch.
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct SwitchSlot {
    pub slot: u8,
    #[serde(default)]
    pub board: Option<String>,
}

/// Which board each foot-switch slot holds.
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct SwitchAssignment {
    pub version: u32,
    #[serde(default)]
    pub slots: Vec<SwitchSlot>,
}

impl SwitchAssignment {
    /// Slots must be the ones declared by the pedal configuration (the
    /// `j LV2 N ...` / `j MONO N ...` lines), which is what `pedal_cfg_slots`
    /// returns.  Each slot appears once; `board`, when set, names a board
    /// that exists.
    pub fn slot_numbers(&self) -> Vec<u8> {
        let mut v: Vec<u8> = self.slots.iter().map(|s| s.slot).collect();
        v.sort_unstable();
        v
    }
    pub fn board_for(&self, slot: u8) -> Option<&str> {
        self.slots
            .iter()
            .find(|s| s.slot == slot)
            .and_then(|s| s.board.as_deref())
    }
    /// The switches whose board is `name`
    pub fn switches_of(&self, name: &str) -> Vec<u8> {
        let mut v: Vec<u8> = self
            .slots
            .iter()
            .filter(|s| s.board.as_deref() == Some(name))
            .map(|s| s.slot)
            .collect();
        v.sort_unstable();
        v
    }
}

/// Location of the boards directory inside the pedals directory
pub fn boards_dir(pedal_dir: &Path) -> PathBuf {
    pedal_dir.join("boards")
}

/// Location of the switch assignment file
pub fn switches_path(pedal_dir: &Path) -> PathBuf {
    pedal_dir.join("switches.json")
}

/// File name (without `.json`) used to store a board called `name`.
/// Spaces and unsafe characters are replaced by `_`; the `name` field inside
/// the file is the authoritative display name.
pub fn board_file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = stem.trim_matches('.').to_string();
    if stem.is_empty() { "board".to_string() } else { stem }
}

/// Switch slot numbers declared in a `pedal.cfg` (the lines of the form
/// `j LV2 <N> <name>` / `j MONO <N> <name>`), sorted.
pub fn pedal_cfg_slots(text: &str) -> Vec<u8> {
    let mut slots: Vec<u8> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            if parts.next()? != "j" {
                return None;
            }
            let _kind = parts.next()?;
            parts.next()?.parse::<u8>().ok()
        })
        .filter(|n| *n >= 1)
        .collect();
    slots.sort_unstable();
    slots.dedup();
    slots
}

/// Prefix a problem message with the board name
fn check_board_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        Some("board name is empty".to_string())
    } else if trimmed.chars().count() > 24 {
        Some(format!(
            "board name is longer than 24 characters (got {})",
            trimmed.chars().count()
        ))
    } else {
        None
    }
}

/// Check one board in isolation.  Returns one message per problem.
pub fn validate_board(board: &Board) -> Vec<String> {
    let mut problems = Vec::new();
    if board.version != 1 {
        problems.push(format!("version must be 1 (got {})", board.version));
    }
    if let Some(p) = check_board_name(&board.name) {
        problems.push(p);
    }
    if let Some(colour) = &board.colour
        && !is_hex_colour(colour)
    {
        problems.push(format!(
            "colour must be #rrggbb or #rrggbbaa (got {colour:?})"
        ));
    }
    if let Some(volume) = board.volume
        && (!volume.is_finite() || !(0.0..=1.0).contains(&volume))
    {
        problems.push(format!(
            "volume must be between 0.0 and 1.0 (got {volume})"
        ));
    }
    if board.plugins.len() > 512 {
        problems.push("too many plugins in one board".to_string());
    }
    for (i, plugin) in board.plugins.iter().enumerate() {
        if plugin.uri.trim().is_empty() || plugin.uri.contains(char::is_whitespace) {
            problems.push(format!(
                "plugins[{i}]: plugin URI must be non-empty and contain no spaces"
            ));
        }
        for (symbol, value) in &plugin.params {
            if symbol.trim().is_empty() || symbol.contains(char::is_whitespace) {
                problems.push(format!(
                    "plugins[{i}]: parameter symbol {symbol:?} must be non-empty and contain no spaces"
                ));
            }
            if !value.is_finite() {
                problems.push(format!(
                    "plugins[{i}]: parameter {symbol} is not a number"
                ));
            }
        }
    }
    let n = board.plugins.len();
    for (i, Pipe(tail, head)) in board.pipes.iter().enumerate() {
        for end in [tail, head] {
            if end.trim().is_empty() {
                problems.push(format!("pipes[{i}]: empty endpoint"));
            } else if let Some((plugin, _port)) = end.split_once('/') {
                let ok = plugin
                    .parse::<usize>()
                    .map(|idx| idx < n)
                    .unwrap_or(false);
                if !ok {
                    problems.push(format!(
                        "pipes[{i}]: endpoint {end:?} refers to plugin {plugin:?} but the board has {} plugin(s)",
                        n
                    ));
                }
            } else if !end.starts_with("capture_")
                && !end.starts_with("playback_")
                && !end.contains(':')
            {
                problems.push(format!(
                    "pipes[{i}]: endpoint {end:?} is not <plugin>/<port> or capture_N/playback_N"
                ));
            }
        }
    }
    problems
}

/// Check the switch assignment against the slot numbers the pedal has and
/// the board names that exist.  Returns one message per problem.
pub fn validate_assignment(
    assignment: &SwitchAssignment,
    pedal_slots: &[u8],
    board_names: &[String],
) -> Vec<String> {
    let mut problems = Vec::new();
    if assignment.version != 1 {
        problems.push(format!("version must be 1 (got {})", assignment.version));
    }
    if !pedal_slots.is_empty() {
        let declared: HashSet<u8> = pedal_slots.iter().copied().collect();
        let mut seen: HashSet<u8> = HashSet::new();
        for (i, s) in assignment.slots.iter().enumerate() {
            if s.slot == 0 {
                problems.push(format!("slots[{i}]: slot number must be at least 1"));
            }
            if !declared.contains(&s.slot) {
                let list: Vec<String> = pedal_slots.iter().map(|n| n.to_string()).collect();
                problems.push(format!(
                    "slots[{i}]: switch {} is not a switch of this pedal (pedal declares: {})",
                    s.slot,
                    list.join(", ")
                ));
            }
            if !seen.insert(s.slot) {
                problems.push(format!("slots[{i}]: switch {} appears more than once", s.slot));
            }
            if let Some(board) = &s.board
                && !board_names.iter().any(|n| n == board)
            {
                problems.push(format!(
                    "slots[{i}]: board {board:?} does not exist in boards/"
                ));
            }
        }
        // Every switch of the pedal must have an entry (null is allowed)
        for slot in pedal_slots {
            if !seen.contains(slot) {
                problems.push(format!(
                    "switch {slot} has no entry in slots (use \"board\": null for an empty switch)"
                ));
            }
        }
    }
    problems
}

/// Map a validation problem to a `StateError` with the file path
fn invalid(path: &Path, problems: Vec<String>) -> StateError {
    StateError::Invalid(path.to_path_buf(), problems)
}

/// Read a board file (parse only; use [`validate_board`] / [`load_board`])
pub fn read_board_file(path: &Path) -> Result<Board, StateError> {
    let json = fs::read_to_string(path).map_err(|e| StateError::Io(path.to_path_buf(), e.to_string()))?;
    serde_json::from_str(&json).map_err(|e| StateError::Parse(path.to_path_buf(), e.to_string()))
}

/// Load and validate one board file
pub fn load_board(path: &Path) -> Result<Board, StateError> {
    let board = read_board_file(path)?;
    let problems = validate_board(&board);
    if !problems.is_empty() {
        return Err(invalid(path, problems));
    }
    Ok(board)
}

/// Load every `*.json` board in `PEDALS/boards/`.  Missing directory → empty
/// list.  Duplicate board names are reported as an error pointing at the
/// second file.
pub fn load_boards(pedal_dir: &Path) -> Result<Vec<Board>, StateError> {
    let dir = boards_dir(pedal_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(StateError::Io(dir, e.to_string())),
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    let mut boards = Vec::new();
    let mut names: HashMap<String, PathBuf> = HashMap::new();
    for path in files {
        let board = load_board(&path)?;
        if let Some(first) = names.insert(board.name.clone(), path.clone()) {
            return Err(invalid(
                &path,
                vec![format!(
                    "board name {:?} is also used by {}",
                    board.name,
                    first.display()
                )],
            ));
        }
        boards.push(board);
    }
    boards.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(boards)
}

// ---------------------------------------------------------------------------
// Importing mod-ui / ingen `.ttl` pedalboards
// ---------------------------------------------------------------------------

/// One parsed Turtle triple: (subject, predicate, object) with `<...>` and
/// quotes stripped from the object.
pub type Triple = (String, String, String);

/// Parse the subset of Turtle that mod-ui / ingen pedalboards use: `@prefix`,
/// `.`/`;`/`,` statements, `<...>` URIs, blank-node labels and plain literals.
/// Comments (`# ...`) are dropped.  Returns triples with the object as text.
pub fn read_turtle(text: &str) -> Vec<Triple> {
    let mut prefixes: HashMap<String, String> = HashMap::new();
    let mut body = String::new();
    for line in text.lines() {
        // Strip a comment: " #..." (a space then '#') is a comment; a '#'
        // inside <...> (LV2 URIs) is part of the URI
        let mut line = line;
        let mut cut = None;
        let mut in_angle = false;
        for (i, c) in line.char_indices() {
            match c {
                '<' => in_angle = true,
                '>' => in_angle = false,
                '#' if !in_angle => {
                    cut = Some(i);
                    break;
                }
                _ => {}
            }
        }
        if let Some(i) = cut {
            line = &line[..i];
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("@prefix ") {
            let rest = rest.trim_end_matches(" .").trim_end_matches('.').trim();
            if let Some((prefix, uri)) = rest.split_once(char::is_whitespace) {
                let uri = uri
                    .trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .trim_end_matches('#');
                prefixes.insert(prefix.trim_end_matches(':').to_string(), uri.to_string());
            }
            continue;
        }
        body.push_str(trimmed);
        body.push('\n');
    }
    let expand = |prefixes: &HashMap<String, String>, term: &str| -> String {
        let term = term.trim();
        if let Some(inner) = term.strip_prefix('<') {
            // A trailing '>' may have been glued to the following token
            // (`<uri> ;` after ';' handling), so stop at whitespace or '>'.
            let end = inner
                .find(['>', ' ', '\t'])
                .unwrap_or(inner.len());
            return inner[..end].to_string();
        }
        if let Some((p, local)) = term.split_once(':')
            && !term.starts_with('_')
            && let Some(base) = prefixes.get(p)
        {
            return format!("{base}#{local}");
        }
        term.trim_matches('"').to_string()
    };
    let mut triples = Vec::new();
    // Separate the statement separator "." (whether at the end of a line or
    // at the start of the next one) and put every clause on its own line
    let statement_text = body
        .replace("> .", ">\n.")
        .replace(" .", "\n.")
        .replace("> ;", ">\n;")
        .replace("> ,", ">\n,")
        .replace("\n\n", "\n.\n");
    let statement_text = statement_text.replace("\n;", " ;").replace("\n,", " ,");
    for statement in statement_text.split("\n.") {
        // Split on ';' first: each clause has a predicate followed by one or
        // more objects, the first clause also has the subject.
        let mut clauses = statement.split(';').map(str::trim).filter(|c| !c.is_empty());
        let Some(first) = clauses.next() else { continue };
        let mut toks = first.split_whitespace();
        let Some(subject) = toks.next() else { continue };
        let subject = expand(&prefixes, subject);
        let Some(predicate) = toks.next() else { continue };
        let predicate = expand(&prefixes, predicate);
        for obj in toks.collect::<Vec<_>>().join(" ").split(',') {
            let obj = obj.trim();
            if !obj.is_empty() {
                triples.push((subject.clone(), predicate.clone(), expand(&prefixes, obj)));
            }
        }
        for clause in clauses {
            let mut toks = clause.split_whitespace();
            let Some(predicate) = toks.next() else { continue };
            let predicate = expand(&prefixes, predicate);
            for obj in toks.collect::<Vec<_>>().join(" ").split(',') {
                let obj = obj.trim();
                if !obj.is_empty() {
                    triples.push((subject.clone(), predicate.clone(), expand(&prefixes, obj)));
                }
            }
        }
    }
    triples
}

const NS_LV2: &str = "http://lv2plug.in/ns/lv2core#";
const NS_INGEN: &str = "http://drobilla.net/ns/ingen#";

/// Result of converting a `.ttl` pedalboard
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedBoard {
    pub board: Board,
    /// Features that were ignored (shown to the user after the import)
    pub warnings: Vec<String>,
}

/// Convert an ingen/mod-ui `.ttl` pedalboard into a [`Board`].
///
/// Blocks are ordered by their `pedal:instanceNumber` (falling back to the
/// block name), the chain is read from the `ingen:arc` connections
/// (`capture_N` → first plugin → … → `playback_N`), control values from
/// `ingen:value`.  Features that are not represented in a [`Board`] produce
/// warnings: branching graphs keep the main serial chain and list the
/// ignored connections; MIDI and other non-audio connections are ignored;
/// plugin state resources (`preset`, `lv2:state`) are not imported.
pub fn import_ttl(text: &str, fallback_name: &str) -> ImportedBoard {
    let triples = read_turtle(text);
    let mut warnings: Vec<String> = Vec::new();

    let mut block_name = String::new();
    for (s, p, o) in &triples {
        if p == "http://usefulinc.com/ns/doap#name" && s.is_empty() {
            block_name = o.clone();
        }
    }
    let mut name: String = if block_name.is_empty() {
        fallback_name.to_string()
    } else {
        block_name
    };
    if name.chars().count() > 24 {
        name = name.chars().take(24).collect();
    }

    // Blocks: subjects with lv2:prototype: (subject, uri, instance number)
    let mut blocks: Vec<(String, String, Option<i64>)> = Vec::new();
    for (s, p, o) in &triples {
        if p.as_str() == format!("{NS_LV2}prototype") {
            let inst = triples
                .iter()
                .find(|(ts, tp, _)| {
                    ts == s
                        && tp == "http://moddevices.com/ns/modpedal#instanceNumber"
                })
                .and_then(|(_, _, v)| v.parse::<i64>().ok());
            blocks.push((s.clone(), o.clone(), inst));
        }
    }
    if blocks.is_empty() {
        warnings.push("no plugins found in the pedalboard".to_string());
    }
    blocks.sort_by(|a, b| match (a.2, b.2) {
        (Some(x), Some(y)) => x.cmp(&y),
        _ => a.0.cmp(&b.0),
    });
    let block_index: HashMap<String, usize> = blocks
        .iter()
        .enumerate()
        .map(|(i, (s, _, _))| (s.clone(), i))
        .collect();

    // Arcs: blank node -> tail, head
    let mut arc_nodes: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for (s, p, o) in &triples {
        if p.as_str() == format!("{NS_INGEN}tail") {
            arc_nodes.entry(s.clone()).or_default().0 = Some(o.clone());
        } else if p.as_str() == format!("{NS_INGEN}head") {
            arc_nodes.entry(s.clone()).or_default().1 = Some(o.clone());
        }
    }
    let mut arcs: Vec<(String, String)> = Vec::new();
    for (_, (t, h)) in arc_nodes {
        if let (Some(t), Some(h)) = (t, h) {
            if t.contains("midi") || h.contains("midi") {
                warnings.push(format!("MIDI connection {t} → {h} ignored"));
                continue;
            }
            arcs.push((t, h));
        }
    }

    // Endpoint "<block>/<port>" → (block index, port)
    let parse_endpoint = |raw: &str| -> Option<(usize, String)> {
        let (block, port) = raw.split_once('/')?;
        // Blocks may be written as `<effect_10> ...` (the angle brackets keep
        // the URI form in the triple) or bare labels.
        let block = block.trim_matches(|c| c == '<' || c == '>');
        let idx = *block_index.get(block)?;
        Some((idx, port.to_string()))
    };

    let mut chain_next: HashMap<usize, (usize, String, String)> = HashMap::new();
    let mut chain_prev: HashMap<usize, String> = HashMap::new();
    let mut chain_first: Option<(usize, String)> = None;
    let mut chain_last: Option<(usize, String)> = None;
    let mut extra_inputs: Vec<(String, String)> = Vec::new();
    let mut extra_outputs: Vec<(String, String)> = Vec::new();
    for (tail, head) in &arcs {
        let t = parse_endpoint(tail);
        let h = parse_endpoint(head);
        match (t, h) {
            (None, Some((idx, in_port))) => {
                if chain_first.is_some() {
                    warnings.push(format!(
                        "extra input connection {tail} → {head} kept as a pipe"
                    ));
                    extra_inputs.push((tail.clone(), head.clone()));
                } else {
                    chain_first = Some((idx, in_port.clone()));
                    chain_prev.insert(idx, in_port);
                }
            }
            (Some((idx, out_port)), None) => {
                if chain_last.is_some() {
                    warnings.push(format!(
                        "extra output connection {tail} → {head} kept as a pipe"
                    ));
                    extra_outputs.push((tail.clone(), head.clone()));
                } else {
                    chain_last = Some((idx, out_port));
                }
            }
            (Some((a, out_port)), Some((b, in_port))) => {
                if a == b {
                    warnings.push(format!("self connection {tail} → {head} ignored"));
                } else if chain_next.contains_key(&a) || chain_prev.contains_key(&b) {
                    warnings.push(format!(
                        "parallel connection {tail} → {head} ignored (only serial chains are imported)"
                    ));
                } else {
                    chain_next.insert(a, (b, out_port, in_port.clone()));
                    chain_prev.insert(b, in_port);
                }
            }
            (None, None) => {
                warnings.push(format!("system connection {tail} → {head} ignored"));
            }
        }
    }

    // Walk the chain from the capture end; anything unreachable is appended
    let mut order: Vec<usize> = Vec::new();
    let mut visited = vec![false; blocks.len()];
    if let Some((first, _)) = &chain_first {
        let mut cur = Some(*first);
        while let Some(i) = cur {
            if visited[i] {
                break;
            }
            visited[i] = true;
            order.push(i);
            cur = chain_next.get(&i).map(|(n, _, _)| *n);
        }
    }
    for i in 0..blocks.len() {
        if !visited[i] {
            if !order.is_empty() {
                warnings.push(format!(
                    "plugin {} is not connected to the chain; appended at the end",
                    blocks[i].0
                ));
            }
            visited[i] = true;
            order.push(i);
        }
    }
    let mut new_index: HashMap<usize, usize> = HashMap::new();
    for (new_i, old_i) in order.iter().enumerate() {
        new_index.insert(*old_i, new_i);
    }

    // Plugins with their control values
    let mut plugins: Vec<Plugin> = Vec::new();
    for old_i in &order {
        let (subject, uri, _) = &blocks[*old_i];
        let prefix = format!("{subject}/");
        let uri = uri.trim_matches(|c| c == '<' || c == '>').to_string();
        let mut params: BTreeMap<String, f32> = BTreeMap::new();
        let mut state_seen = false;
        for (s, p, o) in &triples {
            if p == "http://moddevices.com/ns/modpedal#preset" && s == subject && !o.is_empty() {
                state_seen = true;
            }
            if p.as_str() == format!("{NS_INGEN}value")
                && let Some(port) = s.strip_prefix(&prefix)
                && let Ok(v) = o.parse::<f32>()
            {
                params.insert(port.to_string(), v);
            }
            if p == "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"
                && o.as_str() == format!("{NS_LV2}state")
                && s.contains(subject.as_str())
            {
                state_seen = true;
            }
        }
        if state_seen {
            warnings.push(format!(
                "plugin state (files, presets) for {subject} is not imported"
            ));
        }
        plugins.push(Plugin {
            uri: uri.clone(),
            params,
        });
    }

    // Pipes: serial links whose ports/order differ from the default in/out
    // implicit chain, plus extra input/output connections
    let mut pipes: Vec<Pipe> = Vec::new();
    for (old_a, (old_b, out_port, in_port)) in &chain_next {
        let (Some(a), Some(b)) = (new_index.get(old_a), new_index.get(old_b)) else {
            continue;
        };
        if *b != a + 1 || out_port != "out" || in_port != "in" {
            pipes.push(Pipe(format!("{a}/{out_port}"), format!("{b}/{in_port}")));
        }
    }
    // Rewrite block names in extra-pipe endpoints to plugin indices
    let rewrite = |raw: &str| -> String {
        match raw.split_once('/') {
            Some((block, port)) => {
                let block = block.trim_matches(|c| c == '<' || c == '>');
                match block_index.get(block).and_then(|i| new_index.get(i)) {
                    Some(i) => format!("{i}/{port}"),
                    None => raw.to_string(),
                }
            }
            None => raw.trim_matches(|c| c == '<' || c == '>').to_string(),
        }
    };
    for (t, h) in extra_inputs {
        pipes.push(Pipe(rewrite(&t), rewrite(&h)));
    }
    for (t, h) in extra_outputs {
        pipes.push(Pipe(rewrite(&t), rewrite(&h)));
    }
    let _ = (chain_prev, chain_last, chain_first);
    ImportedBoard {
        board: Board {
            version: 1,
            name,
            colour: None,
            plugins,
            pipes,
            volume: None,
            extras: Default::default(),
        },
        warnings,
    }
}

/// Write one board to `PEDALS/boards/<stem>.json` (atomically: temp + rename)
pub fn save_board(board: &Board, pedal_dir: &Path) -> Result<PathBuf, StateError> {
    let problems = validate_board(board);
    if !problems.is_empty() {
        return Err(invalid(&boards_dir(pedal_dir), problems));
    }
    let dir = boards_dir(pedal_dir);
    fs::create_dir_all(&dir).map_err(|e| StateError::Io(dir.clone(), e.to_string()))?;
    // Overwrite the file that already holds this board (by its `name`
    // field), whatever its file name is: boards may have been written by
    // hand or by the starter files with a different stem (e.g. a space
    // instead of `_`).  Writing a second file with the sanitised stem would
    // leave two files with the same board name and `load_boards` rejects
    // that.
    let existing = fs::read_dir(&dir).ok().and_then(|entries| {
        entries.flatten().find_map(|e| {
            let path = e.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            let text = fs::read_to_string(&path).ok()?;
            let other: Board = serde_json::from_str(&text).ok()?;
            (other.name == board.name).then_some(path)
        })
    });
    let path = existing.unwrap_or_else(|| dir.join(format!("{}.json", board_file_stem(&board.name))));
    let json = serde_json::to_string_pretty(board)
        .map_err(|e| StateError::Io(path.clone(), e.to_string()))?;
    write_atomic(&path, json.as_bytes()).map_err(|e| StateError::Io(path.clone(), e.to_string()))?;
    Ok(path)
}

/// Store the mixer volume (clamped to 0.0..=1.0) in the board called `name`.
/// Returns `Ok(None)` when no board has that name (nothing is written).
pub fn set_board_volume(name: &str, volume: f32, pedal_dir: &Path) -> Result<Option<f32>, StateError> {
    let mut boards = load_boards(pedal_dir)?;
    let Some(board) = boards.iter_mut().find(|b| b.name == name) else {
        return Ok(None);
    };
    let volume = volume.clamp(0.0, 1.0);
    board.volume = Some(volume);
    save_board(board, pedal_dir)?;
    Ok(Some(volume))
}

/// Remove the board file for `name` (searching by the `name` field inside the
/// JSON files, not just by file stem)
pub fn delete_board(name: &str, pedal_dir: &Path) -> Result<bool, StateError> {
    let dir = boards_dir(pedal_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(false);
    };
    let mut removed = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(board) = read_board_file(&path)
            && board.name == name
        {
            fs::remove_file(&path).map_err(|e| StateError::Io(path.clone(), e.to_string()))?;
            removed = true;
        }
    }
    Ok(removed)
}

/// Rename a board (moves its file and updates `switches.json`)
pub fn rename_board(old: &str, new: &str, pedal_dir: &Path) -> Result<(), StateError> {
    let boards = load_boards(pedal_dir)?;
    let Some(mut board) = boards.into_iter().find(|b| b.name == old) else {
        return Err(invalid(
            &boards_dir(pedal_dir),
            vec![format!("board {old:?} does not exist")],
        ));
    };
    if let Some(p) = check_board_name(new) {
        return Err(invalid(&boards_dir(pedal_dir), vec![p]));
    }
    if new != old && load_boards(pedal_dir)?.iter().any(|b| b.name == new) {
        return Err(invalid(
            &boards_dir(pedal_dir),
            vec![format!("board {new:?} already exists")],
        ));
    }
    board.name = new.to_string();
    // Save the new file under the new name, then remove the old one
    save_board(&board, pedal_dir)?;
    if new != old {
        delete_board(old, pedal_dir)?;
        // Update switches.json directly: the old name is no longer a board
        // file, so the normal validation would reject the intermediate state
        if let Some(mut assignment) = read_switches_file(pedal_dir)? {
            let mut changed = false;
            for s in assignment.slots.iter_mut() {
                if s.board.as_deref() == Some(old) {
                    s.board = Some(new.to_string());
                    changed = true;
                }
            }
            if changed {
                let path = switches_path(pedal_dir);
                let json = serde_json::to_string_pretty(&assignment)
                    .map_err(|e| StateError::Io(path.clone(), e.to_string()))?;
                write_atomic(&path, json.as_bytes())
                    .map_err(|e| StateError::Io(path, e.to_string()))?;
            }
        }
    }
    Ok(())
}

/// Duplicate a board under a free name (e.g. "Name 2")
pub fn duplicate_board(source: &str, pedal_dir: &Path) -> Result<Board, StateError> {
    let boards = load_boards(pedal_dir)?;
    let Some(board) = boards.iter().find(|b| b.name == source) else {
        return Err(invalid(
            &boards_dir(pedal_dir),
            vec![format!("board {source:?} does not exist")],
        ));
    };
    let mut n = 2;
    let new_name = loop {
        let candidate = format!("{} {n}", source.chars().take(20).collect::<String>());
        if !boards.iter().any(|b| b.name == candidate) {
            break candidate;
        }
        n += 1;
    };
    let mut copy = board.clone();
    copy.name = new_name;
    save_board(&copy, pedal_dir)?;
    Ok(copy)
}

/// Write a file atomically (temp file in the same directory + rename)
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp.{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or(""),
        std::process::id()
    ));
    let mut f = fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all().ok();
    drop(f);
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Read `PEDALS/switches.json` (parse only)
pub fn read_switches_file(pedal_dir: &Path) -> Result<Option<SwitchAssignment>, StateError> {
    let path = switches_path(pedal_dir);
    match fs::read_to_string(&path) {
        Ok(json) => serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| StateError::Parse(path, e.to_string())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(StateError::Io(path, e.to_string())),
    }
}

/// Load and validate `PEDALS/switches.json`.  A missing file yields an
/// assignment with one empty (`null`) entry per switch declared in
/// `PEDALS/../midi_driver/examples/pedal.cfg` (or `$PEDAL_CFG`), or none
/// when there is no pedal config.
pub fn load_assignment(pedal_dir: &Path) -> Result<SwitchAssignment, StateError> {
    let pedal_slots = pedal_slots_for(pedal_dir);
    match read_switches_file(pedal_dir)? {
        Some(assignment) => {
            let boards = load_boards(pedal_dir)?;
            let names: Vec<String> = boards.into_iter().map(|b| b.name).collect();
            let problems = validate_assignment(&assignment, &pedal_slots, &names);
            if !problems.is_empty() {
                return Err(invalid(&switches_path(pedal_dir), problems));
            }
            Ok(assignment)
        }
        None => Ok(default_assignment(&pedal_slots)),
    }
}

/// An assignment with every switch of `pedal_slots` holding no board
pub fn default_assignment(pedal_slots: &[u8]) -> SwitchAssignment {
    SwitchAssignment {
        version: 1,
        slots: pedal_slots
            .iter()
            .map(|slot| SwitchSlot {
                slot: *slot,
                board: None,
            })
            .collect(),
    }
}

/// The switch slots the pedal declares: from `$QZN3T_PEDAL_CFG` or a
/// `pedal.cfg` in `PEDALS/`, `../midi_driver/examples/pedal.cfg`, or the
/// repository's `midi_driver/examples/pedal.cfg` (found from the executable
/// location).  Falls back to the slot numbers present in `pedal_<N>` files.
pub fn pedal_slots_for(pedal_dir: &Path) -> Vec<u8> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(cfg) = std::env::var_os("QZN3T_PEDAL_CFG").filter(|c| !c.is_empty()) {
        candidates.push(PathBuf::from(cfg));
    }
    candidates.push(pedal_dir.join("pedal.cfg"));
    if let Some(parent) = pedal_dir.parent() {
        candidates.push(parent.join("midi_driver/examples/pedal.cfg"));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            let c = ancestor.join("midi_driver/examples/pedal.cfg");
            if c.is_file() {
                candidates.push(c);
                break;
            }
        }
    }
    for cfg in candidates {
        if let Ok(text) = fs::read_to_string(&cfg) {
            let slots = pedal_cfg_slots(&text);
            if !slots.is_empty() {
                return slots;
            }
        }
    }
    // Fallback: existing pedal_<N> activation files (MONO boards without one
    // are not listed)
    let mut slots: Vec<u8> = fs::read_dir(pedal_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let n = name.strip_prefix("pedal_")?.parse::<u8>().ok()?;
                    (n >= 1).then_some(n)
                })
                .collect()
        })
        .unwrap_or_default();
    slots.sort_unstable();
    slots.dedup();
    slots
}

/// Write and validate `PEDALS/switches.json`
pub fn save_assignment(assignment: &SwitchAssignment, pedal_dir: &Path) -> Result<(), StateError> {
    let path = switches_path(pedal_dir);
    let pedal_slots = pedal_slots_for(pedal_dir);
    let boards = load_boards(pedal_dir)?;
    let names: Vec<String> = boards.into_iter().map(|b| b.name).collect();
    let problems = validate_assignment(assignment, &pedal_slots, &names);
    if !problems.is_empty() {
        return Err(invalid(&path, problems));
    }
    let mut sorted = assignment.clone();
    sorted.slots.sort_by_key(|s| s.slot);
    let json = serde_json::to_string_pretty(&sorted)
        .map_err(|e| StateError::Io(path.clone(), e.to_string()))?;
    write_atomic(&path, json.as_bytes()).map_err(|e| StateError::Io(path.clone(), e.to_string()))?;
    Ok(())
}

/// The generated text files for the running system
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedFiles {
    /// `PEDALS/Initialise`
    pub initialise: String,
    /// `PEDALS/pedal_<slot>` → contents (only for switches holding a board)
    pub activations: BTreeMap<u8, String>,
    /// `PEDALS/.names`
    pub names: HashMap<u8, crate::SlotName>,
}

/// How one plugin in a board is wired (port names are only known to the
/// catalogue; these are the defaults `cfgEffects`/`getLV2` used: `in`/`out`).
const DEFAULT_IN: &str = "in";
const DEFAULT_OUT: &str = "out";

/// Instance allocation for a switch: the base number is `slot * SLOT_STRIDE`
/// so existing boards keep their historical `effect_N` names (`slot 1` uses
/// 1..8, `slot 2` uses 13..16, `slot 3` 13.., `slot 4` 16.. in the old
/// `cfgEffects` numbering — see the unit tests).  The allocation is
/// deterministic: slot order, then chain order.
pub const SLOT_STRIDE: u16 = 8;

/// Pure allocation over explicit chain lengths: `(slot, chain_len)` in slot
/// order.  Each slot starts at its base number; if a previous long chain
/// reached past that base the slot continues from the next free number.
pub fn allocate_with(chains: &[(u8, usize)]) -> BTreeMap<(u8, usize), u16> {
    let mut out = BTreeMap::new();
    let mut next_free: u16 = 1;
    for (slot, len) in chains {
        let base = (*slot as u16 - 1).saturating_mul(SLOT_STRIDE) + 1;
        let mut n = base.max(next_free);
        for i in 0..*len {
            out.insert((*slot, i), n);
            n = n.saturating_add(1);
        }
        next_free = n;
    }
    out
}

/// Chain lengths for the assigned boards
pub fn assigned_chains(assignment: &SwitchAssignment, boards: &[Board]) -> Vec<(u8, usize)> {
    let by_name: HashMap<&str, &Board> = boards.iter().map(|b| (b.name.as_str(), b)).collect();
    assignment
        .slots
        .iter()
        .filter_map(|s| {
            let board = s.board.as_deref().and_then(|n| by_name.get(n))?;
            Some((s.slot, board.plugins.len()))
        })
        .collect()
}

/// Instance numbers for the assigned boards of `assignment`
pub fn instance_numbers(assignment: &SwitchAssignment, boards: &[Board]) -> BTreeMap<(u8, usize), u16> {
    allocate_with(&assigned_chains(assignment, boards))
}

/// The Jack ports of a plugin instance, given its index in the chain.
/// A simple chain uses the first audio input and output (`effect_N:in` /
/// `effect_N:out`, as `getLV2` did).
pub fn plugin_in_port(instance: u16) -> String {
    format!("effect_{instance}:{DEFAULT_IN}")
}
pub fn plugin_out_port(instance: u16) -> String {
    format!("effect_{instance}:{DEFAULT_OUT}")
}

/// Generate `Initialise`, the `pedal_<slot>` activation files and `.names`
/// from the switch assignment and the boards.
///
/// - `Initialise`: for every switch in slot order and every plugin in chain
///   order, `mh add <uri> <instance>` lines then `mh param_set <instance>
///   <symbol> <value>` lines (params sorted by symbol for determinism), then
///   `jack <from> <to>` internal pipes for chains with more than one plugin.
/// - `pedal_<slot>`: `system:capture_1 effect_<first>:in` and
///   `effect_<last>:out system:playback_1` (or the explicit `pipes` of the
///   board when present).  Empty (null) switches get no file.
/// - `.names`: one entry per switch holding a board, with the board's name
///   and colour.
pub fn emit_files(assignment: &SwitchAssignment, boards: &[Board]) -> GeneratedFiles {
    let by_name: HashMap<&str, &Board> = boards.iter().map(|b| (b.name.as_str(), b)).collect();
    let chains = assigned_chains(assignment, boards);
    let numbers = allocate_with(&chains);
    let mut adds = Vec::new();
    let mut params = Vec::new();
    let mut jacks = Vec::new();
    let mut activations = BTreeMap::new();
    let mut names: HashMap<u8, crate::SlotName> = HashMap::new();

    for s in &assignment.slots {
        let Some(board_name) = s.board.as_deref() else {
            continue;
        };
        let Some(board) = by_name.get(board_name) else {
            continue;
        };
        if board.plugins.is_empty() {
            continue;
        }
        let first = numbers[&(s.slot, 0)];
        let last = numbers[&(s.slot, board.plugins.len() - 1)];
        for (i, plugin) in board.plugins.iter().enumerate() {
            let instance = numbers[&(s.slot, i)];
            adds.push(format!("mh add {} {}", plugin.uri, instance));
            for (symbol, value) in &plugin.params {
                params.push(format!("mh param_set {} {} {value:.6}", instance, symbol));
            }
        }
        // Internal pipes: the board's explicit pipes, or the implicit serial
        // chain out → in between consecutive plugins
        let mut internal: Vec<(String, String)> = Vec::new();
        let mut external: Vec<(String, String)> = Vec::new();
        if board.pipes.is_empty() {
            for i in 0..board.plugins.len().saturating_sub(1) {
                let a = plugin_out_port(numbers[&(s.slot, i)]);
                let b = plugin_in_port(numbers[&(s.slot, i + 1)]);
                internal.push((a, b));
            }
            external.push(("system:capture_1".to_string(), plugin_in_port(first)));
            external.push((plugin_out_port(last), "system:playback_1".to_string()));
        } else {
            for Pipe(tail, head) in &board.pipes {
                let resolve = |end: &str| -> String {
                    if let Some((idx, port)) = end.split_once('/')
                        && let Ok(idx) = idx.parse::<usize>()
                        && let Some(instance) = numbers.get(&(s.slot, idx))
                    {
                        return format!("effect_{instance}:{port}");
                    }
                    if end.starts_with("capture_") || end.starts_with("playback_") {
                        return format!("system:{end}");
                    }
                    end.to_string()
                };
                let t = resolve(tail);
                let h = resolve(head);
                let tail_system = t.starts_with("system:");
                let head_system = h.starts_with("system:");
                if tail_system || head_system {
                    external.push((t, h));
                } else {
                    internal.push((t, h));
                }
            }
            // Ensure the chain is fed and drained when the pipes do not say
            if !external.iter().any(|(a, _)| a.starts_with("system:capture_")) {
                external.push(("system:capture_1".to_string(), plugin_in_port(first)));
            }
            if !external.iter().any(|(_, b)| b.starts_with("system:playback_")) {
                external.push((plugin_out_port(last), "system:playback_1".to_string()));
            }
        }
        internal.sort();
        internal.dedup();
        jacks.extend(internal.into_iter().map(|(a, b)| format!("jack {a} {b}")));
        external.sort();
        external.dedup();
        let activation: String = external
            .into_iter()
            .map(|(a, b)| format!("{a} {b}"))
            .collect::<Vec<_>>()
            .join("\n");
        activations.insert(s.slot, format!("{activation}\n"));
        names.insert(
            s.slot,
            crate::SlotName {
                name: board.name.clone(),
                colour: board.colour.clone(),
            },
        );
    }

    let mut initialise = String::new();
    for line in adds.iter().chain(params.iter()).chain(jacks.iter()) {
        let _ = writeln!(initialise, "{line}");
    }
    GeneratedFiles {
        initialise,
        activations,
        names,
    }
}

/// Write the generated files into `pedal_dir`:
/// - `Initialise`
/// - `pedal_<slot>` for each switch holding a board (stale `pedal_<N>` files
///   for switches no longer holding one are removed)
/// - `.names`
/// `pedal_1`-style activation files for MONO switches are left alone: the
/// generator only manages switches whose board is an LV2 board.
pub fn write_generated_files(
    assignment: &SwitchAssignment,
    boards: &[Board],
    pedal_dir: &Path,
) -> Result<GeneratedFiles, StateError> {
    let generated = emit_files(assignment, boards);
    let write = |path: &Path, content: &[u8]| -> Result<(), StateError> {
        write_atomic(path, content).map_err(|e| StateError::Io(path.to_path_buf(), e.to_string()))
    };
    let init = pedal_dir.join("Initialise");
    write(&init, generated.initialise.as_bytes())?;
    for (slot, content) in &generated.activations {
        let path = pedal_dir.join(format!("pedal_{slot}"));
        write(&path, content.as_bytes())?;
    }
    // An unassigned switch still needs its `pedal_<slot>` file: `jack_midi`
    // lists it in `pedal.cfg` and would reject a missing file.  An empty file
    // routes nothing for that switch (and clears a previous board's pipes).
    for s in &assignment.slots {
        if !generated.activations.contains_key(&s.slot) {
            write(&pedal_dir.join(format!("pedal_{}", s.slot)), b"")?;
        }
    }
    let names_json = serde_json::to_string(&generated.names)
        .map_err(|e| StateError::Io(crate::names_path(pedal_dir), e.to_string()))?;
    write(&crate::names_path(pedal_dir), names_json.as_bytes())?;
    // jack_midi's switch table for the generated files (read from
    // `PEDALS/pedal.cfg` in preference to `midi_driver/examples/pedal.cfg`)
    write(
        &pedal_dir.join("pedal.cfg"),
        pedal_cfg_text(assignment).as_bytes(),
    )?;
    Ok(generated)
}

/// The `pedal.cfg` (jack_midi's switch table) for the generated files: one
/// `j LV2 <slot> pedal_<slot>` line per switch slot in `assignment` (an empty
/// slot still gets its entry, pointing at its empty `pedal_<N>` file).
pub fn pedal_cfg_text(assignment: &SwitchAssignment) -> String {
    let mut out = String::new();
    for s in &assignment.slots {
        let _ = writeln!(out, "j LV2 {} pedal_{}", s.slot, s.slot);
    }
    out
}

/// Print the generated files to `out` in `cfgEffects`' `Initialise` style
/// (used by the CLI and tests)
pub fn format_files(generated: &GeneratedFiles) -> String {
    let mut out = String::new();
    out.push_str("--- Initialise ---\n");
    out.push_str(&generated.initialise);
    for (slot, content) in &generated.activations {
        let _ = writeln!(out, "--- pedal_{slot} ---");
        out.push_str(content);
    }
    out.push_str("--- .names ---\n");
    if let Ok(json) = serde_json::to_string(&generated.names) {
        out.push_str(&json);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pedal-boards-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plugin(uri: &str, params: &[(&str, f32)]) -> Plugin {
        Plugin {
            uri: uri.to_string(),
            params: params.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        }
    }

    fn board(name: &str, colour: Option<&str>, plugins: Vec<Plugin>) -> Board {
        Board {
            version: 1,
            name: name.to_string(),
            colour: colour.map(str::to_string),
            plugins,
            pipes: Vec::new(),
            volume: None,
            extras: Default::default(),
        }
    }

    fn pedal_cfg(slots: &[u8]) -> String {
        slots
            .iter()
            .map(|n| format!("j LV2 {n} pedal_{n}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn pedal_cfg_slots_are_data_not_constant() {
        assert_eq!(pedal_cfg_slots(&pedal_cfg(&[1, 2, 3, 4])), vec![1, 2, 3, 4]);
        assert_eq!(pedal_cfg_slots(&pedal_cfg(&[1, 2])), vec![1, 2]);
        assert_eq!(
            pedal_cfg_slots(&pedal_cfg(&[1, 2, 3, 4, 5, 6, 7, 8])),
            vec![1, 2, 3, 4, 5, 6, 7, 8]
        );
        let mixed = "j LV2 1 pedal_1\nj MONO 2 chorus\nj LV2 4  pedal_4\n";
        assert_eq!(pedal_cfg_slots(mixed), vec![1, 2, 4]);
    }

    #[test]
    fn board_validation_rules() {
        let mut b = board("Clean", Some("#e55353"), vec![plugin("http://x/p", &[("A", 1.0)])]);
        assert!(validate_board(&b).is_empty());
        b.name = "".into();
        assert!(validate_board(&b).iter().any(|m| m.contains("empty")));
        b.name = "x".repeat(25);
        assert!(validate_board(&b).iter().any(|m| m.contains("longer than 24")));
        b.name = "Ok".into();
        b.colour = Some("red".into());
        assert!(validate_board(&b).iter().any(|m| m.contains("colour")));
        b.colour = None;
        b.plugins[0].uri = "  ".into();
        assert!(validate_board(&b).iter().any(|m| m.contains("URI")));
        b.plugins[0].uri = "http://x/p".into();
        b.plugins[0].params.insert("BAD SYM".into(), 1.0);
        assert!(validate_board(&b).iter().any(|m| m.contains("parameter symbol")));
        // Boards do not need plugins to be valid (a board being built)
        let empty = board("Empty", None, vec![]);
        assert!(validate_board(&empty).is_empty());
        // Volume, when stored, must be in 0.0..=1.0
        let mut vol = board("Vol", None, vec![]);
        vol.volume = Some(0.75);
        assert!(validate_board(&vol).is_empty());
        vol.volume = Some(1.5);
        assert!(validate_board(&vol).iter().any(|m| m.contains("volume")), "{:?}", validate_board(&vol));
        vol.volume = Some(f32::NAN);
        assert!(validate_board(&vol).iter().any(|m| m.contains("volume")));
    }

    #[test]
    fn board_volume_is_stored_in_the_board_file() {
        let dir = temp_dir("volume");
        let b = board("Drive", Some("#e55353"), vec![plugin("http://x/a", &[])]);
        save_board(&b, &dir).unwrap();
        // No volume stored yet: the field is omitted from the file and
        // loading gives None
        let text = std::fs::read_to_string(dir.join("boards/Drive.json")).unwrap();
        assert!(!text.contains("volume"), "{text}");
        assert_eq!(load_boards(&dir).unwrap()[0].volume, None);
        // The front end stores the fader value in the board
        assert_eq!(set_board_volume("Drive", 0.7, &dir).unwrap(), Some(0.7));
        let loaded = load_boards(&dir).unwrap();
        assert_eq!(loaded[0].volume, Some(0.7));
        let text = std::fs::read_to_string(dir.join("boards/Drive.json")).unwrap();
        assert!(text.contains("\"volume\": 0.7"), "{text}");
        // Clamped to the mixer range
        assert_eq!(set_board_volume("Drive", 2.0, &dir).unwrap(), Some(1.0));
        assert_eq!(load_boards(&dir).unwrap()[0].volume, Some(1.0));
        // Unknown board: nothing written
        assert_eq!(set_board_volume("Nope", 0.3, &dir).unwrap(), None);
        // A file without the field (older boards) still loads
        std::fs::write(
            dir.join("boards/Old.json"),
            r#"{"version":1,"name":"Old","plugins":[]}"#,
        )
        .unwrap();
        assert_eq!(
            load_boards(&dir).unwrap().iter().find(|b| b.name == "Old").unwrap().volume,
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn assignment_validation_any_switch_count() {
        let boards = vec![
            board("A", None, vec![plugin("http://x/a", &[])]),
            board("B", None, vec![plugin("http://x/b", &[])]),
            board("C", None, vec![plugin("http://x/c", &[])]),
        ];
        let names: Vec<String> = boards.iter().map(|b| b.name.clone()).collect();
        // 2, 4 and 8 switches
        for n in [2u8, 4, 8] {
            let slots: Vec<u8> = (1..=n).collect();
            let mut assignment = default_assignment(&slots);
            assignment.slots[0].board = Some("A".into());
            assignment.slots[1].board = Some("A".into()); // a board may be on two switches
            if n >= 4 {
                assignment.slots[3].board = Some("C".into());
            }
            assert!(
                validate_assignment(&assignment, &slots, &names).is_empty(),
                "n={n}: {:?}",
                validate_assignment(&assignment, &slots, &names)
            );
            // Wrong switch number for this pedal
            if n == 2 {
                let mut bad = assignment.clone();
                bad.slots.push(SwitchSlot { slot: 3, board: None });
                let p = validate_assignment(&bad, &slots, &names);
                assert!(p.iter().any(|m| m.contains("not a switch")), "{p:?}");
            }
        }
        // Missing switch entry, duplicate switch, unknown board
        let slots = vec![1, 2];
        let bad = SwitchAssignment {
            version: 1,
            slots: vec![
                SwitchSlot { slot: 1, board: Some("Nope".into()) },
                SwitchSlot { slot: 1, board: None },
            ],
        };
        let p = validate_assignment(&bad, &slots, &names);
        assert!(p.iter().any(|m| m.contains("does not exist")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("more than once")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("switch 2 has no entry")), "{p:?}");
    }

    #[test]
    fn emit_files_serial_chain_matches_cfg_effects_shape() {
        let boards = vec![
            board(
                "Fuzz",
                Some("#e55353"),
                vec![
                    plugin("http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_", &[("DRIVE", 0.5), ("LEVEL", -2.0)]),
                    plugin("http://guitarix.sourceforge.net/plugins/gxts9#ts9sim", &[("BYPASS", 1.0)]),
                ],
            ),
            board("Clean", None, vec![plugin("http://x/clean", &[])]),
        ];
        let assignment = SwitchAssignment {
            version: 1,
            slots: vec![
                SwitchSlot { slot: 1, board: Some("Fuzz".into()) },
                SwitchSlot { slot: 2, board: Some("Clean".into()) },
                SwitchSlot { slot: 3, board: None },
                SwitchSlot { slot: 4, board: Some("Fuzz".into()) },
            ],
        };
        let files = emit_files(&assignment, &boards);
        // Slot 1: instances 1,2; slot 2: instance 9; slot 4: 25,26
        assert_eq!(
            files.initialise,
            "mh add http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_ 1\n\
             mh add http://guitarix.sourceforge.net/plugins/gxts9#ts9sim 2\n\
             mh add http://x/clean 9\n\
             mh add http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_ 25\n\
             mh add http://guitarix.sourceforge.net/plugins/gxts9#ts9sim 26\n\
             mh param_set 1 DRIVE 0.500000\n\
             mh param_set 1 LEVEL -2.000000\n\
             mh param_set 2 BYPASS 1.000000\n\
             mh param_set 25 DRIVE 0.500000\n\
             mh param_set 25 LEVEL -2.000000\n\
             mh param_set 26 BYPASS 1.000000\n\
             jack effect_1:out effect_2:in\n\
             jack effect_25:out effect_26:in\n"
        );
        assert_eq!(
            files.activations[&1],
            "effect_2:out system:playback_1\nsystem:capture_1 effect_1:in\n"
        );
        assert_eq!(
            files.activations[&2],
            "effect_9:out system:playback_1\nsystem:capture_1 effect_9:in\n"
        );
        assert!(!files.activations.contains_key(&3));
        assert_eq!(
            files.activations[&4],
            "effect_26:out system:playback_1\nsystem:capture_1 effect_25:in\n"
        );
        assert_eq!(files.names[&1].name, "Fuzz");
        assert_eq!(files.names[&1].colour.as_deref(), Some("#e55353"));
        assert_eq!(files.names[&2].name, "Clean");
        assert!(!files.names.contains_key(&3));
    }

    #[test]
    fn emit_files_two_and_eight_switches() {
        let boards = vec![board("Chain", None, vec![plugin("http://x/p", &[("A", 1.0)])])];
        for n in [2u8, 8] {
            let slots: Vec<u8> = (1..=n).collect();
            let mut assignment = default_assignment(&slots);
            for (i, s) in assignment.slots.iter_mut().enumerate() {
                if i % 2 == 0 {
                    s.board = Some("Chain".into());
                }
            }
            let files = emit_files(&assignment, &boards);
            let adds = files.initialise.lines().filter(|l| l.starts_with("mh add")).count();
            assert_eq!(adds, n.div_ceil(2) as usize, "n={n}");
            assert_eq!(files.activations.len(), n.div_ceil(2) as usize);
            assert_eq!(files.names.len(), n.div_ceil(2) as usize);
            // every slot number uses its own instance number
            for (i, slot) in slots.iter().enumerate() {
                if i % 2 == 0 {
                    assert!(files.activations.contains_key(slot), "n={n} slot {slot}");
                } else {
                    assert!(!files.activations.contains_key(slot));
                }
            }
        }
    }

    #[test]
    fn explicit_pipes_are_used() {
        let mut b = board(
            "Parallel",
            None,
            vec![plugin("http://x/a", &[]), plugin("http://x/b", &[])],
        );
        b.pipes = vec![
            Pipe("capture_1".into(), "0/in".into()),
            Pipe("1/out".into(), "playback_1".into()),
            Pipe("0/out".into(), "1/in".into()),
        ];
        let boards = vec![b];
        let mut assignment = default_assignment(&[1]);
        assignment.slots[0].board = Some("Parallel".into());
        let files = emit_files(&assignment, &boards);
        assert!(files.initialise.contains("jack effect_1:out effect_2:in\n"), "{}", files.initialise);
        assert_eq!(
            files.activations[&1],
            "effect_2:out system:playback_1\nsystem:capture_1 effect_1:in\n"
        );
    }

    #[test]
    fn long_chain_does_not_collide_with_next_slot() {
        let many: Vec<Plugin> = (0..10).map(|i| plugin(&format!("http://x/p{i}"), &[])).collect();
        let boards = vec![board("Long", None, many), board("Short", None, vec![plugin("http://x/s", &[])])];
        let mut assignment = default_assignment(&[1, 2]);
        assignment.slots[0].board = Some("Long".into());
        assignment.slots[1].board = Some("Short".into());
        let numbers = instance_numbers(&assignment, &boards);
        let mut all: Vec<u16> = numbers.values().copied().collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), numbers.len(), "instance numbers collide: {all:?}");
        // Slot 1 starts at 1; slot 2's base 9 is taken, so it continues at 11
        assert_eq!(numbers[&(1, 0)], 1);
        assert_eq!(numbers[&(2, 0)], 11);
    }

    #[test]
    fn save_load_round_trip_and_delete() {
        let dir = temp_dir("roundtrip");
        let b = board("Fuzz + Delay", Some("#e55353"), vec![plugin("http://x/p", &[("DRIVE", 0.6)])]);
        let path = save_board(&b, &dir).unwrap();
        assert!(path.ends_with("boards/Fuzz___Delay.json"), "{path:?}");
        let boards = load_boards(&dir).unwrap();
        assert_eq!(boards, vec![b.clone()]);
        // rename moves the file and updates switches.json
        fs::write(dir.join("pedal.cfg"), pedal_cfg(&[1, 2])).unwrap();
        let mut assignment = default_assignment(&[1, 2]);
        assignment.slots[0].board = Some("Fuzz + Delay".into());
        save_assignment(&assignment, &dir).unwrap();
        rename_board("Fuzz + Delay", "Fuzz", &dir).unwrap();
        let boards = load_boards(&dir).unwrap();
        assert_eq!(boards[0].name, "Fuzz");
        let loaded = load_assignment(&dir).unwrap();
        assert_eq!(loaded.board_for(1), Some("Fuzz"));
        let copy = duplicate_board("Fuzz", &dir).unwrap();
        assert_eq!(copy.name, "Fuzz 2");
        assert!(delete_board("Fuzz 2", &dir).unwrap());
        assert_eq!(load_boards(&dir).unwrap().len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_board_overwrites_a_file_with_a_different_stem() {
        // A board file written by hand / the starter files with a space in
        // its name ("Overdrive Delay.json"): saving the same board again
        // must overwrite that file, not add a sanitised duplicate
        let dir = temp_dir("stem");
        fs::create_dir_all(dir.join("boards")).unwrap();
        let b = board("Overdrive Delay", None, vec![plugin("http://x/a", &[])]);
        fs::write(
            dir.join("boards/Overdrive Delay.json"),
            serde_json::to_string_pretty(&b).unwrap(),
        )
        .unwrap();
        let mut changed = b.clone();
        changed.plugins.push(plugin("http://x/b", &[]));
        let path = save_board(&changed, &dir).unwrap();
        assert_eq!(path, dir.join("boards/Overdrive Delay.json"));
        assert!(!dir.join("boards/Overdrive_Delay.json").exists());
        let boards = load_boards(&dir).unwrap();
        assert_eq!(boards.len(), 1);
        assert_eq!(boards[0].plugins.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn additive_bridge_fields_deserialize_and_survive_a_save() {
        // The mod-ui bridge stores layout/size in the board JSON (fields the
        // local editor does not use): they must deserialize and must not be
        // dropped when the local editor saves the board back.
        let dir = temp_dir("layout");
        fs::create_dir_all(dir.join("boards")).unwrap();
        let json = r##"{
            "version": 1,
            "name": "Overdrive",
            "colour": "#e55353",
            "plugins": [
                {"uri": "http://x/a", "params": {"DRIVE": 0.5}},
                {"uri": "http://x/b", "params": {}}
            ],
            "volume": 0.5,
            "layout": [[111.0, 222.0], [333.0, 444.0]],
            "size": {"w": 810, "h": 460}
        }"##;
        fs::write(dir.join("boards/Overdrive.json"), json).unwrap();
        let boards = load_boards(&dir).unwrap();
        assert_eq!(boards.len(), 1);
        let b = &boards[0];
        assert_eq!(b.name, "Overdrive");
        assert_eq!(b.plugins.len(), 2);
        assert_eq!(b.volume, Some(0.5));
        assert_eq!(b.extras["layout"][0][0], 111.0);
        assert_eq!(b.extras["size"]["w"], 810);
        // saving the board back (what the local editor's SAVE does) keeps them
        save_board(b, &dir).unwrap();
        let again = load_boards(&dir).unwrap();
        assert_eq!(again[0].extras["layout"][1][1], 444.0);
        assert_eq!(again[0].extras["size"]["h"], 460);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn assignment_round_trip_and_missing_file_defaults_to_pedal_slots() {
        let dir = temp_dir("assign");
        let board_dir = dir.join("boards");
        fs::create_dir_all(&board_dir).unwrap();
        save_board(&board("A", None, vec![plugin("http://x/a", &[])]), &dir).unwrap();
        // Pedal config with 2 switches in PEDALS/pedal.cfg
        fs::write(dir.join("pedal.cfg"), pedal_cfg(&[1, 2])).unwrap();
        // No switches.json yet: one empty entry per declared switch
        let assignment = load_assignment(&dir).unwrap();
        assert_eq!(assignment.slots.len(), 2);
        assert!(assignment.slots.iter().all(|s| s.board.is_none()));
        let mut a = assignment.clone();
        a.slots[1].board = Some("A".into());
        save_assignment(&a, &dir).unwrap();
        let loaded = load_assignment(&dir).unwrap();
        assert_eq!(loaded.board_for(2), Some("A"));
        // A board referenced but missing is an error
        fs::remove_file(board_dir.join("A.json")).unwrap();
        let err = load_assignment(&dir).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_generated_files_emits_initialise_pedal_n_and_names() {
        let dir = temp_dir("write");
        fs::create_dir_all(dir.join("boards")).unwrap();
        fs::write(dir.join("pedal.cfg"), pedal_cfg(&[1, 2])).unwrap();
        save_board(&board("A", Some("#112233"), vec![plugin("http://x/a", &[("GAIN", 2.0)])]), &dir).unwrap();
        let mut assignment = default_assignment(&[1, 2]);
        assignment.slots[0].board = Some("A".into());
        save_assignment(&assignment, &dir).unwrap();
        let boards = load_boards(&dir).unwrap();
        let files = write_generated_files(&assignment, &boards, &dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("Initialise")).unwrap(), files.initialise);
        assert!(files.initialise.contains("mh add http://x/a 1"));
        assert!(files.initialise.contains("mh param_set 1 GAIN 2.000000"));
        assert_eq!(
            fs::read_to_string(dir.join("pedal_1")).unwrap(),
            "effect_1:out system:playback_1\nsystem:capture_1 effect_1:in\n"
        );
        // An unassigned switch still gets an (empty) pedal_<N> file
        assert_eq!(fs::read_to_string(dir.join("pedal_2")).unwrap(), "");
        let names = crate::load_names(&dir).unwrap().unwrap();
        assert_eq!(names[&1].name, "A");
        assert_eq!(names[&1].colour.as_deref(), Some("#112233"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_ttl_sinco_board() {
        let path = Path::new("/var/modep/pedalboards/sinco.pedalboard/sinco.ttl");
        if !path.is_file() {
            return; // no mod-ui boards on this machine
        }
        let text = fs::read_to_string(path).unwrap();
        let imported = import_ttl(&text, "sinco");
        assert_eq!(imported.board.name, "sinco");
        let uris: Vec<&str> = imported.board.plugins.iter().map(|p| p.uri.as_str()).collect();
        assert_eq!(
            uris,
            vec![
                "http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_",
                "http://guitarix.sourceforge.net/plugins/gxts9#ts9sim",
                "http://guitarix.sourceforge.net/plugins/gx_digital_delay_#_digital_delay_",
                "http://guitarix.sourceforge.net/plugins/gx_room_simulator_#_room_simulator_",
            ]
        );
        let fuzz = &imported.board.plugins[0];
        assert!((fuzz.params["DRIVE"] - 0.5).abs() < 1e-6);
        assert!((fuzz.params["LEVEL"] - -2.0).abs() < 1e-6);
        assert!(imported.board.pipes.is_empty(), "serial chain needs no pipes: {:?}", imported.board.pipes);
        assert!(validate_board(&imported.board).is_empty());
        // The imported board generates the same activation shape as getLV2
        let boards = vec![imported.board.clone()];
        let mut assignment = default_assignment(&[1]);
        assignment.slots[0].board = Some(imported.board.name.clone());
        let files = emit_files(&assignment, &boards);
        assert!(files.initialise.contains("jack effect_1:out effect_2:in"));
        assert!(files.initialise.contains("jack effect_2:out effect_3:in"));
        assert!(files.initialise.contains("jack effect_3:out effect_4:in"));
        assert_eq!(
            files.activations[&1],
            "effect_4:out system:playback_1\nsystem:capture_1 effect_1:in\n"
        );
    }

    #[test]
    fn write_generated_files_writes_an_empty_pedal_file_for_an_empty_switch() {
        let dir = std::env::temp_dir().join(format!("qzn3t-gen-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("boards")).unwrap();
        std::fs::write(dir.join("pedal.cfg"), "j LV2 1 pedal_1\nj LV2 2 pedal_2\n").unwrap();
        let a = SwitchAssignment {
            version: 1,
            slots: vec![
                SwitchSlot { slot: 1, board: Some("A".into()) },
                SwitchSlot { slot: 2, board: None },
            ],
        };
        let b = Board {
            version: 1,
            name: "A".into(),
            colour: None,
            plugins: vec![Plugin { uri: "http://x/a".into(), params: Default::default() }],
            pipes: vec![],
            volume: None,
            extras: Default::default(),
        };
        save_board(&b, &dir).unwrap();
        // Stale content from a previous assignment is replaced by an empty file
        std::fs::write(dir.join("pedal_2"), "effect_9:out system:playback_1\n").unwrap();
        write_generated_files(&a, &[b], &dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("pedal_2")).unwrap(), "");
        assert!(std::fs::read_to_string(dir.join("pedal_1")).unwrap().contains("effect_1:in"));
        let cfg = std::fs::read_to_string(dir.join("pedal.cfg")).unwrap();
        assert_eq!(cfg, "j LV2 1 pedal_1\nj LV2 2 pedal_2\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_ttl_warns_about_parallel_pipes_and_state() {
        let ttl = r#"
@prefix ingen: <http://drobilla.net/ns/ingen#> .
@prefix lv2:   <http://lv2plug.in/ns/lv2core#> .
@prefix pedal: <http://moddevices.com/ns/modpedal#> .
@prefix doap:  <http://usefulinc.com/ns/doap#> .

_:a1 ingen:tail <capture_1> ; ingen:head <e1/in> .
_:a2 ingen:tail <e1/out> ; ingen:head <e2/in> .
_:a3 ingen:tail <e2/out> ; ingen:head <playback_1> .
_:a4 ingen:tail <e1/out> ; ingen:head <e3/in> .
_:a5 ingen:tail <e3/out> ; ingen:head <playback_1> .

<e1> lv2:prototype <http://x/one> ; pedal:instanceNumber 1 ; pedal:preset <p.ttl> ; a ingen:Block .
<e1/GAIN> ingen:value 2.5 ; a lv2:ControlPort .
<e2> lv2:prototype <http://x/two> ; pedal:instanceNumber 2 ; a ingen:Block .
<e3> lv2:prototype <http://x/three> ; pedal:instanceNumber 3 ; a ingen:Block .
<> doap:name "Par" .
"#;
        let imported = import_ttl(ttl, "fallback");
        assert_eq!(imported.board.name, "Par");
        let uris: Vec<&str> = imported.board.plugins.iter().map(|p| p.uri.as_str()).collect();
        assert_eq!(uris, vec!["http://x/one", "http://x/two", "http://x/three"]);
        assert!((imported.board.plugins[0].params["GAIN"] - 2.5).abs() < 1e-6);
        assert!(imported.warnings.iter().any(|w| w.contains("parallel")), "{:?}", imported.warnings);
        assert!(imported.warnings.iter().any(|w| w.contains("state")), "{:?}", imported.warnings);
        assert!(validate_board(&imported.board).is_empty());
    }
}
