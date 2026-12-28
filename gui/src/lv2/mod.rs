//! The local LV2 editor: talk to `mod-host`, list the installed plugins and
//! edit pedalboards on the touch screen without stopping the audio.
//!
//! This module holds the editor's state and the host worker; the UI is in
//! `crate::editor`.

pub mod catalogue;
pub mod mod_host;
pub mod plan;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use catalogue::CatalogueLoader;
use mod_host::{HostError, HostRequest, HostWorker};
use pedal_state::{Board, Plugin, SwitchAssignment};

/// How long a toast message stays visible
pub const TOAST_TIME: Duration = Duration::from_secs(4);
/// Reserved mixer channel for the edit bus (audition)
pub const EDIT_BUS_CHANNEL: u16 = plan::EDIT_BUS_CHANNEL;

/// What the editor's status shows
#[derive(Debug, Clone, PartialEq)]
pub enum EditorStatus {
    Idle,
    /// The host could not be reached
    Unavailable(String),
    /// Connected, all edits applied
    Ready,
    /// A transaction is running on the worker
    Busy,
    /// The last transaction failed and was rolled back
    Failed(String),
}

/// A draft of the editable state: the boards, the switch assignment and the
/// board on the edit bus (audition)
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub boards: Vec<Board>,
    pub assignment: SwitchAssignment,
    pub edit_bus: Option<String>,
}

/// Outcome of a transaction (sent from the worker thread)
#[derive(Debug, Clone, PartialEq)]
pub enum TxOutcome {
    Ok { target: plan::TargetState },
    Failed { done: Vec<plan::Op>, error: String },
    Unavailable(String),
}

/// Shared editor state (owned by the editor overlay widget)
pub struct EditorState {
    pub pedals_dir: PathBuf,
    pub host_addr: String,
    pub catalogue: CatalogueLoader,
    /// The draft being edited (what the user sees)
    pub boards: Vec<Board>,
    pub assignment: SwitchAssignment,
    pub edit_bus: Option<String>,
    /// `<board>#<plugin index>` of the open Controls screen
    pub focus: Option<String>,
    /// The switch the foot controller selected (`.state.selected`)
    pub selected_slot: Option<u8>,
    /// The saved state (on disk) for dirty detection and discard
    pub saved_boards: Vec<Board>,
    pub saved_assignment: SwitchAssignment,

    /// Host state the last committed draft produced (what the host has now,
    /// apart from an in-flight transaction)
    committed: plan::HostState,
    /// The last committed draft (the undo snapshot for the next change)
    last_committed: Option<Draft>,
    /// The draft that was saved before the last committed change (undo)
    pub undo: Option<Draft>,
    /// Transaction in flight: (new draft, undo snapshot on success)
    pending_commit: Option<(Draft, Option<Draft>)>,
    /// A newer draft to send when the running transaction ends
    queued: Option<(Draft, Option<Draft>)>,
    tx_rx: Option<Receiver<TxOutcome>>,
    /// Worker owning the persistent host connection (param_set/get etc.)
    worker: Option<HostWorker>,
    pub status: EditorStatus,
    pub message: Option<(String, Instant)>,
    pub last_error: Option<String>,
    /// Set by the Browse screen's Rescan button
    pub rescan_requested: bool,
    /// Live parameter values already sent to the host, to rate-limit drags
    last_param_send: RefCell<Option<(u16, String, Instant)>>,
    /// Last time `.state` was checked for a foot-switch selection change
    last_state_check: Option<Instant>,
    /// Modification times of `switches.json` + `boards/*.json` last read: a
    /// change means the web editor (mod-ui bridge / fallback) edited PEDALS
    /// behind the local editor's back, so the boards/assignment are re-read
    disk_sig: Option<Vec<(String, Option<std::time::SystemTime>)>>,
    /// Throttle for the disk-signature check
    last_disk_check: Option<Instant>,
}

/// Minimum interval between live `param_set` messages during a drag
pub const PARAM_SEND_INTERVAL: Duration = Duration::from_millis(30);
/// How often the editor checks `.state` for a foot-switch selection change
pub const STATE_POLL_INTERVAL: Duration = Duration::from_millis(250);

impl EditorState {
    /// Build from disk (`boards/`, `switches.json`, `.state`) and start
    /// loading the catalogue from cache (or scanning in the background).
    pub fn load(pedals_dir: &Path, host_addr: &str) -> Self {
        let boards = pedal_state::load_boards(pedals_dir).unwrap_or_else(|e| {
            eprintln!("Error editor: cannot load boards: {e}");
            Vec::new()
        });
        let assignment = pedal_state::load_assignment(pedals_dir).unwrap_or_else(|e| {
            eprintln!("Error editor: cannot load switches: {e}");
            pedal_state::default_assignment(&pedal_state::pedal_slots_for(pedals_dir))
        });
        let selected_slot = pedal_state::load_state(pedals_dir)
            .ok()
            .flatten()
            .and_then(|s| s.selected);
        // What the start-up cfgEffects/generator put into mod-host and Jack:
        // every assigned board's plugins are loaded and the selected switch's
        // route is connected (jack_midi does that on the first switch press;
        // the GUI starts after it, with `.state.selected` set).
        let committed = initial_host_state(&assignment, &boards, selected_slot);
        let initial_draft = Draft {
            boards: boards.clone(),
            assignment: assignment.clone(),
            edit_bus: None,
        };
        let mut state = Self {
            pedals_dir: pedals_dir.to_path_buf(),
            host_addr: host_addr.to_string(),
            catalogue: CatalogueLoader::new(),
            saved_boards: boards.clone(),
            saved_assignment: assignment.clone(),
            boards,
            assignment,
            edit_bus: None,
            focus: None,
            selected_slot,
            committed,
            last_committed: Some(initial_draft),
            undo: None,
            pending_commit: None,
            queued: None,
            tx_rx: None,
            worker: None,
            status: EditorStatus::Idle,
            message: None,
            last_error: None,
            rescan_requested: false,
            last_param_send: RefCell::new(None),
            last_state_check: None,
            disk_sig: None,
            last_disk_check: None,
        };
        state.disk_sig = Some(state.disk_signature());
        state.catalogue.ensure_loaded(false);
        state
    }

