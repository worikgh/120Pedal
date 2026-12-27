//! The effect strip: one card per effect, arranged horizontally.
//!
//! Each card has:
//! - a header with the slot number ("1") and name (from the pedal state,
//!   or "Effect N" until names arrive in Phase 3) and an ACTIVE badge
//!   when the effect is selected by the foot controller;
//! - a large vertical fader: touch-drag sets the volume directly, with
//!   a chunky thumb and a live value read-out (127-step MIDI scale, as
//!   a percentage).  There are no step buttons; the fader is the only
//!   volume control.
//!
//! OSC updates are sent live while dragging, but rate limited to one
//! message per `OSC_INTERVAL`; the `.state` file is written when the
//! finger is lifted.

use crate::input::PointerEvent;
use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::send_osc::OscSender;
use crate::theme::{self, *};
use crate::widget::Widget;
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use pedal_state::{PedalState, SlotNames, parse_colour, read_state, write_state};
use simple::event::MouseEventType;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Minimum interval between OSC volume messages while dragging
pub const OSC_INTERVAL: Duration = Duration::from_millis(30);
/// MIDI volume steps (0..=127)
pub const VOLUME_STEPS: f32 = 127.0;
/// Height of the card header (at scale 1.0), in reference pixels
pub const HEADER_H: f32 = 44.0;
/// Height of the value read-out row between header and fader
pub const VALUE_ROW_H: f32 = 32.0;

/// Volume as a percentage string, e.g. "50%"
pub fn format_percent(value: f32) -> String {
    format!("{:.0}%", (value.clamp(0.0, 1.0) * 100.0).round())
}

/// The name to show for an effect slot: the configured name from
/// `PEDALS/.names` if there is one, else "Effect N".
pub fn effect_name(slot: u8, names: Option<&SlotNames>) -> String {
    match names.and_then(|n| n.get(&slot)) {
        Some(entry) => entry.name.trim().to_string(),
        None => format!("Effect {slot}"),
    }
}

/// Optional accent colour for a slot (from `PEDALS/.names`); `None`
/// means use the theme's default accent.
pub fn effect_colour(slot: u8, names: Option<&SlotNames>) -> Option<Colour> {
    names
        .and_then(|n| n.get(&slot))
        .and_then(|entry| entry.colour.as_deref())
        .and_then(parse_colour)
}

/// MIDI volume value for a 0..1 slider value
#[allow(dead_code)] // kept for the Phase 3 value display / settings
pub fn midi_value(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * VOLUME_STEPS).round() as u8
}

/// Black or white text, whichever is more readable on `bg`
pub fn contrast_text(bg: Colour) -> Colour {
    // Rec. 709 relative luminance (sRGB values, sufficient for a
    // black/white choice)
    let lin = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * lin(bg[0]) + 0.7152 * lin(bg[1]) + 0.0722 * lin(bg[2]);
    if lum > 0.35 { TEXT_ON_ACCENT } else { TEXT }
}

/// Shared channel state for one effect: value, OSC and throttling
#[derive(Debug)]
pub struct EffectChannel {
    pub idx: u8,
    pub value: RefCell<f32>,
    osc: Arc<OscSender>,
    /// Last time an OSC message was sent (for throttling)
    last_osc: RefCell<Option<Instant>>,
    /// Last value sent over OSC
    sent: RefCell<f32>,
    /// `value` changed since the last `take_dirty`
    dirty: RefCell<bool>,
}

impl EffectChannel {
    pub fn new(osc: Arc<OscSender>, initial_value: f32, idx: u8) -> Self {
        // Initialise the mixer setting
        let msg = format!("/v/{idx}");
        if let Err(err) = osc.send(&msg, initial_value) {
            eprintln!(
                "Error qzn3t_gui: Sending OSC initialising EffectMixer: {msg}  Value: {initial_value}  err: {err}"
            );
        }
        Self {
            idx,
            value: RefCell::new(initial_value.clamp(0.0, 1.0)),
            osc,
            last_osc: RefCell::new(None),
            sent: RefCell::new(initial_value),
            dirty: RefCell::new(false),
        }
    }

    /// Send `value` to the mixer if it changed, at most once per
    /// `OSC_INTERVAL`.  `force` bypasses the rate limit (button steps
    /// and the end of a drag).
    pub fn send_osc(&self, value: f32, force: bool) {
        let value = value.clamp(0.0, 1.0);
        if (*self.sent.borrow() - value).abs() < f32::EPSILON {
            return;
        }
        let now = Instant::now();
        if !force
            && let Some(last) = *self.last_osc.borrow()
            && now.duration_since(last) < OSC_INTERVAL
        {
            return;
        }
        let msg = format!("/v/{}", self.idx);
        if let Err(err) = self.osc.send(&msg, value) {
            eprintln!("Error gui: OSC send failed: msg: {msg} value: {value}.  Error: {err}");
        }
        *self.last_osc.borrow_mut() = Some(now);
        *self.sent.borrow_mut() = value;
    }

    /// Set the value and send it live (throttled)
    pub fn set_value_live(&self, value: f32) {
        let value = value.clamp(0.0, 1.0);
        *self.value.borrow_mut() = value;
        *self.dirty.borrow_mut() = true;
        self.send_osc(value, false);
    }

    /// Set the value and send it immediately (bypassing the throttle)
    #[allow(dead_code)]
    pub fn set_value(&self, value: f32) {
        let value = value.clamp(0.0, 1.0);
        *self.value.borrow_mut() = value;
        *self.dirty.borrow_mut() = true;
        self.send_osc(value, true);
    }

