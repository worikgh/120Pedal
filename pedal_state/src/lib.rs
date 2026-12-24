//! The pedal state file: `PEDALS/.state` (JSON).
//!
//! The file is shared by:
//! - the GUI (`qzn3t-gui`), which reads it at start-up and writes back
//!   volume changes and the selected slot;
//! - `jack_midi`, which writes `selected` when the foot controller
//!   changes effect, and preserves `choices` (volumes) from the file;
//! - a person, who may edit it by hand (see `README.md`).
//!
//! Format:
//! ```json
//! {"selected": 2, "choices": [[1, 0.5], [2, 0.5], [3, 0.5], [4, 0.5]]}
//! ```
//! - `selected`: the active effect slot (`1..=255`), or `null` for none;
//! - `choices`: one `[slot, volume]` pair per effect slot, in display
//!   order; `slot` is unique and `1..=255`; `volume` is `0.0..=1.0`.
//!
//! `read_state` only parses the JSON; [`validate_state`] checks the
//! contents.  Callers that must refuse a bad file (the GUI at start-up)
//! use [`load_state`] and show the returned message.

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
/// Store the current state of the connections
use std::fs::OpenOptions;
use std::io::Read;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub mod boards;
pub use boards::*;

/// Largest effect slot number
pub const MAX_SLOT: u8 = 255;

#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct PedalState {
    /// The selected effect (the one the foot controller switched in)
    pub selected: Option<u8>,
    /// The effects to choose from and their volumes, in slot order.
    /// Volumes are set in the GUI and preserved by `jack_midi`.
    /// f32 because that is what Pure Data wants
    pub choices: Vec<(u8, f32)>,
}

impl PedalState {
    pub fn new(command_table: &HashMap<u8, Vec<(String, String)>>) -> Self {
        let mut choices = command_table
            .iter()
            // Volume default
            .map(|(k, _)| (*k, 0.5))
            .collect::<Vec<(u8, f32)>>();
        choices.sort_by(|a, b| a.0.cmp(&b.0));
        Self {
            selected: None,
            choices,
        }
    }
}