    /// Modification-time signature of the files the editor's boards and
    /// assignment come from (`switches.json`, `boards/*.json`).
    fn disk_signature(&self) -> Vec<(String, Option<std::time::SystemTime>)> {
        let mut sig = Vec::new();
        let mut push = |path: PathBuf| {
            let t = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            sig.push((path.to_string_lossy().into_owned(), t));
        };
        push(self.pedals_dir.join("switches.json"));
        let boards_dir = self.pedals_dir.join("boards");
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

    /// Re-read `boards/` + `switches.json` when they changed on disk (the
    /// web editor saves directly to the PEDALS files while the GUI runs;
    /// the local editor's state is loaded at start-up and would otherwise
    /// keep showing the old boards and switch assignment — the deleted
    /// board still listed, a new one not offered by ASSIGN…).  Only when the
    /// local draft is clean and no transaction is running: an unsaved edit
    /// is never clobbered.  Returns true when the state changed.
    pub fn reload_from_disk(&mut self) -> bool {
        let due = self
            .last_disk_check
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
        if !due || self.tx_rx.is_some() || self.dirty() {
            return false;
        }
        self.last_disk_check = Some(Instant::now());
        let sig = self.disk_signature();
        if self.disk_sig.as_ref() == Some(&sig) {
            return false;
        }
        self.disk_sig = Some(sig);
        let boards = pedal_state::load_boards(&self.pedals_dir).unwrap_or_else(|e| {
            eprintln!("Error editor: cannot load boards: {e}");
            self.boards.clone()
        });
        let assignment = pedal_state::load_assignment(&self.pedals_dir).unwrap_or_else(|e| {
            eprintln!("Error editor: cannot load switches: {e}");
            self.assignment.clone()
        });
        if boards == self.boards && assignment == self.assignment {
            return false;
        }
        self.boards = boards;
        self.assignment = assignment;
        self.saved_boards = self.boards.clone();
        self.saved_assignment = self.assignment.clone();
        // The web editor put the host into this state (the same planner);
        // start the next transaction from it, like `load` does.
        self.committed = initial_host_state(&self.assignment, &self.boards, self.selected_slot);
        self.last_committed = Some(Draft {
            boards: self.boards.clone(),
            assignment: self.assignment.clone(),
            edit_bus: None,
        });
        self.edit_bus = None;
        self.undo = None;
        self.focus = None;
        true
    }

    pub fn draft(&self) -> Draft {
        Draft {
            boards: self.boards.clone(),
            assignment: self.assignment.clone(),
            edit_bus: self.edit_bus.clone(),
        }
    }

    /// True when the draft differs from what is stored on disk
    pub fn dirty(&self) -> bool {
        self.boards != self.saved_boards || self.assignment != self.saved_assignment
    }

    pub fn busy(&self) -> bool {
        self.tx_rx.is_some()
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        eprintln!("DBG editor: {msg}");
        self.message = Some((msg, Instant::now()));
    }

    pub fn toast_text(&self) -> Option<&str> {
        self.message
            .as_ref()
            .filter(|(_, t)| t.elapsed() < TOAST_TIME)
            .map(|(m, _)| m.as_str())
    }

    pub fn board(&self, name: &str) -> Option<&Board> {
        self.boards.iter().find(|b| b.name == name)
    }

    // ---- Threads ----

    fn ensure_worker(&mut self) {
        if self.worker.is_none() {
            self.worker = Some(HostWorker::spawn(&self.host_addr, || {}));
        }
    }

    fn drain_worker(&mut self) -> bool {
        let mut changed = false;
        let mut unavailable = false;
        let mut refused: Option<HostError> = None;
        if let Some(w) = &self.worker {
            while let Some(reply) = w.try_recv() {
                if let Err(e) = reply {
                    eprintln!("DBG editor: host reply error: {e}");
                    if matches!(e, HostError::Unavailable(_)) {
                        unavailable = true;
                    } else {
                        refused = Some(e);
                    }
                }
            }
        }
        if unavailable && self.status == EditorStatus::Ready {
            self.status = EditorStatus::Unavailable(self.host_addr.clone());
            changed = true;
        } else if let Some(e) = refused
            && self.status == EditorStatus::Ready
        {
            self.toast(format!("Host refused edit: {e}"));
            changed = true;
        }
        changed
    }

    // ---- Transactions ----

    /// Send the current draft to the host.  `undo` is the snapshot to restore
    /// on Undo if this change commits.
    fn transact(&mut self, undo: Option<Draft>) {
        if self.tx_rx.is_some() {
            self.queued = Some((self.draft(), undo));
            return;
        }
        let old = self.committed.clone();
        let (target, ops) = plan::target_state(
            &self.assignment,
            &self.boards,
            self.selected_slot,
            self.edit_bus.as_deref(),
            &old,
        );
        if ops.is_empty() {
            self.committed = plan::state_for(&target, &self.assignment);
            if let Some(u) = undo {
                self.undo = Some(u);
            }
            self.last_committed = Some(self.draft());
            return;
        }
        let (tx, rx) = channel();
        let addr = self.host_addr.clone();
        let ops_thread = ops.clone();
        let target_for_reply = target.clone();
        std::thread::spawn(move || {
            let outcome = run_transaction(&addr, &ops_thread, target_for_reply);
            let _ = tx.send(outcome);
        });
        self.tx_rx = Some(rx);
        self.pending_commit = Some((self.draft(), undo));
        self.status = EditorStatus::Busy;
    }

    /// Start a user change: remember the previous committed draft for undo
    fn change(&mut self) {
        let prev = self.last_committed.clone();
        self.transact(prev);
    }

    fn start_queued(&mut self, new: Draft, undo: Option<Draft>) {
        self.boards = new.boards.clone();
        self.assignment = new.assignment.clone();
        self.edit_bus = new.edit_bus.clone();
        let old = self.committed.clone();
        let (target, ops) = plan::target_state(
            &self.assignment,
            &self.boards,
            self.selected_slot,
            self.edit_bus.as_deref(),
            &old,
        );
        if ops.is_empty() {
            self.committed = plan::state_for(&target, &self.assignment);
            self.last_committed = Some(new);
            self.status = EditorStatus::Ready;
            return;
        }
        let (tx, rx) = channel();
        let addr = self.host_addr.clone();
        let ops_thread = ops.clone();
        let target_for_reply = target.clone();
        std::thread::spawn(move || {
            let _ = tx.send(run_transaction(&addr, &ops_thread, target_for_reply));
        });
        self.tx_rx = Some(rx);
        self.pending_commit = Some((new, undo));
        self.status = EditorStatus::Busy;
    }

    /// Poll background work; true when something changed for the UI
    pub fn poll(&mut self) -> bool {
        let mut changed = self.poll_state_selection();
        if self.reload_from_disk() {
            changed = true;
        }
        if self.catalogue.poll() {
            changed = true;
        }
        if self.rescan_requested {
            self.rescan_requested = false;
            self.catalogue.start_scan();
            changed = true;
        }
        if let Some((_, t)) = &self.message
            && t.elapsed() >= TOAST_TIME
        {
            self.message = None;
            changed = true;
        }
        changed |= self.drain_worker();
        if let Some(rx) = self.tx_rx.as_ref() {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.tx_rx = None;
                    changed = true;
                    match outcome {
                        TxOutcome::Ok { target } => {
                            self.committed = plan::state_for(&target, &self.assignment);
                            let (new, undo) = self.pending_commit.take().unwrap_or((self.draft(), None));
                            self.last_committed = Some(new);
                            if undo.is_some() {
                                self.undo = undo;
                            }
                            self.status = EditorStatus::Ready;
                            self.last_error = None;
                        }
                        TxOutcome::Failed { done, error } => {
                            eprintln!("Error editor: transaction failed: {error}");
                            self.rollback_applied(&done);
                            self.pending_commit = None;
                            self.queued = None;
                            // The draft goes back to what the host has (the
                            // last committed draft, or the saved state)
                            if let Some(prev) = self.last_committed.clone() {
                                self.boards = prev.boards;
                                self.assignment = prev.assignment;
                                self.edit_bus = prev.edit_bus;
                            } else {
                                self.boards = self.saved_boards.clone();
                                self.assignment = self.saved_assignment.clone();
                                self.edit_bus = None;
                            }
                            self.last_error = Some(error.clone());
                            self.status = EditorStatus::Failed(error.clone());
                            self.toast(format!("Edit failed: {error}"));
                        }
                        TxOutcome::Unavailable(e) => {
                            self.pending_commit = None;
                            self.queued = None;
                            if let Some(prev) = self.last_committed.clone() {
                                self.boards = prev.boards;
                                self.assignment = prev.assignment;
                                self.edit_bus = prev.edit_bus;
                            } else {
                                self.boards = self.saved_boards.clone();
                                self.assignment = self.saved_assignment.clone();
                                self.edit_bus = None;
                            }
                            self.status = EditorStatus::Unavailable(e.clone());
                            self.last_error = Some(e);
                            self.toast("mod-host unavailable");
                        }
                    }
                    if self.tx_rx.is_none()
                        && let Some((new, undo)) = self.queued.take()
                    {
                        self.start_queued(new, undo);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.tx_rx = None;
                    self.status = EditorStatus::Failed("worker stopped".into());
                    changed = true;
                }
            }
        }
        changed
    }