    /// Set the value from outside the user (a board's stored volume, or
    /// another fader showing the same board): send it to the mixer, but do
    /// not count it as a user change to be written back
    pub fn sync_value(&self, value: f32) {
        let value = value.clamp(0.0, 1.0);
        *self.value.borrow_mut() = value;
        self.send_osc(value, true);
    }

    pub fn value(&self) -> f32 {
        *self.value.borrow()
    }

    /// Flush a pending (throttled) OSC message; call at the end of a drag
    pub fn flush_osc(&self) {
        let value = self.value();
        self.send_osc(value, true);
    }

    /// True if the value changed since the last call (for state writes)
    pub fn take_dirty(&self) -> bool {
        let d = *self.dirty.borrow();
        *self.dirty.borrow_mut() = false;
        d
    }
}

/// The interactive part of a card
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardPart {
    /// The fader track / thumb (drag)
    Fader,
}

/// One effect card (header, value read-out, fader) with its own state
pub struct EffectCard {
    bounds: RectF,
    channel: Rc<EffectChannel>,
    name: String,
    /// Accent colour override from `.names`; `None` = theme accent
    accent: Option<Colour>,
    selected: Rc<RefCell<bool>>,
    fader: RectF,
    /// Touch capture is active and the finger is on the fader
    dragging: bool,
}

impl EffectCard {
    /// Build a card in `bounds`.  `theme` is used to size the header and
    /// button row.
    pub fn new(
        bounds: RectF,
        theme: &Theme,
        name: String,
        accent: Option<Colour>,
        channel: Rc<EffectChannel>,
    ) -> Self {
        let pad = theme.gap();
        let (header, rest) = bounds
            .inset_xy(pad * 0.75, pad * 0.5)
            .split_top(theme.px(HEADER_H));
        // Value read-out row between the header and the fader; the
        // fader fills everything below it (there are no step buttons).
        let (_, fader_area) = rest.split_top(theme.px(VALUE_ROW_H));
        let fader_w = (fader_area.w * 0.34).max(theme.px(48.0));
        let fader = RectF::new(
            fader_area.center_x() - fader_w / 2.0,
            fader_area.y + pad * 0.5,
            fader_w,
            (fader_area.h - pad).max(0.0),
        );
        let _ = header; // the header is derived from `bounds` when painting
        Self {
            bounds,
            channel,
            name,
            accent,
            selected: Rc::new(RefCell::new(false)),
            fader,
            dragging: false,
        }
    }

    /// The accent colour for this card: its `.names` colour or the
    /// theme's default, with `mix` towards `with` (0 = pure accent)
    fn accent_mix(&self, with: Colour, mix: f32) -> Colour {
        theme::blend(self.accent.unwrap_or(ACCENT), with, mix)
    }

    #[allow(dead_code)]
    pub fn channel(&self) -> &Rc<EffectChannel> {
        &self.channel
    }
    #[cfg(test)]
    pub fn fader_rect(&self) -> RectF {
        self.fader
    }
    pub fn select(&self, selected: bool) {
        *self.selected.borrow_mut() = selected;
    }
    /// Update the card's label and accent (e.g. after the editor saved a
    /// board rename / reassignment / recolour)
    pub fn set_labels(&mut self, name: String, accent: Option<Colour>) {
        self.name = name;
        self.accent = accent;
    }
    pub fn is_selected(&self) -> bool {
        *self.selected.borrow()
    }

    fn header(&self, theme: &Theme) -> RectF {
        let pad = theme.gap() * 0.75;
        let (header, _) = self
            .bounds
            .inset_xy(pad, theme.gap() * 0.5)
            .split_top(theme.px(HEADER_H));
        header
    }

    /// Value (0..1) for a pointer y inside the fader track
    pub fn value_at(&self, y: f32) -> f32 {
        (1.0 - (y - self.fader.y) / self.fader.h).clamp(0.0, 1.0)
    }

    /// The y position of the thumb for a value
    #[allow(dead_code)]
    pub fn thumb_y(&self, value: f32) -> f32 {
        self.fader.y + self.fader.h * (1.0 - value.clamp(0.0, 1.0))
    }

    /// The card's interactive part under (x, y): the fader track column
    /// plus a little padding.  Nothing else on the card is interactive.
    pub fn part_at(&self, x: f32, y: f32) -> Option<CardPart> {
        if self.fader.expand(8.0).contains(x, y) {
            Some(CardPart::Fader)
        } else {
            None
        }
    }
}

impl Widget for EffectCard {
    fn bounds(&self) -> RectF {
        self.bounds
    }