/// Why a state file was rejected
#[derive(Debug, Clone, PartialEq)]
pub enum StateError {
    /// The file does not exist
    Missing(PathBuf),
    /// The file could not be read
    Io(PathBuf, String),
    /// The text is not valid JSON or not the right shape
    Parse(PathBuf, String),
    /// The JSON parsed but the values are not acceptable
    Invalid(PathBuf, Vec<String>),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StateError::Missing(p) => write!(
                f,
                "State file not found: {}",
                p.display()
            ),
            StateError::Io(p, e) => {
                write!(f, "Cannot read state file {}: {e}", p.display())
            }
            StateError::Parse(p, e) => write!(
                f,
                "State file {} is not valid JSON: {e}",
                p.display()
            ),
            StateError::Invalid(p, problems) => {
                write!(f, "State file {} is not valid:", p.display())?;
                for problem in problems {
                    write!(f, "\n  - {problem}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for StateError {}

/// The path of the state file inside the pedals directory
pub fn state_path(pedal_dir: &Path) -> PathBuf {
    PathBuf::from(pedal_dir).join(".state")
}

/// Check the contents of a parsed [`PedalState`].  Returns one message
/// per problem; an empty vector means the state is valid.
///
/// Rules (also documented in `README.md`):
/// - `choices` must not be empty;
/// - each slot number appears at most once and is at least 1;
/// - each volume is a finite number in `0.0..=1.0`;
/// - `selected`, when set, must be one of the slots in `choices`.
pub fn validate_state(state: &PedalState) -> Vec<String> {
    let mut problems = Vec::new();
    if state.choices.is_empty() {
        problems.push("`choices` is empty: there must be at least one [slot, volume] pair".to_string());
    }
    let mut seen: HashSet<u8> = HashSet::new();
    for (i, (slot, volume)) in state.choices.iter().enumerate() {
        if *slot == 0 {
            problems.push(format!(
                "choices[{i}]: slot number must be at least 1 (got 0)"
            ));
        }
        if !seen.insert(*slot) {
            problems.push(format!(
                "choices[{i}]: slot {slot} appears more than once"
            ));
        }
        if !volume.is_finite() {
            problems.push(format!(
                "choices[{i}]: volume for slot {slot} is not a number"
            ));
        } else if *volume < 0.0 || *volume > 1.0 {
            problems.push(format!(
                "choices[{i}]: volume for slot {slot} must be between 0.0 and 1.0 (got {volume})"
            ));
        }
    }
    if let Some(selected) = state.selected
        && !state.choices.iter().any(|(slot, _)| *slot == selected)
    {
        let slots: Vec<String> = state.choices.iter().map(|(s, _)| s.to_string()).collect();
        problems.push(format!(
            "`selected` is {selected} but there is no such slot in `choices` (slots: {})",
            slots.join(", ")
        ));
    }
    problems
}

/// Read and validate the state file in `pedal_dir`.
///
/// On success returns `Ok(None)` when the file is missing (callers that
/// require a file should treat that as [`StateError::Missing`]).
/// On a parse or validation failure returns an error whose `Display`
/// explains what is wrong.
pub fn load_state(pedal_dir: &Path) -> Result<Option<PedalState>, StateError> {
    let path = state_path(pedal_dir);
    let mut file = match OpenOptions::new().read(true).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StateError::Io(path, e.to_string())),
    };
    let _ = file.lock_shared();
    let mut json = String::new();
    if let Err(e) = file.read_to_string(&mut json) {
        return Err(StateError::Io(path, e.to_string()));
    }
    let state: PedalState = serde_json::from_str(&json)
        .map_err(|e| StateError::Parse(path.clone(), e.to_string()))?;
    let problems = validate_state(&state);
    if !problems.is_empty() {
        return Err(StateError::Invalid(path, problems));
    }
    Ok(Some(state))
}

/// Read and validate, treating a missing file as an error.  Used by
/// the GUI at start-up.
pub fn load_state_required(pedal_dir: &Path) -> Result<PedalState, StateError> {
    let path = state_path(pedal_dir);
    match load_state(pedal_dir)? {
        Some(state) => Ok(state),
        None => Err(StateError::Missing(path)),
    }
}

pub fn write_state(state: &PedalState, pedal_dir: &Path) -> io::Result<()> {
    let json =
        serde_json::to_string(state).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let sf_path = state_path(pedal_dir);
    let mut file = OpenOptions::new()
        .write(true)
        .truncate(true)
        .create(true)
        .open(sf_path)?;
    file.lock_exclusive()?;
    file.write_all(&json.into_bytes())?;
    Ok(())
}

pub fn read_state(pedal_dir: &Path) -> io::Result<Option<PedalState>> {
    match OpenOptions::new().read(true).open(state_path(pedal_dir)) {
        Ok(mut file) => {
            file.lock_exclusive()?;
            let mut json = String::new();
            file.read_to_string(&mut json)?;
            let result = serde_json::from_str::<PedalState>(&json)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(Some(result))
        }
        Err(err) => {
            eprintln!("Error PedalState.read_state: {err:?}");
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pedal-state-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn valid_state_passes() {
        let s = PedalState {
            selected: Some(2),
            choices: vec![(1, 0.5), (2, 1.0), (3, 0.0), (4, 0.25)],
        };
        assert!(validate_state(&s).is_empty());
    }

    #[test]
    fn selected_none_is_allowed() {
        let s = PedalState {
            selected: None,
            choices: vec![(1, 0.5)],
        };
        assert!(validate_state(&s).is_empty());
    }

    #[test]
    fn rejects_empty_choices() {
        let s = PedalState {
            selected: None,
            choices: vec![],
        };
        let p = validate_state(&s);
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("empty"));
    }

    #[test]
    fn rejects_selected_not_in_choices() {
        let s = PedalState {
            selected: Some(5),
            choices: vec![(1, 0.5), (2, 0.5)],
        };
        let p = validate_state(&s);
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("selected"));
        assert!(p[0].contains("no such slot"));
    }

    #[test]
    fn rejects_duplicate_and_zero_slots() {
        let s = PedalState {
            selected: Some(1),
            choices: vec![(1, 0.5), (1, 0.2), (0, 0.5)],
        };
        let p = validate_state(&s);
        assert!(p.iter().any(|m| m.contains("more than once")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("at least 1")), "{p:?}");
    }

    #[test]
    fn rejects_out_of_range_volumes() {
        for (v, ok) in [(1.5, false), (-0.1, false), (1.0, true), (0.0, true), (f32::NAN, false), (f32::INFINITY, false)] {
            let s = PedalState {
                selected: None,
                choices: vec![(1, v)],
            };
            assert_eq!(validate_state(&s).is_empty(), ok, "volume {v}");
        }
    }

    #[test]
    fn load_missing_file_is_none_and_required_is_error() {
        let dir = temp_dir("missing");
        assert_eq!(load_state(&dir).unwrap(), None);
        let err = load_state_required(&dir).unwrap_err();
        assert!(matches!(err, StateError::Missing(_)));
        assert!(err.to_string().contains("not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_bad_json_reports_parse_error() {
        let dir = temp_dir("parse");
        std::fs::write(dir.join(".state"), "{not json").unwrap();
        let err = load_state(&dir).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("not valid JSON"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_wrong_shape_reports_parse_error() {
        let dir = temp_dir("shape");
        std::fs::write(dir.join(".state"), r#"{"selected": 1}"#).unwrap();
        let err = load_state(&dir).unwrap_err();
        assert!(matches!(err, StateError::Parse(_, _)), "{err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_invalid_values_lists_every_problem() {
        let dir = temp_dir("invalid");
        std::fs::write(
            dir.join(".state"),
            r#"{"selected":7,"choices":[[1,0.5],[1,2.0]]}"#,
        )
        .unwrap();
        let err = load_state(&dir).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("duplicate") || msg.contains("more than once"), "{msg}");
        assert!(msg.contains("between 0.0 and 1.0"), "{msg}");
        assert!(msg.contains("no such slot"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_trip_write_and_load() {
        let dir = temp_dir("roundtrip");
        let s = PedalState {
            selected: Some(4),
            choices: vec![(1, 1.0), (2, 0.5), (3, 0.25), (4, 0.75)],
        };
        write_state(&s, &dir).unwrap();
        let loaded = load_state_required(&dir).unwrap();
        assert_eq!(loaded.selected, Some(4));
        assert_eq!(loaded.choices.len(), 4);
        assert!((loaded.choices[3].1 - 0.75).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn states_written_by_old_code_still_load() {
        let dir = temp_dir("old");
        std::fs::write(
            dir.join(".state"),
            r#"{"selected":1,"choices":[[1,0.5],[2,0.4235294]]}"#,
        )
        .unwrap();
        let loaded = load_state_required(&dir).unwrap();
        assert_eq!(loaded.choices.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// Optional display names and colours: `PEDALS/.names`
// ---------------------------------------------------------------------------

/// Display name and optional colour for one effect slot.
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct SlotName {
    pub name: String,
    /// `#rrggbb` or `#rrggbbaa`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
}

/// Optional per-slot display names, read from `PEDALS/.names`.
///
/// JSON object keyed by the slot number as a string:
/// ```json
/// {"1": {"name": "Chorus"}, "2": {"name": "Overdrive", "colour": "#e55353"}}
/// ```
/// Slots without an entry fall back to "Effect N" in the GUI.
pub type SlotNames = HashMap<u8, SlotName>;

/// Path of the optional names file
pub fn names_path(pedal_dir: &Path) -> PathBuf {
    PathBuf::from(pedal_dir).join(".names")
}

pub(crate) fn is_hex_colour(s: &str) -> bool {
    let hex = s.strip_prefix('#').unwrap_or("");
    (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Check the contents of a names file.  Returns one message per problem.
pub fn validate_names(names: &SlotNames) -> Vec<String> {
    let mut problems = Vec::new();
    let mut slots: Vec<u8> = names.keys().copied().collect();
    slots.sort_unstable();
    for slot in slots {
        let entry = &names[&slot];
        let name = entry.name.trim();
        if name.is_empty() {
            problems.push(format!("slot {slot}: name is empty"));
        } else if name.chars().count() > 24 {
            problems.push(format!(
                "slot {slot}: name is longer than 24 characters (got {})",
                name.chars().count()
            ));
        }
        if let Some(colour) = &entry.colour
            && !is_hex_colour(colour)
        {
            problems.push(format!(
                "slot {slot}: colour must be #rrggbb or #rrggbbaa (got {colour:?})"
            ));
        }
    }
    problems
}

/// Read and validate `PEDALS/.names`.  Returns `Ok(None)` when there is
/// no names file (names are optional).
pub fn load_names(pedal_dir: &Path) -> Result<Option<SlotNames>, StateError> {
    let path = names_path(pedal_dir);
    let mut file = match OpenOptions::new().read(true).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StateError::Io(path, e.to_string())),
    };
    let _ = file.lock_shared();
    let mut json = String::new();
    if let Err(e) = file.read_to_string(&mut json) {
        return Err(StateError::Io(path, e.to_string()));
    }
    // The JSON object keys are decimal slot numbers
    let raw: HashMap<String, SlotName> = serde_json::from_str(&json)
        .map_err(|e| StateError::Parse(path.clone(), e.to_string()))?;
    let mut names = SlotNames::new();
    let mut problems = Vec::new();
    for (key, value) in raw {
        match key.trim().parse::<u8>() {
            Ok(slot) if slot >= 1 => {
                names.insert(slot, value);
            }
            _ => problems.push(format!(
                "key {key:?} is not a slot number (expected 1..=255)"
            )),
        }
    }
    problems.extend(validate_names(&names));
    if !problems.is_empty() {
        return Err(StateError::Invalid(path, problems));
    }
    Ok(Some(names))
}

/// Parse a `#rrggbb` / `#rrggbbaa` colour into RGBA bytes
pub fn parse_colour(s: &str) -> Option<[u8; 4]> {
    if !is_hex_colour(s) {
        return None;
    }
    let hex = s.strip_prefix('#').unwrap_or("");
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if hex.len() == 8 { byte(6)? } else { 0xff },
    ])
}

#[cfg(test)]
mod names_tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pedal-names-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_names_file_is_none() {
        let dir = temp_dir("missing");
        assert_eq!(load_names(&dir).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_names_and_colours() {
        let dir = temp_dir("ok");
        std::fs::write(
            dir.join(".names"),
            r##"{"1":{"name":"Chorus"},"2":{"name":"Overdrive","colour":"#e55353"}}"##,
        )
        .unwrap();
        let names = load_names(&dir).unwrap().unwrap();
        assert_eq!(names[&1].name, "Chorus");
        assert_eq!(names[&1].colour, None);
        assert_eq!(names[&2].colour.as_deref(), Some("#e55353"));
        assert_eq!(parse_colour("#e55353"), Some([0xe5, 0x53, 0x53, 0xff]));
        assert_eq!(parse_colour("#11223380"), Some([0x11, 0x22, 0x33, 0x80]));
        assert_eq!(parse_colour("red"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_keys_names_and_colours() {
        let dir = temp_dir("bad");
        std::fs::write(
            dir.join(".names"),
            r##"{"0":{"name":"Zero"},"x":{"name":"Nope"},"1":{"name":"  "},"2":{"name":"Ok","colour":"red"}}"##,
        )
        .unwrap();
        let msg = load_names(&dir).unwrap_err().to_string();
        assert!(msg.contains("not a slot number"), "{msg}");
        assert!(msg.contains("name is empty"), "{msg}");
        assert!(msg.contains("colour must be"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_json_and_long_name() {
        let dir = temp_dir("badjson");
        std::fs::write(dir.join(".names"), "{oops").unwrap();
        assert!(load_names(&dir).unwrap_err().to_string().contains("not valid JSON"));
        let long = "x".repeat(30);
        std::fs::write(dir.join(".names"), format!(r#"{{"1":{{"name":"{long}"}}}}"#)).unwrap();
        assert!(load_names(&dir).unwrap_err().to_string().contains("longer than 24"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