    /// Undo the ops that were applied before a failure (best effort, in the
    /// background on a separate connection)
    fn rollback_applied(&mut self, done: &[plan::Op]) {
        let mut ops: Vec<plan::Op> = Vec::new();
        // Remove instances that were added
        for o in done {
            if let plan::Op::Add { instance, .. } = o {
                ops.push(plan::Op::Remove { instance: *instance });
            }
        }
        // Restore connections (in reverse order)
        for o in done.iter().rev() {
            if let Some(inv) = o.inverse() {
                ops.push(inv);
            }
        }
        if ops.is_empty() {
            return;
        }
        let addr = self.host_addr.clone();
        std::thread::spawn(move || {
            let _ = run_ops(&addr, &ops);
        });
    }

    // ---- Actions (called from the UI) ----

    /// Leave the editor (the overlay's Back).  Discards an unsaved draft and
    /// takes the edit bus off; the audio returns to the switch routing.
    pub fn close(&mut self) {
        self.focus = None;
        let dirty = self.dirty();
        self.edit_bus = None;
        if dirty {
            self.boards = self.saved_boards.clone();
            self.assignment = self.saved_assignment.clone();
        }
        self.transact(None);
    }

    /// Undo the last committed change
    pub fn undo(&mut self) {
        if let Some(prev) = self.undo.take() {
            self.boards = prev.boards;
            self.assignment = prev.assignment;
            self.edit_bus = prev.edit_bus;
            self.transact(None);
        }
    }

    /// Discard the unsaved draft (return to the saved state on the host)
    pub fn discard_draft(&mut self) {
        self.boards = self.saved_boards.clone();
        self.assignment = self.saved_assignment.clone();
        self.edit_bus = None;
        self.undo = None;
        self.transact(None);
    }

