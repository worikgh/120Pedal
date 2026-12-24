//! The plugin catalogue: the installed LV2 plugins and their control ports.
//!
//! The scan itself is done by the small C program `lilv_shim.c` (built by
//! `build.rs` into the executable's directory as `lv2-catalogue`), which
//! uses `lilv` directly — the same library `mod-host` and `mod-ui` use.  Its
//! JSON output is cached in `~/.cache/120pedal/lv2-catalogue.json`.  The scan
//! runs in a child process on a worker thread so a slow or hung LV2 plugin
//! never blocks the touch screen; the UI shows "Scanning plugins…".

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

/// One LV2 control input port
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct Port {
    pub symbol: String,
    pub name: String,
    #[serde(default)]
    pub min: f32,
    #[serde(default = "one")]
    pub max: f32,
    #[serde(default)]
    pub default: f32,
    #[serde(default)]
    pub integer: bool,
    #[serde(default)]
    pub toggled: bool,
    #[serde(default)]
    pub logarithmic: bool,
    #[serde(default)]
    pub units: String,
}

fn one() -> f32 {
    1.0
}

impl Port {
    /// True for the `:bypass` / `BYPASS` pair mod-host/mod-ui expose
    pub fn is_bypass(&self) -> bool {
        let s = self.symbol.trim_start_matches(':').to_ascii_uppercase();
        s == "BYPASS"
    }

    /// Clamp and snap a value to this port's range (integers snap to whole
    /// numbers)
    pub fn clamp(&self, value: f32) -> f32 {
        let lo = self.min.min(self.max);
        let hi = self.min.max(self.max);
        let v = if value.is_finite() { value.clamp(lo, hi) } else { self.default };
        if self.integer || self.toggled { v.round() } else { v }
    }