    fn on_pointer(&mut self, event: PointerEvent) {
        match event.kind {
            MouseEventType::Down => {
                if self.part_at(event.x, event.y).is_some() {
                    self.dragging = true;
                    let v = self.value_at(event.y);
                    self.channel.set_value_live(v);
                }
            }
            MouseEventType::Move => {
                if self.dragging {
                    // Keep dragging even if the finger moves off the
                    // track sideways: the value follows the finger's y.
                    let v = self.value_at(event.y);
                    self.channel.set_value_live(v);
                }
            }
            MouseEventType::Up => {
                if self.dragging {
                    // A release inside the fader counts (a tap jumps to
                    // that value); a release outside just ends the drag
                    if self.part_at(event.x, event.y).is_some() {
                        let v = self.value_at(event.y);
                        self.channel.set_value_live(v);
                    }
                    self.dragging = false;
                    self.channel.flush_osc();
                }
            }
        }
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = &canvas.theme();
        let b = self.bounds;
        let selected = self.is_selected();
        let radius = theme.radius();

        // Card
        canvas.fill_rounded(b, radius, if selected { PANEL } else { BAR_BG });
        if selected {
            canvas.stroke_rounded(b, radius, self.accent.unwrap_or(ACCENT));
            canvas.stroke_rounded(
                b.inset(1.0),
                (radius - 1.0).max(0.0),
                self.accent.unwrap_or(ACCENT),
            );
        }

        // ---- Header: slot number, name, ACTIVE badge ----
        let header = self.header(theme);
        let (num_rect, rest) = header.split_left(theme.px(26.0));
        canvas.text(
            &self.channel.idx.to_string(),
            num_rect,
            FONT_SANS_BOLD,
            theme.font_heading(),
            if selected {
                self.accent.unwrap_or(ACCENT)
            } else {
                TEXT_DIM
            },
            Align::Left,
            VAlign::Middle,
        );
        let rest = rest.inset_xy(theme.px(2.0), 0.0);
        if selected {
            let badge_w = theme.px(54.0);
            let (name_rect, badge_rect) = rest.split_right(badge_w);
            let badge = RectF::new(
                badge_rect.x,
                badge_rect.center_y() - theme.px(9.0),
                badge_w,
                theme.px(18.0),
            );
            canvas.fill_rounded(badge, theme.px(4.0), self.accent_mix(TEXT_ON_ACCENT, 0.0));
            canvas.text(
                "ACTIVE",
                badge,
                FONT_SANS_BOLD,
                theme.px(11.0),
                contrast_text(self.accent.unwrap_or(ACCENT)),
                Align::Center,
                VAlign::Middle,
            );
            canvas.text(
                &self.name,
                name_rect,
                FONT_SANS_BOLD,
                theme.font_small(),
                TEXT,
                Align::Left,
                VAlign::Middle,
            );
        } else {
            canvas.text(
                &self.name,
                rest,
                FONT_SANS_BOLD,
                theme.font_small(),
                TEXT_DIM,
                Align::Left,
                VAlign::Middle,
            );
        }

        // ---- Fader ----
        let col = self.fader;
        let track_w = (col.w * 0.52).clamp(theme.px(26.0), theme.px(40.0));
        let track = RectF::new(col.center_x() - track_w / 2.0, col.y, track_w, col.h);
        canvas.fill_rounded(track, track_w / 2.0, RECESSED);

        let v = self.channel.value().clamp(0.0, 1.0);
        let thumb_y = col.y + col.h * (1.0 - v);
        // Filled part
        let fill = RectF::new(track.x, thumb_y, track.w, track.bottom() - thumb_y);
        if fill.h > 0.0 {
            canvas.fill_rounded(
                fill,
                track_w / 2.0,
                theme::blend(
                    RECESSED,
                    self.accent.unwrap_or(ACCENT),
                    if selected { 0.65 } else { 0.38 },
                ),
            );
        }
        // Thumb: chunky rounded bar across the track
        let thumb_h = theme.px(22.0) * if selected || self.dragging { 1.2 } else { 1.0 };
        let thumb_w = track.w + theme.px(22.0);
        let thumb_rect = RectF::new(
            track.center_x() - thumb_w / 2.0,
            thumb_y - thumb_h / 2.0,
            thumb_w,
            thumb_h,
        );
        canvas.fill_rounded(
            thumb_rect,
            thumb_h / 2.0,
            if self.dragging {
                WHITE
            } else if selected {
                self.accent.unwrap_or(ACCENT)
            } else {
                [0x5a, 0x64, 0x76, 0xff]
            },
        );

        // Scale: ticks on both sides of the track (major at 0/50/100,
        // minor at 25/75).  The numeric scale is the percentage above.
        let thumb_half = thumb_w / 2.0;
        let tick_gap = thumb_half + theme.px(3.0);
        for (f, len) in [(0.0, 9.0), (0.25, 5.0), (0.5, 9.0), (0.75, 5.0), (1.0, 9.0)] {
            let y = col.y + col.h * (1.0 - f);
            canvas.fill(
                RectF::new(track.right() + tick_gap, y, theme.px(len), 1.0),
                BORDER,
            );
            canvas.fill(
                RectF::new(track.x - tick_gap - theme.px(len), y, theme.px(len), 1.0),
                BORDER,
            );
        }

        // Value read-out: large percentage in its own row under the
        // header, followed by a thin level bar (0..100%)
        let val_text = format_percent(v);
        let header = self.header(theme);
        let val_row = RectF::new(
            header.x,
            header.bottom() + theme.px(2.0),
            header.w,
            theme.px(VALUE_ROW_H - 2.0),
        );
        let (val_rect, bar_row) = val_row.split_bottom(val_row.h * 0.28);
        canvas.text(
            &val_text,
            RectF::new(
                val_rect.x,
                val_rect.y - theme.px(2.0),
                val_rect.w,
                val_rect.h + theme.px(2.0),
            ),
            FONT_SANS_BOLD,
            theme.px(22.0),
            if selected { TEXT } else { TEXT_DIM },
            Align::Center,
            VAlign::Middle,
        );
        let bar = RectF::new(
            bar_row.x + theme.px(4.0),
            bar_row.y,
            bar_row.w - theme.px(8.0),
            theme.px(4.0),
        );
        canvas.fill_rounded(bar, theme.px(2.0), RECESSED);
        if v > 0.0 {
            let filled = RectF::new(bar.x, bar.y, bar.w * v, bar.h);
            canvas.fill_rounded(
                filled,
                theme.px(2.0),
                if selected {
                    self.accent.unwrap_or(ACCENT)
                } else {
                    theme::blend(RECESSED, self.accent.unwrap_or(ACCENT), 0.5)
                },
            );
        }
    }
}