    /// Save the draft to disk and regenerate the runtime files
    pub fn save(&mut self) -> Result<(), String> {
        // A board's volume belongs to the board and is set by the main
        // screen's fader (which writes it straight to the board file); the
        // editor does not edit volumes, so keep whatever the file holds now
        // instead of overwriting it with the (possibly stale) draft value.
        let on_disk = pedal_state::load_boards(&self.pedals_dir).unwrap_or_default();
        for b in &mut self.boards {
            if let Some(disk) = on_disk.iter().find(|d| d.name == b.name) {
                b.volume = disk.volume;
            }
        }
        for b in &self.boards {
            pedal_state::save_board(b, &self.pedals_dir).map_err(|e| e.to_string())?;
        }
        if let Ok(existing) = pedal_state::load_boards(&self.pedals_dir) {
            for b in existing {
                if !self.boards.iter().any(|d| d.name == b.name) {
                    pedal_state::delete_board(&b.name, &self.pedals_dir)
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        pedal_state::save_assignment(&self.assignment, &self.pedals_dir)
            .map_err(|e| e.to_string())?;
        pedal_state::write_generated_files(&self.assignment, &self.boards, &self.pedals_dir)
            .map_err(|e| e.to_string())?;
        self.saved_boards = self.boards.clone();
        self.saved_assignment = self.assignment.clone();
        self.toast("Saved");
        Ok(())
    }

    /// Put a board on the edit bus (audition) or take it off with `None`.
    /// Does not change the Live switch assignment, `.state` or the mixer
    /// volumes.
    pub fn audition(&mut self, board: Option<&str>) {
        let next = board.map(str::to_string);
        if self.edit_bus == next {
            return;
        }
        if let Some(name) = &next
            && self.board(name).is_none()
        {
            return;
        }
        self.edit_bus = next;
        self.transact(None);
    }

    /// Open the controls of a plugin and audition its board
    pub fn open_controls(&mut self, board: &str, plugin: usize) {
        self.focus = Some(format!("{board}#{plugin}"));
        if self.edit_bus.as_deref() != Some(board) && self.board(board).is_some() {
            self.edit_bus = Some(board.to_string());
            self.transact(None);
        }
    }

    /// The board and plugin index open in the Controls screen
    pub fn focused(&self) -> Option<(String, usize)> {
        let f = self.focus.as_deref()?;
        let (board, idx) = f.rsplit_once('#')?;
        let idx = idx.parse::<usize>().ok()?;
        Some((board.to_string(), idx))
    }

    /// The foot controller selected a different switch
    pub fn set_selected_slot(&mut self, slot: Option<u8>) {
        if self.selected_slot == slot {
            return;
        }
        self.selected_slot = slot;
        self.transact(None);
    }

    /// Poll `PEDALS/.state` (at most every `STATE_POLL_INTERVAL`) for a change
    /// of the selected switch made by the foot controller: `jack_midi`
    /// rewired the host route when the switch was pressed, so the editor's
    /// bookkeeping (`selected_slot`, the selected route) is updated to match
    /// *without* sending any commands to the host.  Without this the editor
    /// plans against a stale route and structure edits fail (`resp -206`).
    /// Returns true when the selection changed.
    pub fn poll_state_selection(&mut self) -> bool {
        let due = self
            .last_state_check
            .is_none_or(|t| t.elapsed() >= STATE_POLL_INTERVAL);
        if !due || self.tx_rx.is_some() {
            return false;
        }
        self.last_state_check = Some(Instant::now());
        let Some(slot) = pedal_state::load_state(&self.pedals_dir)
            .ok()
            .flatten()
            .and_then(|s| s.selected)
        else {
            return false;
        };
        if self.selected_slot == Some(slot) {
            return false;
        }
        self.adopt_selected_slot(Some(slot));
        true
    }

    /// Adopt a new selected slot as already applied on the host (jack_midi
    /// connected the slot's route when the foot switch was pressed)
    pub fn adopt_selected_slot(&mut self, slot: Option<u8>) {
        self.selected_slot = slot;
        if self.tx_rx.is_some() {
            // An in-flight transaction will settle the state; the next
            // poll sees the slot again
            return;
        }
        let old = self.committed.clone();
        let (target, _) = plan::target_state(
            &self.assignment,
            &self.boards,
            slot,
            self.edit_bus.as_deref(),
            &old,
        );
        self.committed.selected_slot = target.selected_slot;
        self.committed.selected_route = target.selected_route;
    }

    /// Add a plugin URI to the end of a board (defaults from the catalogue)
    pub fn add_plugin(&mut self, board: &str, uri: &str) {
        let defaults = self
            .catalogue
            .catalogue()
            .and_then(|c| c.find(uri))
            .map(|cp| {
                cp.ports
                    .iter()
                    .map(|p| (p.symbol.clone(), p.default))
                    .collect::<std::collections::BTreeMap<_, _>>()
            })
            .unwrap_or_default();
        let Some(b) = self.boards.iter_mut().find(|b| b.name == board) else {
            return;
        };
        b.plugins.push(Plugin {
            uri: uri.to_string(),
            params: defaults,
        });
        self.change();
    }

    /// Remove a plugin from a board
    pub fn remove_plugin(&mut self, board: &str, index: usize) {
        let Some(b) = self.boards.iter_mut().find(|b| b.name == board) else {
            return;
        };
        if index >= b.plugins.len() {
            return;
        }
        b.plugins.remove(index);
        if !b.pipes.is_empty() {
            b.pipes.clear();
        }
        if let Some((fb, fi)) = self.focused()
            && fb == board
            && fi == index
        {
            self.focus = None;
        }
        self.change();
    }

    /// Move a plugin within a board (from → to)
    pub fn reorder_plugin(&mut self, board: &str, from: usize, to: usize) {
        let Some(b) = self.boards.iter_mut().find(|b| b.name == board) else {
            return;
        };
        if from >= b.plugins.len() || to >= b.plugins.len() || from == to {
            return;
        }
        let p = b.plugins.remove(from);
        b.plugins.insert(to, p);
        // Explicit pipes refer to plugin indices: a reorder drops them
        b.pipes.clear();
        self.change();
    }

    /// Set a parameter (raw port units) on a plugin.  When the board is
    /// audible (on the edit bus or the selected switch) the value is sent to
    /// the running instance right away (`param_set`, rate-limited); in every
    /// case it is stored in the draft and written by Save.
    pub fn set_param(&mut self, board: &str, plugin: usize, symbol: &str, value: f32, force: bool) {
        let Some(b) = self.boards.iter_mut().find(|b| b.name == board) else {
            return;
        };
        let Some(p) = b.plugins.get_mut(plugin) else {
            return;
        };
        p.params.insert(symbol.to_string(), value);
        let Some(instance) = self.instance_for(board, plugin) else {
            return;
        };
        let now = Instant::now();
        let last = self.last_param_send.borrow();
        if !force {
            if let Some((n, sym, t)) = last.as_ref()
                && *n == instance
                && sym == symbol
                && now.duration_since(*t) < PARAM_SEND_INTERVAL
            {
                return;
            }
        }
        drop(last);
        self.ensure_worker();
        if let Some(w) = &self.worker {
            let sent = w.send(HostRequest::ParamSet {
                instance,
                symbol: symbol.to_string(),
                value,
            });
            if sent {
                *self.last_param_send.borrow_mut() =
                    Some((instance, symbol.to_string(), now));
            }
        }
    }

    /// Reset a parameter to the plugin's catalogue default
    pub fn reset_param(&mut self, board: &str, plugin: usize, symbol: &str) {
        let default = self
            .boards
            .iter()
            .find(|b| b.name == board)
            .and_then(|b| b.plugins.get(plugin))
            .map(|p| p.uri.clone())
            .and_then(|uri| self.catalogue.catalogue().and_then(|c| c.find(&uri)))
            .and_then(|cp| cp.ports.iter().find(|p| p.symbol == symbol))
            .map(|p| p.default);
        if let Some(v) = default {
            self.set_param(board, plugin, symbol, v, true);
        }
    }

    /// The mod-host instance number of a plugin while its board is loaded
    /// (on the edit bus, or on the selected switch; private edit-bus
    /// instances for unassigned boards)
    pub fn instance_for(&self, board: &str, plugin: usize) -> Option<u16> {
        if let Some(eb) = &self.committed.edit_bus
            && eb.board == board
        {
            if !eb.private_instances.is_empty() {
                return eb.private_instances.get(plugin).copied();
            }
            if let Some(slot) = self
                .assignment
                .slots
                .iter()
                .find(|s| s.board.as_deref() == Some(board))
                .map(|s| s.slot)
            {
                return self.committed.instances.get(&(slot, plugin)).copied();
            }
        }
        None
    }

    /// True when the board is audible right now (on the edit bus or the
    /// selected switch); changes to it are heard immediately
    pub fn board_audible(&self, board: &str) -> bool {
        self.committed.edit_bus.as_ref().is_some_and(|b| b.board == board)
    }

    /// True when the board is on a switch (even if not selected)
    pub fn board_assigned(&self, board: &str) -> bool {
        self.assignment.slots.iter().any(|s| s.board.as_deref() == Some(board))
    }

    /// Assign a board (or none) to a switch slot
    pub fn assign(&mut self, slot: u8, board: Option<&str>) {
        let Some(s) = self.assignment.slots.iter_mut().find(|s| s.slot == slot) else {
            return;
        };
        let new = board.map(str::to_string);
        if s.board == new {
            return;
        }
        s.board = new;
        self.change();
    }

    /// Create a new unassigned board.  Adding the board file happens on Save
    /// (or immediately: the board is kept in the draft; `save` writes it).
    pub fn new_board(&mut self, name: &str) -> String {
        let name = unique_board_name(&self.boards, name);
        self.boards.push(Board::new(&name));
        self.boards
            .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        name
    }

    /// Rename a board (and the switches / edit bus pointing at it)
    pub fn rename_board(&mut self, old: &str, new: &str) {
        let new = new.trim();
        if old == new || new.is_empty() {
            return;
        }
        if self.boards.iter().any(|b| b.name == new) {
            return;
        }
        if let Some(b) = self.boards.iter_mut().find(|b| b.name == old) {
            b.name = new.to_string();
        }
        for s in &mut self.assignment.slots {
            if s.board.as_deref() == Some(old) {
                s.board = Some(new.to_string());
            }
        }
        if self.edit_bus.as_deref() == Some(old) {
            self.edit_bus = Some(new.to_string());
        }
        if let Some((fb, fi)) = self.focused()
            && fb == old
        {
            self.focus = Some(format!("{new}#{fi}"));
        }
        self.boards
            .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        self.change();
    }

    /// Recolour a board
    pub fn recolour_board(&mut self, name: &str, colour: Option<&str>) {
        if let Some(b) = self.boards.iter_mut().find(|b| b.name == name) {
            b.colour = colour.map(str::to_string);
        }
        self.change();
    }

    /// Duplicate a board under a free name (unassigned)
    pub fn duplicate_board(&mut self, source: &str) -> Option<String> {
        let mut copy = self.boards.iter().find(|b| b.name == source)?.clone();
        copy.name = unique_board_name(&self.boards, &copy.name);
        let name = copy.name.clone();
        self.boards.push(copy);
        self.boards
            .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Some(name)
    }

    /// Delete a board; a switch holding it becomes empty and the edit bus is
    /// cleared if it held it
    pub fn delete_board(&mut self, name: &str) {
        self.boards.retain(|b| b.name != name);
        for s in &mut self.assignment.slots {
            if s.board.as_deref() == Some(name) {
                s.board = None;
            }
        }
        if self.edit_bus.as_deref() == Some(name) {
            self.edit_bus = None;
        }
        if self
            .focus
            .as_deref()
            .is_some_and(|f| f.starts_with(&format!("{name}#")))
        {
            self.focus = None;
        }
        self.change();
    }
}

/// The host state the start-up `cfgEffects` (or `lv2-sets write`) set up:
/// all assigned boards' plugins loaded, the selected switch's route
/// connected by `jack_midi` (when `.state.selected` is set).
pub fn initial_host_state(
    assignment: &SwitchAssignment,
    boards: &[Board],
    selected_slot: Option<u8>,
) -> plan::HostState {
    let old = plan::HostState::default();
    let (target, _) = plan::target_state(assignment, boards, selected_slot, None, &old);
    plan::state_for(&target, assignment)
}

/// Make a board name unique by appending a number
pub fn unique_board_name(boards: &[Board], name: &str) -> String {
    let base: String = name.trim().chars().take(20).collect();
    let base = if base.is_empty() { "Board".to_string() } else { base };
    if !boards.iter().any(|b| b.name == base) {
        return base;
    }
    for n in 2..1000 {
        let candidate = format!("{base} {n}");
        if !boards.iter().any(|b| b.name == candidate) {
            return candidate;
        }
    }
    base
}

// ---------------------------------------------------------------------------
// Executor (worker thread)
// ---------------------------------------------------------------------------

fn run_transaction(addr: &str, ops: &[plan::Op], target: plan::TargetState) -> TxOutcome {
    match mod_host::ModHost::open(addr) {
        Ok(mut conn) => match run_ops_on(&mut conn, ops) {
            Ok(()) => TxOutcome::Ok { target },
            Err((done, error)) => TxOutcome::Failed { done, error },
        },
        Err(HostError::Unavailable(e)) => TxOutcome::Unavailable(e),
        Err(e) => TxOutcome::Unavailable(e.to_string()),
    }
}

fn run_ops(addr: &str, ops: &[plan::Op]) -> Result<(), HostError> {
    let mut conn = mod_host::ModHost::open(addr)?;
    for op in ops {
        exec_op(&mut conn, op)?;
    }
    Ok(())
}

fn exec_op(conn: &mut mod_host::ModHost, op: &plan::Op) -> Result<(), HostError> {
    match op {
        plan::Op::Add {
            instance,
            uri,
            params,
        } => {
            conn.add(uri, *instance)?;
            for (symbol, value) in params {
                conn.param_set(*instance, symbol, *value)?;
            }
            Ok(())
        }
        plan::Op::Remove { instance } => conn.remove(*instance),
        plan::Op::Connect { from, to } => conn.connect(from, to),
        plan::Op::Disconnect { from, to } => conn.disconnect(from, to),
    }
}

fn run_ops_on(
    conn: &mut mod_host::ModHost,
    ops: &[plan::Op],
) -> Result<(), (Vec<plan::Op>, String)> {
    let mut done: Vec<plan::Op> = Vec::new();
    for op in ops {
        match exec_op(conn, op) {
            Ok(()) => done.push(op.clone()),
            Err(e) => return Err((done, e.to_string())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn temp_pedals(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qzn3t-editor-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("boards")).unwrap();
        std::fs::write(dir.join("pedal.cfg"), "j LV2 1 pedal_1\nj LV2 2 pedal_2\n").unwrap();
        dir
    }

    fn simple_board(name: &str, uris: &[&str]) -> Board {
        Board {
            version: 1,
            name: name.into(),
            colour: None,
            plugins: uris
                .iter()
                .map(|u| Plugin {
                    uri: u.to_string(),
                    params: Default::default(),
                })
                .collect(),
            pipes: vec![],
            volume: None,
            extras: Default::default(),
        }
    }

    struct FakeHost {
        addr: String,
        log: Arc<Mutex<Vec<String>>>,
    }

    fn fake_host(fail_on: Option<&'static str>) -> FakeHost {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 512];
                loop {
                    let n = match s.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(pos) = buf.iter().position(|b| *b == 0) {
                        let msg = String::from_utf8_lossy(&buf[..pos]).to_string();
                        buf.drain(..=pos);
                        log2.lock().unwrap().push(msg.clone());
                        let reply = if fail_on.is_some_and(|f| msg.starts_with(f)) {
                            "resp -102".to_string()
                        } else if msg.starts_with("add ") {
                            format!("resp {}", msg.split_whitespace().last().unwrap())
                        } else {
                            "resp 0".to_string()
                        };
                        let _ = s.write_all(format!("{reply}\0").as_bytes());
                    }
                }
            }
        });
        FakeHost { addr, log }
    }

    /// Record the initial target as the committed host state (what the
    /// start-up cfgEffects / generator put in mod-host), as the editor does
    /// when it is opened on a running host.
    fn seed_host(_editor: &mut EditorState) {}

    fn wait_idle(editor: &mut EditorState) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            editor.poll();
            if !editor.busy() {
                // give the rollback thread a moment too
                break;
            }
            assert!(Instant::now() < deadline, "editor stuck busy");
            std::thread::sleep(Duration::from_millis(5));
        }
        editor.poll();
    }