    /// Position (0..=1) for a value, respecting the logarithmic flag
    pub fn value_to_pos(&self, value: f32) -> f32 {
        let lo = self.min.min(self.max);
        let hi = self.min.max(self.max);
        if hi <= lo {
            return 0.0;
        }
        let v = value.clamp(lo, hi);
        if self.logarithmic && lo > 0.0 {
            ((v / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0)
        } else {
            ((v - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
    }

    /// Value for a position (0..=1), clamped and snapped to the port's type
    pub fn pos_to_value(&self, pos: f32) -> f32 {
        let lo = self.min.min(self.max);
        let hi = self.min.max(self.max);
        let p = pos.clamp(0.0, 1.0);
        let v = if self.logarithmic && lo > 0.0 {
            lo * (hi / lo).powf(p)
        } else {
            lo + (hi - lo) * p
        };
        self.clamp(v)
    }

    /// A readable value with its units, e.g. "-2.0 dB"
    pub fn format_value(&self, value: f32) -> String {
        let v = value;
        let text = if self.integer || self.toggled {
            format!("{v:.0}")
        } else if v.abs() >= 100.0 {
            format!("{v:.0}")
        } else {
            format!("{v:.2}")
        };
        if self.units.is_empty() {
            text
        } else {
            format!("{text} {}", self.units)
        }
    }
}

/// One plugin in the catalogue
#[derive(Serialize, Clone, Deserialize, Debug, PartialEq)]
pub struct CataloguePlugin {
    pub uri: String,
    pub name: String,
    #[serde(default)]
    pub author: String,
    /// Short filter group: Distortion, Delay, Reverb, Modulation, Filter,
    /// Dynamics, Amp, EQ, Other
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub audio_in: u32,
    #[serde(default)]
    pub audio_out: u32,
    #[serde(default)]
    pub midi_in: u32,
    #[serde(default)]
    pub midi_out: u32,
    #[serde(default)]
    pub thumbnail: String,
    #[serde(default)]
    pub ports: Vec<Port>,
}

impl CataloguePlugin {
    /// Filter group for the Browse screen type chips
    pub fn chip(&self) -> &str {
        if self.class.is_empty() {
            if self.category.is_empty() { "Other" } else { &self.category }
        } else {
            &self.class
        }
    }
    /// A plugin usable in a mono chain
    pub fn playable(&self) -> bool {
        self.audio_in >= 1 && self.audio_out >= 1
    }
    /// Short name for a chain chip
    pub fn short_name(&self) -> String {
        let n = self.name.trim();
        if n.is_empty() {
            self.uri.rsplit('#').next().unwrap_or(&self.uri).to_string()
        } else {
            n.to_string()
        }
    }
}

/// The whole catalogue (`{"plugins": [...]}` on disk)
#[derive(Serialize, Clone, Deserialize, Debug, Default, PartialEq)]
pub struct Catalogue {
    #[serde(default)]
    pub plugins: Vec<CataloguePlugin>,
}

/// Type chips on the Browse screen
pub const CHIPS: [&str; 8] = [
    "ALL",
    "Distortion",
    "Delay",
    "Reverb",
    "Modulation",
    "Filter",
    "Dynamics",
    "Other",
];

impl Catalogue {
    pub fn find(&self, uri: &str) -> Option<&CataloguePlugin> {
        self.plugins.iter().find(|p| p.uri == uri)
    }
    /// Find by URI, falling back to a case-insensitive match and to the last
    /// `#`/`/` fragment (a URI from a .ttl may differ in case from lilv's)
    pub fn find_uri_suffix(&self, uri: &str) -> Option<&CataloguePlugin> {
        if let Some(p) = self.find(uri) {
            return Some(p);
        }
        let lower = uri.to_lowercase();
        if let Some(p) = self.plugins.iter().find(|p| p.uri.to_lowercase() == lower) {
            return Some(p);
        }
        let suffix = uri.rsplit(['#', '/']).next()?;
        self.plugins.iter().find(|p| p.uri.ends_with(suffix))
    }
    /// Plugins whose name, author or class contains `query` (case-insensitive)
    /// and whose chip matches `chip` ("ALL" = any)
    pub fn search(&self, chip: &str, query: &str) -> Vec<&CataloguePlugin> {
        let q = query.trim().to_lowercase();
        let mut out: Vec<&CataloguePlugin> = self
            .plugins
            .iter()
            .filter(|p| p.playable())
            .filter(|p| chip == "ALL" || p.chip() == chip)
            .filter(|p| {
                q.is_empty()
                    || p.name.to_lowercase().contains(&q)
                    || p.author.to_lowercase().contains(&q)
                    || p.chip().to_lowercase().contains(&q)
                    || p.uri.to_lowercase().contains(&q)
            })
            .collect();
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        out
    }
}

/// Cache location (`~/.cache/120pedal/lv2-catalogue.json`, or
/// `$QZN3T_CACHE_DIR/lv2-catalogue.json`)
pub fn cache_path() -> PathBuf {
    let base = std::env::var_os("QZN3T_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(|c| PathBuf::from(c).join("120pedal")))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/120pedal")))
        .unwrap_or_else(|| PathBuf::from("/tmp/120pedal-cache"));
    base.join("lv2-catalogue.json")
}

/// Read the cached catalogue if present
pub fn load_cache() -> Option<Catalogue> {
    let text = fs::read_to_string(cache_path()).ok()?;
    serde_json::from_str(&text).ok()
}

/// Parse a catalogue JSON document
pub fn parse_catalogue(json: &str) -> Result<Catalogue, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

/// Path of the `lv2-catalogue` helper: next to the executable (built by
/// `build.rs`), or `$QZN3T_LV2_CATALOGUE`
pub fn helper_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("QZN3T_LV2_CATALOGUE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("lv2-catalogue");
    if candidate.is_file() {
        Some(candidate)
    } else {
        // Tests run from target/debug/deps; the helper is in target/debug
        let up = dir.parent()?.join("lv2-catalogue");
        up.is_file().then_some(up)
    }
}

/// Run the lilv scan in a child process (blocking) and return the catalogue
pub fn scan_blocking() -> Result<Catalogue, String> {
    let helper = helper_path().ok_or_else(|| "lv2-catalogue helper not found".to_string())?;
    let out = std::process::Command::new(&helper)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", helper.display()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "plugin scan failed: {}",
            err.trim().lines().last().unwrap_or("unknown error")
        ));
    }
    parse_catalogue(&String::from_utf8_lossy(&out.stdout))
}