/// Polls `.state` for the selected effect and writes back volume changes.
/// (Kept from the original design: `jack_midi` writes `selected` when
/// the foot controller changes effect.)
pub fn monitor_pedal_state(
    tx: Sender<PedalState>,
    pedal_state: PedalState,
    pedals_dir: PathBuf,
) -> std::thread::JoinHandle<()> {
    let mut stored_state = pedal_state;
    std::thread::spawn(move || {
        let path = pedals_dir.as_path();
        let (watcher_tx, watcher_rx) = channel();

        let mut watcher: RecommendedWatcher = match Watcher::new(
            watcher_tx,
            Config::default().with_poll_interval(Duration::from_millis(100)),
        ) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("Error qzn3t_gui: Failed to create file watcher: {e}");
                return;
            }
        };

        if let Err(e) = watcher.watch(path, RecursiveMode::NonRecursive) {
            eprintln!("Error qzn3t_gui: Failed to watch {}: {e}", path.display());
            return;
        }

        eprintln!(
            "DBG qzn3t_gui: Monitoring pedal state at: {}",
            path.display()
        );
        for event in watcher_rx.into_iter().flatten() {
            if let EventKind::Modify(modify_kind) = event.kind {
                let new_state = match read_state(path) {
                    Ok(Some(state)) => state,
                    Ok(None) => {
                        eprintln!("Error qzn3t_gui: Failed to read pedal state in file monitor");
                        continue;
                    }
                    Err(e) => {
                        eprintln!(
                            "DBG qzn3t_gui: State file event: {modify_kind:?}. Read error:  state: {}",
                            e
                        );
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

/// The strip of effect cards: owns the cards and the pedal state.
pub struct EffectStrip {
    bounds: RectF,
    pedal_state: PedalState,
    /// Where the state file is written
    pedals_dir: PathBuf,
    cards: Vec<EffectCard>,
    state_rx: Receiver<PedalState>,
    /// State changed since the last write to disk (volume moved)
    state_dirty: bool,
    initialised: bool,
    /// A pointer event touched a card since the last `poll`
    input_dirty: bool,
    /// Signature of the name sources (`switches.json`, `boards/`, `.names`)
    /// last read, so a change made by the editor's SAVE is picked up
    names_sig: Option<NamesSig>,
    /// Throttle for the name-signature check
    last_names_check: Option<Instant>,
    /// The board assigned to each slot, with its stored volume (last read
    /// from `switches.json` + `boards/`; empty when there are no boards)
    slot_boards: std::collections::HashMap<u8, (String, Option<f32>)>,
    /// Slots whose fader moved since the last release (their boards' volume
    /// is written to the board JSON when the finger lifts)
    touched_slots: Vec<u8>,
}

/// Modification-time signature of the files that give the cards their names
/// and colours
type NamesSig = Vec<(String, Option<std::time::SystemTime>)>;

/// Modification times of `switches.json`, `.names`, the `boards/` directory
/// and each `boards/*.json`
fn names_signature(pedals_dir: &Path) -> NamesSig {
    let mut sig: NamesSig = Vec::new();
    let mut push = |path: PathBuf| {
        let t = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        sig.push((path.to_string_lossy().into_owned(), t));
    };
    push(pedals_dir.join("switches.json"));
    push(pedals_dir.join(".names"));
    let boards_dir = pedals_dir.join("boards");
    push(boards_dir.clone());
    if let Ok(entries) = std::fs::read_dir(&boards_dir) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        files.sort();
        for f in files {
            push(f);
        }
    }
    sig
}

/// The board assigned to each switch slot, with its stored volume.
///
/// A board's volume lives in the board's JSON (`boards/<name>.json`), not in
/// `.state`: it belongs to the pedalboard, so a switch that holds the board
/// plays it at the board's volume (see `pedal_state::Board::volume`).
/// Returns an empty map when there are no boards/assignment (the old mod-ui
/// path, where `.state`'s `choices` are the only volumes).
pub fn slot_boards(pedals_dir: &Path) -> std::collections::HashMap<u8, (String, Option<f32>)> {
    let mut out = std::collections::HashMap::new();
    let Ok(boards) = pedal_state::load_boards(pedals_dir) else {
        return out;
    };
    let Ok(assignment) = pedal_state::load_assignment(pedals_dir) else {
        return out;
    };
    for s in &assignment.slots {
        let Some(name) = s.board.as_deref() else { continue };
        if let Some(b) = boards.iter().find(|b| b.name == name) {
            out.insert(s.slot, (name.to_string(), b.volume));
        }
    }
    out
}

/// The slot names/colours for the main screen: from `switches.json` +
/// `boards/` when boards are assigned, else the `.names` file
pub fn slot_names_from_disk(pedals_dir: &Path) -> Option<SlotNames> {
    if let Ok(boards) = pedal_state::load_boards(pedals_dir)
        && let Ok(assignment) = pedal_state::load_assignment(pedals_dir)
        && boards
            .iter()
            .any(|b| assignment.slots.iter().any(|s| s.board.as_deref() == Some(b.name.as_str())))
    {
        return Some(crate::editor::names_from_boards(&assignment, &boards));
    }
    pedal_state::load_names(pedals_dir).ok().flatten()
}

impl EffectStrip {
    pub fn new(
        bounds: RectF,
        pedal_state: PedalState,
        cards: Vec<EffectCard>,
        pedals_dir: PathBuf,
    ) -> Self {
        let (state_tx, state_rx) = channel();
        let _jh = monitor_pedal_state(state_tx, pedal_state.clone(), pedals_dir.clone());
        let names_sig = Some(names_signature(&pedals_dir));
        let slot_boards = slot_boards(&pedals_dir);
        // Start each fader at its board's stored volume (when it has one)
        for c in &cards {
            if let Some((_, Some(volume))) = slot_boards.get(&c.channel.idx)
                && (c.channel.value() - *volume).abs() > 1e-8
            {
                c.channel.sync_value(*volume);
            }
        }
        Self {
            bounds,
            pedal_state,
            pedals_dir,
            cards,
            state_rx,
            state_dirty: false,
            initialised: false,
            input_dirty: false,
            names_sig,
            last_names_check: None,
            slot_boards,
            touched_slots: Vec::new(),
        }
    }

    /// Re-read the card names/colours when their files changed on disk
    /// (the editor's SAVE rewrites `switches.json` / `boards/`), at most
    /// every 500 ms.  Returns true when a card's label changed.
    fn refresh_names(&mut self) -> bool {
        let due = self
            .last_names_check
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
        if !due {
            return false;
        }
        self.last_names_check = Some(Instant::now());
        let sig = names_signature(&self.pedals_dir);
        if self.names_sig.as_ref() == Some(&sig) {
            return false;
        }
        self.names_sig = Some(sig);
        let names = slot_names_from_disk(&self.pedals_dir);
        let mut changed = false;
        for c in self.cards.iter_mut() {
            let slot = c.channel.idx;
            let name = effect_name(slot, names.as_ref());
            let accent = effect_colour(slot, names.as_ref());
            if c.name != name || c.accent != accent {
                c.set_labels(name, accent);
                changed = true;
            }
        }
        // A board's volume belongs to the board: when a slot's board (or its
        // stored volume) changed on disk, move the fader to that volume and
        // send it to the mixer.  A fader being dragged is left alone.
        self.slot_boards = slot_boards(&self.pedals_dir);
        for c in self.cards.iter() {
            if c.dragging {
                continue;
            }
            let slot = c.channel.idx;
            if let Some((_, Some(volume))) = self.slot_boards.get(&slot)
                && (c.channel.value() - *volume).abs() > 1e-8
            {
                c.channel.sync_value(*volume);
                changed = true;
            }
        }
        changed
    }

    /// Write the volumes the user set with the faders into the boards assigned
    /// to those slots (`boards/<name>.json`), and keep every fader showing the
    /// same board in step.  Called on release (no card is dragging).
    fn write_touched_board_volumes(&mut self) {
        if self.touched_slots.is_empty() {
            return;
        }
        let touched = std::mem::take(&mut self.touched_slots);
        for slot in touched {
            let Some((board, _)) = self.slot_boards.get(&slot).cloned() else {
                continue;
            };
            let Some(card) = self.cards.iter().find(|c| c.channel.idx == slot) else {
                continue;
            };
            let volume = card.channel.value();
            match pedal_state::set_board_volume(&board, volume, &self.pedals_dir) {
                Ok(Some(v)) => {
                    // Update the cached volume and any other fader showing
                    // the same board (several switches may share a board)
                    for (_, entry) in self.slot_boards.iter_mut().filter(|(_, (b, _))| *b == board) {
                        entry.1 = Some(v);
                    }
                    for c in self.cards.iter() {
                        if c.channel.idx == slot {
                            continue;
                        }
                        if self.slot_boards.get(&c.channel.idx).is_some_and(|(b, _)| *b == board)
                            && (c.channel.value() - v).abs() > 1e-8
                        {
                            c.channel.sync_value(v);
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("Error gui: Cannot write volume for board {board}: {e}"),
            }
        }
    }

    #[cfg(test)]
    pub fn cards(&self) -> &[EffectCard] {
        &self.cards
    }

    fn sync_selection(&mut self, selected: Option<u8>) -> bool {
        let mut changed = false;
        for c in self.cards.iter() {
            let new_sel = selected == Some(c.channel.idx);
            if c.is_selected() != new_sel {
                c.select(new_sel);
                changed = true;
            }
        }
        self.pedal_state.selected = selected;
        changed
    }

    /// Poll without a canvas (tests)
    #[cfg(test)]
    pub(crate) fn poll_for_test(&mut self) -> bool {
        self.poll()
    }

    /// Check the state channel and the cards for changes.  Volume is
    /// written to `.state` when the user lifts the finger (i.e. when no
    /// card is dragging).
    fn poll(&mut self) -> bool {
        let mut dirty = false;
        if !self.initialised {
            self.initialised = true;
            dirty |= self.sync_selection(self.pedal_state.selected);
        }
        if let Ok(r_state) = self.state_rx.try_recv() {
            dirty |= self.sync_selection(r_state.selected);
        }
        dirty |= self.refresh_names();
        // Volumes: mirror card values into the state and note changes
        let mut volume_dirty = false;
        for c in self.cards.iter() {
            let idx = c.channel.idx;
            let value = c.channel.value();
            if let Some(choice) = self.pedal_state.choices.iter_mut().find(|x| x.0 == idx)
                && (choice.1 - value).abs() > 1e-8
            {
                choice.1 = value;
                volume_dirty = true;
            }
            // Consume the card's dirty flag so the strip knows something
            // moved, but only *write* once no card is dragging.
            if c.channel.take_dirty() {
                dirty = true;
                self.state_dirty = true;
                if !self.touched_slots.contains(&idx) {
                    self.touched_slots.push(idx);
                }
            }
        }
        let dragging = self.cards.iter().any(|c| c.dragging);
        if !dragging {
            // The finger lifted: remember the slider values in the boards
            // (a board's volume travels with the board)
            self.write_touched_board_volumes();
        }
        if (volume_dirty || self.state_dirty) && !dragging {
            self.state_dirty = false;
            dirty = true;
            if let Err(err) = write_state(&self.pedal_state, &self.pedals_dir) {
                eprintln!("Error gui:  Cannot write state: {err}");
            }
        }
        dirty |= std::mem::take(&mut self.input_dirty);
        dirty
    }
}

impl Widget for EffectStrip {
    fn bounds(&self) -> RectF {
        self.bounds
    }

    fn on_pointer(&mut self, event: PointerEvent) {
        // Route to the card that has a drag in progress, else the card
        // under the pointer.
        let target = self.cards.iter().position(|c| c.dragging).or_else(|| {
            self.cards
                .iter()
                .position(|c| c.part_at(event.x, event.y).is_some())
        });
        if let Some(i) = target {
            self.cards[i].on_pointer(event);
            self.input_dirty = true;
        }
    }

    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        self.poll()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        canvas.fill(self.bounds, BG);
        for c in self.cards.iter_mut() {
            c.paint(canvas);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::UdpSocket;

    fn temp_osc() -> (Arc<OscSender>, UdpSocket, u16) {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let port = rx.local_addr().unwrap().port();
        let osc = Arc::new(OscSender::new("127.0.0.1:0", &format!("127.0.0.1:{port}")).unwrap());
        (osc, rx, port)
    }

    #[test]
    fn format_percent_rounds() {
        assert_eq!(format_percent(0.0), "0%");
        assert_eq!(format_percent(0.5), "50%");
        assert_eq!(format_percent(0.407), "41%");
        assert_eq!(format_percent(1.0), "100%");
        assert_eq!(format_percent(1.5), "100%");
    }

    #[test]
    fn midi_value_scales() {
        assert_eq!(midi_value(0.0), 0);
        assert_eq!(midi_value(0.5), 64);
        assert_eq!(midi_value(1.0), 127);
    }

    #[test]
    fn effect_channel_set_value_clamps_and_sends() {
        let (osc, rx, _) = temp_osc();
        let ch = EffectChannel::new(osc, 0.5, 3);
        // Initial value was sent at construction
        let mut buf = [0u8; 64];
        assert!(rx.recv_from(&mut buf).is_ok());

        ch.set_value(0.75);
        assert!((ch.value() - 0.75).abs() < 1e-6);
        let (n, _) = rx.recv_from(&mut buf).unwrap();
        assert!(n > 0);
        // Values clamp to 0..1
        ch.set_value(-1.0);
        assert_eq!(ch.value(), 0.0);
        assert!(rx.recv_from(&mut buf).is_ok());
        ch.set_value(2.0);
        assert_eq!(ch.value(), 1.0);
        assert!(rx.recv_from(&mut buf).is_ok());
        // Setting the same value again sends nothing
        ch.set_value(1.0);
        assert!(rx.recv_from(&mut buf).is_err());
    }

    #[test]
    fn live_osc_is_throttled_and_flushed() {
        let (osc, rx, _) = temp_osc();
        let ch = EffectChannel::new(osc, 0.5, 1);
        let mut buf = [0u8; 64];
        assert!(rx.recv_from(&mut buf).is_ok()); // initial
        // Rapid live updates: only the first goes out (rate limit)
        ch.set_value_live(0.6);
        ch.set_value_live(0.7);
        ch.set_value_live(0.8);
        let mut count = 0;
        while rx.recv_from(&mut buf).is_ok() {
            count += 1;
        }
        assert_eq!(count, 1, "expected exactly one throttled message");
        // Flushing at the end of the drag sends the latest value
        ch.flush_osc();
        let mut count = 0;
        while rx.recv_from(&mut buf).is_ok() {
            count += 1;
        }
        assert_eq!(count, 1);
        // A value identical to what was last sent is not re-sent
        ch.flush_osc();
        assert!(rx.recv_from(&mut buf).is_err());
    }

    #[test]
    fn card_layout_and_fader_pointer() {
        let (osc, _rx, _) = temp_osc();
        let theme = Theme::new(1280, 640);
        let bounds = RectF::new(0.0, 200.0, 300.0, 440.0);
        let ch = Rc::new(EffectChannel::new(osc, 0.5, 1));
        let mut card = EffectCard::new(bounds, &theme, "Effect 1".into(), None, ch.clone());
        assert!(bounds.contains_rect(&card.fader));
        // The fader reaches close to the bottom of the card (no button row)
        let card_inner = bounds.inset_xy(theme.gap() * 0.75, theme.gap() * 0.5);
        assert!(card.fader.bottom() > card_inner.bottom() - theme.gap() * 3.0);
        // Only the fader column is interactive; the header is not
        let header = card.header(&theme);
        assert_eq!(card.part_at(header.center_x(), header.center_y()), None);
        assert_eq!(
            card.part_at(card.fader.center_x(), card.fader.center_y()),
            Some(CardPart::Fader)
        );
        // Fader press: value follows y
        let col = card.fader;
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
        card.on_pointer(down(col.center_x(), col.y + 1.0));
        assert!(ch.value() > 0.98, "value {}", ch.value());
        card.on_pointer(mv(col.center_x(), col.center_y()));
        assert!((ch.value() - 0.5).abs() < 0.02, "value {}", ch.value());
        card.on_pointer(up(col.center_x(), col.center_y()));
        assert!(!card.dragging);
        assert!((ch.value() - 0.5).abs() < 0.02, "value {}", ch.value());
        // A drag released outside the fader keeps the last value and
        // does not jump
        card.on_pointer(down(col.center_x(), col.y + col.h * 0.25));
        assert!(ch.value() > 0.7, "value {}", ch.value());
        card.on_pointer(mv(bounds.x - 30.0, col.y + col.h * 0.25));
        card.on_pointer(up(bounds.x - 30.0, bounds.y + bounds.h + 30.0));
        assert!(!card.dragging);
        assert!(ch.value() > 0.7, "value {}", ch.value());
        // A press outside the fader column does nothing
        card.on_pointer(down(bounds.x + 5.0, col.center_y()));
        assert!(!card.dragging);
        // Name fallback
        assert_eq!(effect_name(2, None), "Effect 2");
        // Names from `.names` override the fallback
        let mut names = SlotNames::new();
        names.insert(
            2,
            pedal_state::SlotName {
                name: "Overdrive".into(),
                colour: Some("#e55353".into()),
            },
        );
        assert_eq!(effect_name(2, Some(&names)), "Overdrive");
        assert_eq!(
            effect_colour(2, Some(&names)),
            Some([0xe5, 0x53, 0x53, 0xff])
        );
        assert_eq!(effect_colour(1, Some(&names)), None);
        assert_eq!(effect_name(1, Some(&names)), "Effect 1");
        // Contrast helper picks black on light colours, white on dark
        assert_eq!(contrast_text([0xf2, 0xf4, 0xf7, 0xff]), TEXT_ON_ACCENT);
        assert_eq!(contrast_text([0x10, 0x12, 0x16, 0xff]), TEXT);
    }

    #[test]
    fn fader_stores_the_volume_in_the_board_not_the_slot() {
        use pedal_state::{Board, Plugin, SwitchAssignment, SwitchSlot};
        let dir = std::env::temp_dir().join(format!("qzn3t-board-volume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("boards")).unwrap();
        std::fs::write(dir.join("pedal.cfg"), "j LV2 1 pedal_1\nj LV2 2 pedal_2\nj LV2 3 pedal_3\n").unwrap();
        // Board "A" (volume 0.3) on switches 1 and 3, board "B" on switch 2
        // (no volume stored yet)
        let mut a = Board::new("A");
        a.plugins = vec![Plugin { uri: "http://x/a".into(), params: Default::default() }];
        a.volume = Some(0.3);
        let b = Board::new("B");
        pedal_state::save_board(&a, &dir).unwrap();
        pedal_state::save_board(&b, &dir).unwrap();
        pedal_state::save_assignment(
            &SwitchAssignment {
                version: 1,
                slots: vec![
                    SwitchSlot { slot: 1, board: Some("A".into()) },
                    SwitchSlot { slot: 2, board: Some("B".into()) },
                    SwitchSlot { slot: 3, board: Some("A".into()) },
                ],
            },
            &dir,
        )
        .unwrap();
        // `.state` still holds the slot volumes from before (stale)
        let state = PedalState {
            selected: Some(1),
            choices: vec![(1, 0.9), (2, 0.5), (3, 0.9)],
        };
        write_state(&state, &dir).unwrap();
        let (osc, rx, _port) = temp_osc();
        let theme = Theme::new(1280, 640);
        let l = crate::layout(1280, 640, 3);
        let mut cards = Vec::new();
        for (i, (slot, volume)) in state.choices.iter().enumerate() {
            let ch = Rc::new(EffectChannel::new(osc.clone(), *volume, *slot));
            cards.push(EffectCard::new(l.cards[i], &theme, format!("Effect {slot}"), None, ch));
        }
        let mut strip = EffectStrip::new(l.body, state.clone(), cards, dir.clone());
        // Both switches holding board A move to its volume; switch 2's board
        // has no volume so its fader keeps the `.state` fallback
        strip.poll_for_test();
        assert!((strip.cards()[0].channel.value() - 0.3).abs() < 1e-6);
        assert!((strip.cards()[1].channel.value() - 0.5).abs() < 1e-6);
        assert!((strip.cards()[2].channel.value() - 0.3).abs() < 1e-6);

        // Drag switch 2's fader (board B) to the top and release
        let f = strip.cards()[1].fader_rect();
        let ev = |kind, x: f32, y: f32| PointerEvent { kind, x, y };
        strip.on_pointer(ev(MouseEventType::Down, f.center_x(), f.y + 1.0));
        strip.poll_for_test();
        // While dragging, the board file is not touched
        assert_eq!(
            pedal_state::load_boards(&dir).unwrap().iter().find(|x| x.name == "B").unwrap().volume,
            None
        );
        strip.on_pointer(ev(MouseEventType::Up, f.center_x(), f.y + 1.0));
        strip.poll_for_test();
        // The board remembers the fader value; the other board is untouched
        let boards = pedal_state::load_boards(&dir).unwrap();
        let vb = boards.iter().find(|x| x.name == "B").unwrap().volume.unwrap();
        assert!((vb - 1.0).abs() < 0.02, "{vb}");
        let va = boards.iter().find(|x| x.name == "A").unwrap().volume.unwrap();
        assert!((va - 0.3).abs() < 1e-6, "{va}");
        // `.state` is kept in step as the fallback
        let st = read_state(&dir).unwrap().unwrap();
        assert!((st.choices[1].1 - vb).abs() < 1e-6, "{:?}", st.choices);

        // Drag switch 1's fader (board A, shared with switch 3) to the
        // bottom: A stores the new volume and switch 3's fader follows
        let f1 = strip.cards()[0].fader_rect();
        strip.on_pointer(ev(MouseEventType::Down, f1.center_x(), f1.bottom() - 1.0));
        strip.on_pointer(ev(MouseEventType::Up, f1.center_x(), f1.bottom() - 1.0));
        strip.poll_for_test();
        let va2 = pedal_state::load_boards(&dir).unwrap().iter().find(|x| x.name == "A").unwrap().volume.unwrap();
        assert!(va2 < 0.02, "{va2}");
        assert!((strip.cards()[2].channel.value() - va2).abs() < 1e-6);
        // B's volume is unchanged
        let vb2 = pedal_state::load_boards(&dir).unwrap().iter().find(|x| x.name == "B").unwrap().volume.unwrap();
        assert!((vb2 - vb).abs() < 1e-6);

        // Reassign switch 2 to board "A": the fader moves to A's volume
        // and the change reaches the mixer; B keeps its own volume
        pedal_state::save_assignment(
            &SwitchAssignment {
                version: 1,
                slots: vec![
                    SwitchSlot { slot: 1, board: Some("A".into()) },
                    SwitchSlot { slot: 2, board: Some("A".into()) },
                    SwitchSlot { slot: 3, board: Some("A".into()) },
                ],
            },
            &dir,
        )
        .unwrap();
        // Drain the OSC messages sent so far, then reassign
        let mut buf = [0u8; 256];
        while rx.recv_from(&mut buf).is_ok() {}
        strip.last_names_check = None;
        strip.poll_for_test();
        assert!((strip.cards()[1].channel.value() - va2).abs() < 1e-6);
        // The mixer got the new volume on switch 2's channel (`/v/2`)
        let mut last = None;
        while let Ok((n, _)) = rx.recv_from(&mut buf) {
            if let Ok((_, rosc::OscPacket::Message(m))) = rosc::decoder::decode_udp(&buf[..n]) {
                last = Some((m.addr, m.args));
            }
        }
        match last {
            Some((addr, args)) => {
                assert_eq!(addr, "/v/2");
                assert_eq!(args, vec![rosc::OscType::Float(va2)]);
            }
            other => panic!("expected an OSC /v/2 for switch 2, got {other:?}"),
        }
        let boards = pedal_state::load_boards(&dir).unwrap();
        assert!((boards.iter().find(|x| x.name == "B").unwrap().volume.unwrap() - vb).abs() < 0.02);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_refreshes_card_names_when_the_editor_saves() {
        use pedal_state::{Board, Plugin, SwitchAssignment, SwitchSlot};
        let dir = std::env::temp_dir().join(format!("qzn3t-names-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("boards")).unwrap();
        std::fs::write(dir.join("pedal.cfg"), "j LV2 1 pedal_1\nj LV2 2 pedal_2\n").unwrap();
        let state = PedalState { selected: Some(1), choices: vec![(1, 0.5), (2, 0.5)] };
        let (osc, _rx, _) = temp_osc();
        let theme = Theme::new(1280, 640);
        let l = crate::layout(1280, 640, 2);
        let mut cards = Vec::new();
        for (i, (slot, volume)) in state.choices.iter().enumerate() {
            let ch = Rc::new(EffectChannel::new(osc.clone(), *volume, *slot));
            cards.push(EffectCard::new(l.cards[i], &theme, format!("Effect {slot}"), None, ch));
        }
        let mut strip = EffectStrip::new(l.body, state.clone(), cards, dir.clone());
        assert_eq!(strip.cards()[0].name, "Effect 1");
        // The editor saves a board "Fuzz" assigned to switch 1 with a colour
        let board = Board {
            version: 1,
            name: "Fuzz".into(),
            colour: Some("#e55353".into()),
            plugins: vec![Plugin { uri: "http://x/a".into(), params: Default::default() }],
            pipes: vec![],
            volume: None,
            extras: Default::default(),
        };
        pedal_state::save_board(&board, &dir).unwrap();
        pedal_state::save_assignment(
            &SwitchAssignment {
                version: 1,
                slots: vec![
                    SwitchSlot { slot: 1, board: Some("Fuzz".into()) },
                    SwitchSlot { slot: 2, board: None },
                ],
            },
            &dir,
        )
        .unwrap();
        // Wait past the throttle and poll: the card picks up the new name
        strip.last_names_check = None;
        strip.poll_for_test();
        assert_eq!(strip.cards()[0].name, "Fuzz");
        assert_eq!(strip.cards()[0].accent, Some([0xe5, 0x53, 0x53, 0xff]));
        assert_eq!(strip.cards()[1].name, "Effect 2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