    fn setup(dir: &Path, host: &str, boards: &[Board], assigned: &[(u8, &str)]) -> EditorState {
        for b in boards {
            pedal_state::save_board(b, dir).unwrap();
        }
        let slots = pedal_state::pedal_slots_for(dir);
        let mut a = pedal_state::default_assignment(&slots);
        for (slot, name) in assigned {
            if let Some(s) = a.slots.iter_mut().find(|s| s.slot == *slot) {
                s.board = Some(name.to_string());
            }
        }
        pedal_state::save_assignment(&a, dir).unwrap();
        EditorState::load(dir, host)
    }

    #[test]
    fn add_plugin_live_sends_add_connect_and_persists_on_save() {
        let dir = temp_pedals("add");
        let host = fake_host(None);
        let mut ed = setup(&dir, &host.addr, &[simple_board("Base", &["http://x/a"])], &[(1, "Base")]);
        ed.set_selected_slot(Some(1));
        wait_idle(&mut ed);
        host.log.lock().unwrap().clear();
        ed.add_plugin("Base", "http://x/b");
        wait_idle(&mut ed);
        assert_eq!(ed.status, EditorStatus::Ready, "{:?}", ed.status);
        let log = host.log.lock().unwrap().clone();
        assert!(log.contains(&"add http://x/b 2".to_string()), "{log:?}");
        assert!(log.contains(&"connect effect_1:out effect_2:in".to_string()), "{log:?}");
        assert!(log.contains(&"disconnect effect_1:out qzn3t_mixer:input_1".to_string()), "{log:?}");
        assert!(log.contains(&"connect effect_2:out qzn3t_mixer:input_1".to_string()), "{log:?}");
        // Save persists the board and regenerates the files
        ed.save().unwrap();
        let boards = pedal_state::load_boards(&dir).unwrap();
        assert_eq!(boards[0].plugins.len(), 2);
        let init = std::fs::read_to_string(dir.join("Initialise")).unwrap();
        assert!(init.contains("mh add http://x/a 1"), "{init}");
        assert!(init.contains("mh add http://x/b 2"), "{init}");
        let p1 = std::fs::read_to_string(dir.join("pedal_1")).unwrap();
        assert!(p1.contains("system:capture_1 effect_1:in"), "{p1}");
        assert!(p1.contains("effect_2:out system:playback_1"), "{p1}");
        // Undo returns to the single plugin
        host.log.lock().unwrap().clear();
        ed.undo();
        wait_idle(&mut ed);
        let log = host.log.lock().unwrap().clone();
        assert!(log.contains(&"remove 2".to_string()), "{log:?}");
        assert_eq!(ed.boards[0].plugins.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_keeps_the_board_volume_set_by_the_front_end() {
        let dir = temp_pedals("board-volume-save");
        let host = fake_host(None);
        let mut ed = setup(&dir, &host.addr, &[simple_board("Base", &["http://x/a"])], &[(1, "Base")]);
        ed.set_selected_slot(Some(1));
        wait_idle(&mut ed);
        // The main screen's fader stores its value in the board file while
        // the editor is open with its draft (loaded before the change)
        pedal_state::set_board_volume("Base", 0.72, &dir).unwrap();
        // An editor edit + SAVE must not clobber the board's volume
        ed.add_plugin("Base", "http://x/b");
        wait_idle(&mut ed);
        ed.save().unwrap();
        let boards = pedal_state::load_boards(&dir).unwrap();
        assert_eq!(boards[0].plugins.len(), 2);
        assert_eq!(boards[0].volume, Some(0.72));
        assert_eq!(ed.boards[0].volume, Some(0.72));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_edit_of_boards_and_switches_is_picked_up() {
        // The web editor (mod-ui bridge) edits PEDALS/boards + switches.json
        // while the GUI runs: the local editor loaded its state at start-up
        // and must re-read it, or the deleted board stays listed, a new one
        // is missing from ASSIGN..., and the switch still points at the old
        // board.
        let dir = temp_pedals("external");
        let host = fake_host(None);
        let mut ed = setup(
            &dir,
            &host.addr,
            &[simple_board("A", &["http://x/a"]), simple_board("B", &["http://x/b"])],
            &[(1, "A"), (2, "B")],
        );
        ed.set_selected_slot(Some(1));
        wait_idle(&mut ed);
        // Another process unassigns switch 2, deletes B and adds C (the
        // order the web editor's delete does it: switches first)
        let mut asg = pedal_state::load_assignment(&dir).unwrap();
        asg.slots.iter_mut().find(|s| s.slot == 2).unwrap().board = None;
        pedal_state::save_assignment(&asg, &dir).unwrap();
        pedal_state::delete_board("B", &dir).unwrap();
        pedal_state::save_board(&simple_board("C", &["http://x/c"]), &dir).unwrap();
        // Force the throttled check to run now
        ed.last_disk_check = None;
        assert!(ed.poll());
        assert!(ed.boards.iter().any(|b| b.name == "A"));
        assert!(ed.boards.iter().any(|b| b.name == "C"));
        assert!(ed.boards.iter().all(|b| b.name != "B"), "{:?}", ed.boards);
        assert_eq!(ed.assignment.board_for(2), None);
        assert_eq!(ed.assignment.board_for(1), Some("A"));
        assert!(!ed.dirty());
        // A second poll with nothing new is quiet
        ed.last_disk_check = None;
        assert!(!ed.reload_from_disk());
        // An unsaved draft is never clobbered by a disk change
        ed.add_plugin("A", "http://x/d");
        wait_idle(&mut ed);
        assert!(ed.dirty());
        pedal_state::delete_board("C", &dir).unwrap();
        ed.last_disk_check = None;
        assert!(!ed.reload_from_disk());
        assert!(ed.boards.iter().any(|b| b.name == "C"), "draft kept");
        assert_eq!(ed.boards[0].plugins.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_transaction_shows_error_and_rolls_back_draft() {
        let dir = temp_pedals("fail");
        let host = fake_host(Some("add http://x/bad"));
        let mut ed = setup(&dir, &host.addr, &[simple_board("Base", &["http://x/a"])], &[(1, "Base")]);
        ed.set_selected_slot(Some(1));
        wait_idle(&mut ed);
        ed.add_plugin("Base", "http://x/bad");
        wait_idle(&mut ed);
        match &ed.status {
            EditorStatus::Failed(msg) => assert!(msg.contains("instantiate"), "{msg}"),
            other => panic!("expected failure, got {other:?}"),
        }
        assert!(ed.toast_text().unwrap_or("").contains("failed"), "{:?}", ed.toast_text());
        // The draft is back to the committed one-plugin board
        assert_eq!(ed.boards[0].plugins.len(), 1);
        // Saved state untouched on disk
        let boards = pedal_state::load_boards(&dir).unwrap();
        assert_eq!(boards[0].plugins.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audition_uses_the_edit_bus_and_releases_unassigned_board() {
        let dir = temp_pedals("audition");
        let host = fake_host(None);
        let mut ed = setup(
            &dir,
            &host.addr,
            &[simple_board("A", &["http://x/a"]), simple_board("Solo", &["http://x/solo"])],
            &[(1, "A")],
        );
        ed.set_selected_slot(Some(1));
        wait_idle(&mut ed);
        host.log.lock().unwrap().clear();
        ed.audition(Some("Solo"));
        wait_idle(&mut ed);
        wait_idle(&mut ed);
        assert_eq!(ed.status, EditorStatus::Ready, "{:?}", ed.status);
        let log = host.log.lock().unwrap().clone();
        let solo_inst = ed
            .committed
            .edit_bus
            .as_ref()
            .unwrap()
            .private_instances
            .first()
            .copied()
            .expect("private instance for the unassigned board");
        assert!(solo_inst > 1, "{solo_inst}");
        assert!(log.contains(&format!("add http://x/solo {solo_inst}")), "{log:?}");
        assert!(log.contains(&format!("connect system:capture_1 effect_{solo_inst}:in")), "{log:?}");
        assert!(log.contains(&format!("connect effect_{solo_inst}:out qzn3t_mixer:input_9")), "{log:?}");
        // Not the same as the selected switch's route: switch 1 is untouched
        assert!(!log.iter().any(|m| m.contains("qzn3t_mixer:input_1")), "{log:?}");
        // Parameter changes on the auditioned board go straight to its instance
        ed.set_param("Solo", 0, "GAIN", 2.5, true);
        std::thread::sleep(Duration::from_millis(50));
        {
            let log = host.log.lock().unwrap().clone();
            assert!(log.contains(&format!("param_set {solo_inst} GAIN 2.5")), "{log:?}");
        }
        // Leave the bus: Solo is released, A stays
        host.log.lock().unwrap().clear();
        ed.audition(None);
        wait_idle(&mut ed);
        let log = host.log.lock().unwrap().clone();
        assert!(log.contains(&format!("remove {solo_inst}")), "{log:?}");
        assert!(!log.contains(&"remove 1".to_string()), "{log:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn foot_switch_selection_change_is_adopted_without_host_ops() {
        let dir = temp_pedals("statewatch");
        let host = fake_host(None);
        let mut ed = setup(
            &dir,
            &host.addr,
            &[simple_board("A", &["http://x/a"]), simple_board("B", &["http://x/b"])],
            &[(1, "A"), (2, "B")],
        );
        ed.set_selected_slot(Some(1));
        wait_idle(&mut ed);
        let route1 = ed.committed.selected_route.clone();
        assert!(route1.iter().any(|(_, to)| to == "qzn3t_mixer:input_1"), "{route1:?}");
        // The foot controller presses switch 2: jack_midi writes .state and
        // rewires the host itself
        pedal_state::write_state(
            &pedal_state::PedalState {
                selected: Some(2),
                choices: vec![(1, 0.5), (2, 0.5)],
            },
            &dir,
        )
        .unwrap();
        host.log.lock().unwrap().clear();
        // Let the poll interval pass
        std::thread::sleep(STATE_POLL_INTERVAL + Duration::from_millis(30));
        assert!(ed.poll());
        assert_eq!(ed.selected_slot, Some(2));
        assert!(
            ed.committed.selected_route.iter().any(|(_, to)| to == "qzn3t_mixer:input_2"),
            "{:?}",
            ed.committed.selected_route
        );
        assert!(host.log.lock().unwrap().is_empty(), "no host ops for a foot-switch change");
        // A structure edit now plans against the new selected slot: assigning
        // A to switch 2 rewires the slot-2 route (not slot 1)
        host.log.lock().unwrap().clear();
        ed.assign(2, Some("A"));
        wait_idle(&mut ed);
        let log = host.log.lock().unwrap().clone();
        assert!(log.iter().any(|m| m.ends_with("qzn3t_mixer:input_2")), "{log:?}");
        assert!(!log.iter().any(|m| m.ends_with("qzn3t_mixer:input_1")), "{log:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_unavailable_is_reported_not_fatal() {
        let dir = temp_pedals("down");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let mut ed = setup(&dir, &addr, &[simple_board("A", &[])], &[(1, "A")]);
        ed.set_selected_slot(Some(1));
        ed.add_plugin("A", "http://x/a");
        wait_idle(&mut ed);
        assert!(matches!(ed.status, EditorStatus::Unavailable(_)), "{:?}", ed.status);
        assert_eq!(ed.toast_text(), Some("mod-host unavailable"));
        // The saved board on disk is untouched
        assert_eq!(pedal_state::load_boards(&dir).unwrap()[0].plugins.len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn assign_and_delete_and_undo_round_trip() {
        let dir = temp_pedals("assign");
        let host = fake_host(None);
        let mut ed = setup(
            &dir,
            &host.addr,
            &[simple_board("A", &["http://x/a"]), simple_board("B", &["http://x/b"])],
            &[(1, "A")],
        );
        ed.set_selected_slot(Some(1));
        wait_idle(&mut ed);
        host.log.lock().unwrap().clear();
        // Assign B to switch 2 (not selected): instantiated but not routed
        ed.assign(2, Some("B"));
        wait_idle(&mut ed);
        let log = host.log.lock().unwrap().clone();
        assert!(log.contains(&"add http://x/b 9".to_string()), "slot 2 base is 9: {log:?}");
        assert!(!log.iter().any(|m| m.contains("qzn3t_mixer:input_2")), "{log:?}");
        // Swapping: assign A to switch 2 (currently selected switch 1 keeps A)
        host.log.lock().unwrap().clear();
        ed.assign(1, Some("B"));
        wait_idle(&mut ed);
        let log = host.log.lock().unwrap().clone();
        // switch 1 is selected: its route is rewired to B's instance (1..=8 base)
        assert!(log.iter().any(|m| m.starts_with("connect effect_") && m.ends_with("qzn3t_mixer:input_1")), "{log:?}");
        // Delete B: switches holding it become empty (switch 1 is selected)
        host.log.lock().unwrap().clear();
        ed.delete_board("B");
        wait_idle(&mut ed);
        let log = host.log.lock().unwrap().clone();
        assert!(log.iter().any(|m| m.starts_with("disconnect effect_") && m.ends_with("qzn3t_mixer:input_1")), "{log:?}");
        assert!(ed.assignment.slots.iter().all(|s| s.board.is_none()));
        assert!(ed.boards.iter().all(|b| b.name != "B"));
        // Undo brings B back
        ed.undo();
        wait_idle(&mut ed);
        assert!(ed.boards.iter().any(|b| b.name == "B"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