/// Scan and write the cache file (best effort)
pub fn scan_and_cache() -> Result<Catalogue, String> {
    let catalogue = scan_blocking()?;
    if let Some(parent) = cache_path().parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&catalogue) {
        let path = cache_path();
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
    Ok(catalogue)
}

/// What the catalogue loader is doing (shown on the Browse screen)
#[derive(Debug, Clone, PartialEq)]
pub enum CatalogueState {
    /// Not loaded yet
    Idle,
    /// A scan is running in the background
    Scanning,
    /// Loaded (from cache or scan)
    Ready(Catalogue),
    /// No plugins could be found; the message says why
    Empty(String),
}

/// Background catalogue loader: reads the cache if present, otherwise scans
/// in a child process on a worker thread.
pub struct CatalogueLoader {
    pub state: CatalogueState,
    rx: Option<Receiver<Result<Catalogue, String>>>,
}

impl CatalogueLoader {
    pub fn new() -> Self {
        Self {
            state: CatalogueState::Idle,
            rx: None,
        }
    }

    /// Make sure a catalogue is available.  `rescan` ignores the cache and
    /// runs a new scan in the background.
    pub fn ensure_loaded(&mut self, rescan: bool) {
        if self.rx.is_some() {
            return;
        }
        if !rescan {
            if let Some(cat) = load_cache() {
                self.state = if cat.plugins.is_empty() {
                    CatalogueState::Empty("No LV2 plugins found".into())
                } else {
                    CatalogueState::Ready(cat)
                };
                return;
            }
        }
        self.start_scan();
    }

    /// Start (or restart) a scan
    pub fn start_scan(&mut self) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(scan_and_cache());
        });
        self.rx = Some(rx);
        self.state = CatalogueState::Scanning;
    }

    /// Replace the loader's state directly (tests / `--catalogue` fixture)
    pub fn set_ready(&mut self, cat: Catalogue) {
        self.rx = None;
        self.state = CatalogueState::Ready(cat);
    }

    pub fn scanning(&self) -> bool {
        self.rx.is_some()
    }

    /// Poll the worker; returns true when the state changed
    pub fn poll(&mut self) -> bool {
        let Some(rx) = self.rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(cat)) => {
                self.rx = None;
                self.state = if cat.plugins.is_empty() {
                    CatalogueState::Empty("No LV2 plugins found (is LV2_PATH set?)".into())
                } else {
                    CatalogueState::Ready(cat)
                };
                true
            }
            Ok(Err(e)) => {
                self.rx = None;
                self.state = CatalogueState::Empty(e);
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                self.state = CatalogueState::Empty("catalogue scan failed".into());
                true
            }
        }
    }

    pub fn catalogue(&self) -> Option<&Catalogue> {
        match &self.state {
            CatalogueState::Ready(c) => Some(c),
            _ => None,
        }
    }
}

impl Default for CatalogueLoader {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(uri: &str, name: &str, class: &str) -> CataloguePlugin {
        CataloguePlugin {
            uri: uri.into(),
            name: name.into(),
            author: "A".into(),
            class: class.into(),
            category: class.into(),
            audio_in: 1,
            audio_out: 1,
            midi_in: 0,
            midi_out: 0,
            thumbnail: String::new(),
            ports: vec![Port {
                symbol: "DRIVE".into(),
                name: "Drive".into(),
                min: 0.0,
                max: 1.0,
                default: 0.5,
                integer: false,
                toggled: false,
                logarithmic: false,
                units: String::new(),
            }],
        }
    }

    #[test]
    fn parses_the_shim_json() {
        let json = r#"{"plugins":[{"uri":"http://x/a","name":"Alpha","author":"Me","class":"Delay","category":"Delay","audio_in":1,"audio_out":1,"midi_in":0,"midi_out":0,"thumbnail":"","ports":[{"symbol":"TIME","name":"Time","min":0,"max":1,"default":0.5,"integer":false,"toggled":false,"logarithmic":true,"units":"s"}]}]}"#;
        let cat = parse_catalogue(json).unwrap();
        assert_eq!(cat.plugins.len(), 1);
        let p = &cat.plugins[0];
        assert_eq!(p.name, "Alpha");
        assert!(p.playable());
        assert_eq!(p.ports[0].symbol, "TIME");
        assert!(p.ports[0].logarithmic);
        assert_eq!(p.ports[0].units, "s");
    }

    #[test]
    fn search_and_chips() {
        let cat = Catalogue {
            plugins: vec![
                plugin("http://x/a", "Alpha Delay", "Delay"),
                plugin("http://x/b", "Beta Fuzz", "Distortion"),
                CataloguePlugin {
                    audio_in: 0,
                    audio_out: 0,
                    ..plugin("http://x/m", "Midi Only", "Other")
                },
            ],
        };
        assert_eq!(cat.search("ALL", "").len(), 2, "midi-only plugins are hidden");
        assert_eq!(cat.search("Delay", "").len(), 1);
        assert_eq!(cat.search("ALL", "fuzz").len(), 1);
        assert_eq!(cat.search("ALL", "alpha").len(), 1);
        assert_eq!(cat.search("Delay", "beta").len(), 0);
    }

    #[test]
    fn port_mapping_linear_log_integer_toggle() {
        let mut p = Port {
            symbol: "GAIN".into(),
            name: "Gain".into(),
            min: -20.0,
            max: 20.0,
            default: 0.0,
            integer: false,
            toggled: false,
            logarithmic: false,
            units: "dB".into(),
        };
        assert!((p.pos_to_value(0.0) + 20.0).abs() < 1e-4);
        assert!((p.pos_to_value(1.0) - 20.0).abs() < 1e-4);
        assert!((p.pos_to_value(0.5) - 0.0).abs() < 1e-4);
        assert!((p.value_to_pos(-20.0) - 0.0).abs() < 1e-4);
        assert!((p.value_to_pos(20.0) - 1.0).abs() < 1e-4);
        assert_eq!(p.clamp(99.0), 20.0);
        assert_eq!(p.format_value(-2.0), "-2.00 dB");

        // Logarithmic: 10 Hz .. 1000 Hz; halfway is 100 Hz
        let log = Port { min: 10.0, max: 1000.0, default: 10.0, logarithmic: true, ..p.clone() };
        assert!((log.pos_to_value(0.5) - 100.0).abs() < 0.01);
        assert!((log.value_to_pos(100.0) - 0.5).abs() < 1e-4);

        // Integer: snaps
        let int = Port { min: 1.0, max: 8.0, default: 4.0, integer: true, ..p.clone() };
        assert_eq!(int.pos_to_value(0.3), 3.0);
        assert_eq!(int.clamp(4.6), 5.0);

        // Toggled: 0 or 1
        let tog = Port { min: 0.0, max: 1.0, default: 0.0, toggled: true, ..p.clone() };
        assert_eq!(tog.clamp(0.7), 1.0);
        assert_eq!(tog.clamp(0.2), 0.0);
        assert!(Port { symbol: ":bypass".into(), ..p }.is_bypass());
    }

    #[test]
    fn scan_finds_the_installed_plugins_and_caches() {
        let dir = std::env::temp_dir().join(format!("qzn3t-cat-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("QZN3T_CACHE_DIR", &dir) };
        let result = scan_and_cache();
        let Ok(cat) = result else {
            // No helper / no plugins: the error is readable, not a crash
            assert!(!result.unwrap_err().is_empty());
            let _ = fs::remove_dir_all(&dir);
            return;
        };
        assert!(cat.plugins.len() > 0, "expected installed LV2 plugins");
        let cached = load_cache().expect("cache written");
        assert_eq!(cached.plugins.len(), cat.plugins.len());
        if let Some(p) = cat.find("http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_") {
            let symbols: Vec<&str> = p.ports.iter().map(|p| p.symbol.as_str()).collect();
            for s in ["DRIVE", "LEVEL", "TONE", "BYPASS"] {
                assert!(symbols.contains(&s), "missing {s} in {symbols:?}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
