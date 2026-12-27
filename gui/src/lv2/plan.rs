//! Pure planning of live edits: old state → new state becomes a list of
//! `mod-host` operations.
//!
//! This module has no I/O and no host access so the planner is unit-tested
//! directly with cases for 2, 4 and 8 switches.
//!
//! ## What a "running state" is
//!
//! - `instances`: the `mod-host` instance numbers currently loaded for every
//!   `(slot, plugin index)` of every switch that holds a board.  Unassigned
//!   boards that are being auditioned on the **edit bus** get private
//!   instances keyed `(EDIT_BUS_KEY, index)`.
//! - Each switch slot `N` has an *activation route*: `system:capture_1 →
//!   effect_<first>:in` and `effect_<last>:out → qzn3t_mixer:input_<N>`.
//!   `jack_midi` connects/disconnects these when the foot switch is pressed,
//!   which is exactly the `pedal_<N>` activation file the generator writes
//!   (`... system:playback_1` is rewritten to `qzn3t_mixer:input_<N>` by
//!   `jack_midi`).  The planner only rewires the route of the *selected*
//!   switch (the one that is audible now); other switches pick up their new
//!   route on the next foot-switch press.
//! - The **edit bus** (audition route) is `system:capture_1 → effect_<first>:in`
//!   and `effect_<last>:out → qzn3t_mixer:input_<EDIT_BUS_CHANNEL>`.  It is a
//!   reserved mixer input channel (512) the editor uses to play any board
//!   end-to-end — assigned or not — while editing it.  If the auditioned
//!   board is already on a switch, its instances are shared (nothing is
//!   added); if it is unassigned, it is instantiated while on the bus and
//!   removed when it leaves the bus again.
//!
//! The planner never removes or rewires the selected switch's route before
//! the replacement is in place: adds come first, then new pipes, then the
//! route swap, then removals.

use pedal_state::{Board, Pipe, Plugin, SwitchAssignment};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The reserved mixer input channel used for the edit bus (audition).
/// Normal switch slots are 1..=255 (MIDI program change numbers); the mixer
/// is started with extra input channels so this one exists (`examples/qzn3t`).
pub const EDIT_BUS_CHANNEL: u16 = 9;

/// Instance-map key for the edit bus's private (unassigned) instances
pub const EDIT_BUS_KEY: u8 = u8::MAX;

/// Host instance numbers keyed by `(slot, plugin index)`
pub type Instances = BTreeMap<(u8, usize), u16>;

/// One `mod-host` operation
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// `add <uri> <instance>` followed by a `param_set` per parameter
    Add {
        instance: u16,
        uri: String,
        params: BTreeMap<String, f32>,
    },
    /// `remove <instance>`
    Remove { instance: u16 },
    Connect { from: String, to: String },
    Disconnect { from: String, to: String },
}

impl Op {
    /// The inverse of an operation (for rollback), if it has one
    pub fn inverse(&self) -> Option<Op> {
        match self {
            Op::Add { .. } | Op::Remove { .. } => None,
            Op::Connect { from, to } => Some(Op::Disconnect {
                from: from.clone(),
                to: to.clone(),
            }),
            Op::Disconnect { from, to } => Some(Op::Connect {
                from: from.clone(),
                to: to.clone(),
            }),
        }
    }
}

/// A host-side route (a list of Jack connections)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Route {
    pub links: Vec<(String, String)>,
}

impl Route {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push(&mut self, from: impl Into<String>, to: impl Into<String>) {
        let link = (from.into(), to.into());
        if !self.links.contains(&link) {
            self.links.push(link);
        }
    }
}

/// Snapshot of the assignment's board names as `OldSlot`s for a HostState
pub fn slot_snapshot(assignment: &SwitchAssignment) -> Vec<OldSlot> {
    assignment
        .slots
        .iter()
        .map(|s| OldSlot {
            slot: s.slot,
            board: s.board.clone(),
        })
        .collect()
}

/// A HostState for a target with the given assignment snapshot
pub fn state_for(target: &TargetState, assignment: &SwitchAssignment) -> HostState {
    HostState {
        instances: target.instances.clone(),
        internal_links: target.internal_links.clone(),
        selected_slot: target.selected_slot,
        selected_route: target.selected_route.clone(),
        edit_bus: target.edit_bus.clone(),
        slots: slot_snapshot(assignment),
    }
}

/// The mixer input for a switch slot
pub fn slot_dst(slot: u8) -> String {
    format!("qzn3t_mixer:input_{slot}")
}

/// The mixer input for the edit bus
pub fn edit_bus_dst() -> String {
    format!("qzn3t_mixer:input_{EDIT_BUS_CHANNEL}")
}

/// The activation route for a chain feeding `dst` (empty chain → no links)
pub fn chain_route(instances: &[u16], dst: &str) -> Route {
    let mut r = Route::new();
    if let (Some(first), Some(last)) = (instances.first(), instances.last()) {
        r.push("system:capture_1", format!("effect_{first}:in"));
        r.push(format!("effect_{last}:out"), dst);
    }
    r
}

/// The endpoints of a board's pipes resolved to `effect_<n>:<port>`
/// (plugin endpoints), `system:<capture_N/playback_N>` or `qzn3t_mixer:...`.
fn resolve_endpoint(end: &str, instances: &[u16]) -> String {
    if let Some((idx, port)) = end.split_once('/')
        && let Ok(idx) = idx.parse::<usize>()
        && let Some(n) = instances.get(idx)
    {
        return format!("effect_{n}:{port}");
    }
    if end.starts_with("qzn3t_mixer:") {
        return end.to_string();
    }
    if end.starts_with("system:") {
        return end.to_string();
    }
    if end.starts_with("capture_") || end.starts_with("playback_") {
        return format!("system:{end}");
    }
    end.to_string()
}

/// The internal connections of a board with its instance numbers.  A simple
/// chain (no `pipes`) is implicit out→in between consecutive plugins; explicit
/// `pipes` are used as given (links touching a system/mixer endpoint are
/// activation links, not internal).
pub fn internal_links(board: &Board, instances: &[u16]) -> Vec<(String, String)> {
    if instances.len() != board.plugins.len() {
        return Vec::new();
    }
    let mut out: Vec<(String, String)> = Vec::new();
    if board.pipes.is_empty() {
        for i in 0..instances.len().saturating_sub(1) {
            out.push((
                format!("effect_{}:out", instances[i]),
                format!("effect_{}:in", instances[i + 1]),
            ));
        }
    } else {
        for Pipe(t, h) in &board.pipes {
            let t = resolve_endpoint(t, instances);
            let h = resolve_endpoint(h, instances);
            if t.starts_with("system:") || h.starts_with("system:") || h.starts_with("qzn3t_mixer:") || t.starts_with("qzn3t_mixer:") {
                continue;
            }
            out.push((t, h));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The activation links of a board for a given destination mixer input:
/// the default capture→first/last→dst, or the explicit system/mixer pipes of
/// the board (resolved).  When the board has explicit pipes, a missing input
/// or output is filled in so the chain is always fed and drained.
pub fn activation_links(board: &Board, instances: &[u16], dst: &str) -> Vec<(String, String)> {
    let mut links: Vec<(String, String)> = Vec::new();
    if instances.len() != board.plugins.len() || instances.is_empty() {
        return links;
    }
    let first = instances[0];
    let last = instances[instances.len() - 1];
    if board.pipes.is_empty() {
        links.push(("system:capture_1".into(), format!("effect_{first}:in")));
        links.push((format!("effect_{last}:out"), dst.to_string()));
        return links;
    }
    for Pipe(t, h) in &board.pipes {
        let t = resolve_endpoint(t, instances);
        let h = resolve_endpoint(h, instances);
        let t_sys = t.starts_with("system:");
        let h_sys = h.starts_with("system:") || h.starts_with("qzn3t_mixer:");
        if t_sys || h_sys {
            // playback_N goes to the slot/bus destination
            if h.starts_with("system:playback_") {
                links.push((t, dst.to_string()));
            } else {
                links.push((t, h));
            }
        }
    }
    if !links.iter().any(|(a, _)| a.starts_with("system:capture_")) {
        links.push(("system:capture_1".into(), format!("effect_{first}:in")));
    }
    if !links.iter().any(|(_, b)| b == dst) {
        links.push((format!("effect_{last}:out"), dst.to_string()));
    }
    links.sort();
    links.dedup();
    links
}

/// What the host currently has loaded and connected (before a plan)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostState {
    /// Loaded instances (see the module docs)
    pub instances: Instances,
    /// Internal chain links currently connected
    pub internal_links: BTreeSet<(String, String)>,
    /// The slot whose activation route (capture → chain → mixer) is currently
    /// connected because `jack_midi` selected it (or the editor wired it)
    pub selected_slot: Option<u8>,
    /// The links of that selected slot's route
    pub selected_route: Vec<(String, String)>,
    /// The board on the edit bus (audition): (board name, private instances
    /// loaded for it, its route links)
    pub edit_bus: Option<EditBus>,
    /// What each switch held when `instances` was recorded (for plugin reuse
    /// detection); `None` = unknown/empty
    #[allow(dead_code)]
    pub slots: Vec<OldSlot>,
}

/// A switch slot's board at the time of a host state
#[derive(Debug, Clone, PartialEq)]
pub struct OldSlot {
    pub slot: u8,
    pub board: Option<String>,
}

/// The edit bus's current state
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EditBus {
    pub board: String,
    /// Instances loaded privately for an unassigned board (empty when the
    /// board is already on a switch and shares its instances)
    pub private_instances: Vec<u16>,
    /// The edit bus's route links
    pub route: Vec<(String, String)>,
}

/// The desired state after a plan
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TargetState {
    pub instances: Instances,
    pub internal_links: BTreeSet<(String, String)>,
    pub selected_slot: Option<u8>,
    pub selected_route: Vec<(String, String)>,
    pub edit_bus: Option<EditBus>,
}

/// Target state and plan from the stored assignment/boards plus the current
/// selected switch and the board to put on the edit bus.
///
/// Instance allocation:
/// - assigned switches get `pedal_state::allocate_with`'s numbers (slot order,
///   chain length — the historical slot-based scheme);
/// - an unassigned board put on the edit bus gets private instances starting
///   above every other number in use (reused while the same board stays on
///   the bus; released when it leaves);
/// - an assigned board put on the edit bus shares its switch's instances
///   (nothing is added).
pub fn target_state(
    assignment: &SwitchAssignment,
    boards: &[Board],
    selected_slot: Option<u8>,
    edit_bus_board: Option<&str>,
    old: &HostState,
) -> (TargetState, Vec<Op>) {
    let by_name: HashMap<&str, &Board> = boards.iter().map(|b| (b.name.as_str(), b)).collect();
    // Instance allocation.
    //
    // A plugin that is unchanged from the old host state (same slot, same
    // position, same URI and parameters) keeps its old instance number, so
    // an edit does not reload untouched plugins.  A new or changed plugin
    // gets the lowest free number: numbers held by an old instance that this
    // transaction removes are NOT free yet, because the plan adds before it
    // removes; it gets a fresh number above the highest old instance
    // instead.
    let old_numbers: BTreeSet<u16> = old.instances.values().copied().collect();
    let mut next_free: u16 = old_numbers
        .iter()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1);
    let mut instances: BTreeMap<(u8, usize), u16> = BTreeMap::new();
    let mut used: BTreeSet<u16> = BTreeSet::new();
    // What the old assignment had at each (slot, index), for reuse detection:
    // (uri, params, old instance number)
    let mut prev: BTreeMap<(u8, usize), (String, BTreeMap<String, f32>, u16)> = BTreeMap::new();
    for s in &old.slots {
        let Some(board) = s.board.as_deref().and_then(|n| by_name.get(n)) else {
            continue;
        };
        for (i, p) in board.plugins.iter().enumerate() {
            if let Some(n) = old.instances.get(&(s.slot, i)) {
                prev.insert((s.slot, i), (p.uri.clone(), p.params.clone(), *n));
            }
        }
    }
    // Slots in order, chain order.  An unchanged plugin keeps its number.
    // A changed/new plugin takes its slot's historical number (slot N's
    // position i → (N-1)*SLOT_STRIDE + 1 + i) when that number is free (no
    // old instance holds it, and it is not already used); otherwise it gets a
    // fresh number above every old instance.
    let mut pending_fresh: Vec<(u8, usize)> = Vec::new();
    for s in &assignment.slots {
        let Some(board) = s.board.as_deref().and_then(|n| by_name.get(n)) else {
            continue;
        };
        let base = (s.slot as u16 - 1).saturating_mul(pedal_state::SLOT_STRIDE) + 1;
        for (i, p) in board.plugins.iter().enumerate() {
            let key = (s.slot, i);
            if let Some((uri, params, n)) = prev.get(&key)
                && uri == &p.uri
                && params == &p.params
                && !used.contains(n)
            {
                used.insert(*n);
                instances.insert(key, *n);
                continue;
            }
            let want = base.saturating_add(i as u16);
            if !used.contains(&want) && !old_numbers.contains(&want) {
                used.insert(want);
                instances.insert(key, want);
                continue;
            }
            pending_fresh.push(key);
        }
    }
    // Any other old instance number not reused stays reserved until removed
    let reused_old: BTreeSet<u16> = instances.values().copied().collect();
    // Free numbers between 1 and old max that no old instance holds
    let mut free_below: Vec<u16> = (1..next_free)
        .filter(|n| !old_numbers.contains(n))
        .collect();
    free_below.sort_unstable();
    for key in pending_fresh {
        let n = if let Some(free) = free_below.first().copied() {
            free_below.remove(0);
            free
        } else {
            let n = next_free;
            next_free = next_free.saturating_add(1);
            n
        };
        used.insert(n);
        instances.insert(key, n);
    }
    let _ = reused_old;
    // Fresh numbers for the edit bus must be above every assigned number now
    if let Some(max_assigned) = instances.values().copied().max() {
        next_free = next_free.max(max_assigned.saturating_add(1));
    }
    // Private edit-bus instances of an unassigned board: reuse when the same
    // board stays on the bus and its chain length is unchanged
    let mut bus_private: Vec<u16> = Vec::new();
    if let Some(bus_name) = edit_bus_board
        && let Some(board) = by_name.get(bus_name)
        && !assignment.slots.iter().any(|s| s.board.as_deref() == Some(bus_name))
    {
        let reuse = old
            .edit_bus
            .as_ref()
            .filter(|b| b.board == bus_name && b.private_instances.len() == board.plugins.len())
            .map(|b| b.private_instances.clone());
        if let Some(chain) = reuse {
            for (i, n) in chain.iter().enumerate() {
                instances.insert((EDIT_BUS_KEY, i), *n);
            }
            bus_private = chain;
        } else {
            for i in 0..board.plugins.len() {
                let n = next_free;
                next_free = next_free.saturating_add(1);
                instances.insert((EDIT_BUS_KEY, i), n);
                bus_private.push(n);
            }
        }
    }
    // Internal links for all assigned boards (in slot order) and the bus's
    // private board
    let mut internal: BTreeSet<(String, String)> = BTreeSet::new();
    for s in &assignment.slots {
        let Some(board) = s.board.as_deref().and_then(|n| by_name.get(n)) else {
            continue;
        };
        let chain: Vec<u16> = (0..board.plugins.len())
            .filter_map(|i| instances.get(&(s.slot, i)).copied())
            .collect();
        for l in internal_links(board, &chain) {
            internal.insert(l);
        }
    }
    if let Some(bus_name) = edit_bus_board
        && let Some(board) = by_name.get(bus_name)
        && !bus_private.is_empty()
    {
        for l in internal_links(board, &bus_private) {
            internal.insert(l);
        }
    }
    // Selected switch's route
    let selected_route = match selected_slot {
        Some(slot) => match assignment.board_for(slot).and_then(|n| by_name.get(n)) {
            Some(board) => {
                let chain: Vec<u16> = (0..board.plugins.len())
                    .filter_map(|i| instances.get(&(slot, i)).copied())
                    .collect();
                activation_links(board, &chain, &slot_dst(slot))
            }
            None => Vec::new(),
        },
        None => Vec::new(),
    };
    // Edit-bus route
    let edit_bus = match edit_bus_board.and_then(|n| by_name.get(n).map(|b| (n, *b))) {
        Some((name, board)) => {
            let chain: Vec<u16> = if bus_private.is_empty() {
                // shares the instances of the switch it is assigned to
                let slot = assignment
                    .slots
                    .iter()
                    .find(|s| s.board.as_deref() == Some(name))
                    .map(|s| s.slot);
                slot.map(|slot| {
                    (0..board.plugins.len())
                        .filter_map(|i| instances.get(&(slot, i)).copied())
                        .collect()
                })
                .unwrap_or_default()
            } else {
                bus_private.clone()
            };
            Some(EditBus {
                board: name.to_string(),
                private_instances: bus_private.clone(),
                route: activation_links(board, &chain, &edit_bus_dst()),
            })
        }
        None => None,
    };
    let target = TargetState {
        instances,
        internal_links: internal,
        selected_slot,
        selected_route,
        edit_bus,
    };
    let ops = plan_ops(old, &target, boards, assignment);
    (target, ops)
}

/// The (uri, params) of the old instance at `(slot, index)`
fn old_instances_plugin<'a>(
    old: &HostState,
    boards: &'a [Board],
    assignment: &SwitchAssignment,
    slot: u8,
    index: usize,
) -> Option<(&'a str, &'a BTreeMap<String, f32>)> {
    let _ = old;
    let name = assignment.board_for(slot)?;
    let board = boards.iter().find(|b| b.name == name)?;
    let p = board.plugins.get(index)?;
    Some((p.uri.as_str(), &p.params))
}

/// The plugin behind an instance-map key
fn plugin_for<'a>(
    key: (u8, usize),
    boards: &'a [Board],
    assignment: &SwitchAssignment,
    bus_board: Option<&str>,
) -> Option<&'a Plugin> {
    if key.0 == EDIT_BUS_KEY {
        let name = bus_board?;
        let board = boards.iter().find(|b| b.name == name)?;
        return board.plugins.get(key.1);
    }
    let name = assignment.board_for(key.0)?;
    let board = boards.iter().find(|b| b.name == name)?;
    board.plugins.get(key.1)
}

/// The pure planner: old host state → target, as ordered operations.
///
/// 1. **Adds** new/replaced instances (with their parameters) — silent until
///    connected.
/// 2. **Connect** new internal links.
/// 3. **Rewire** the selected switch's route and the edit bus if their
///    chains changed (disconnect old links not in the new route, connect new).
/// 4. **Remove** links and instances that are no longer wanted.
///
/// A link held by both the selected route and the edit bus is never
/// disconnected while either still needs it.  The caller fades the master
/// volume around ops 3–4 and rolls back on failure.
pub fn plan_ops(
    old: &HostState,
    new: &TargetState,
    boards: &[Board],
    assignment: &SwitchAssignment,
) -> Vec<Op> {
    let mut ops: Vec<Op> = Vec::new();
    let bus_board = new.edit_bus.as_ref().map(|b| b.board.as_str());

    // 1. Adds: keys whose instance is new or replaced
    let mut to_add: Vec<(u16, &Plugin)> = Vec::new();
    for (key, instance) in &new.instances {
        if old.instances.get(key) == Some(instance) {
            continue;
        }
        if let Some(plugin) = plugin_for(*key, boards, assignment, bus_board) {
            to_add.push((*instance, plugin));
        }
    }
    to_add.sort_by_key(|(n, _)| *n);
    for (instance, plugin) in to_add {
        ops.push(Op::Add {
            instance,
            uri: plugin.uri.clone(),
            params: plugin.params.clone(),
        });
    }

    // 2. New internal links
    for link in &new.internal_links {
        if !old.internal_links.contains(link) {
            ops.push(Op::Connect {
                from: link.0.clone(),
                to: link.1.clone(),
            });
        }
    }

    // 3. Route rewiring.  Compute the union of "links kept" so a shared link
    //    is not disconnected and reconnected needlessly.
    let mut old_links: Vec<(String, String)> = Vec::new();
    old_links.extend(old.selected_route.iter().cloned());
    if let Some(b) = &old.edit_bus {
        old_links.extend(b.route.iter().cloned());
    }
    let mut new_links: Vec<(String, String)> = Vec::new();
    new_links.extend(new.selected_route.iter().cloned());
    if let Some(b) = &new.edit_bus {
        new_links.extend(b.route.iter().cloned());
    }
    // Disconnect obsolete route links first (they are only feeding a chain
    // whose replacement is already added and connected by step 1–2)...
    // but never disconnect a link still needed by a *new* route.
    let mut seen = BTreeSet::new();
    for (a, b) in &old_links {
        if new_links.contains(&(a.clone(), b.clone())) {
            continue;
        }
        if seen.insert((a.clone(), b.clone())) {
            ops.push(Op::Disconnect { from: a.clone(), to: b.clone() });
        }
    }
    // ...then connect the new ones
    let mut seen = BTreeSet::new();
    for (a, b) in &new_links {
        if old_links.contains(&(a.clone(), b.clone())) {
            continue;
        }
        if seen.insert((a.clone(), b.clone())) {
            ops.push(Op::Connect { from: a.clone(), to: b.clone() });
        }
    }

    // 4. Removals: links that are gone, then instances that are gone
    for link in &old.internal_links {
        if !new.internal_links.contains(link) {
            ops.push(Op::Disconnect {
                from: link.0.clone(),
                to: link.1.clone(),
            });
        }
    }
    let mut to_remove: Vec<u16> = Vec::new();
    for (key, instance) in &old.instances {
        if new.instances.get(key) != Some(instance) {
            to_remove.push(*instance);
        }
    }
    to_remove.sort_unstable();
    for instance in to_remove {
        ops.push(Op::Remove { instance });
    }
    ops
}

/// True when every instance number in `instances` is unique
pub fn instances_unique(instances: &Instances) -> bool {
    let mut set = BTreeSet::new();
    instances.values().all(|n| set.insert(*n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pedal_state::{Plugin, SwitchAssignment, SwitchSlot};

    fn plugin(uri: &str) -> Plugin {
        Plugin {
            uri: uri.into(),
            params: BTreeMap::new(),
        }
    }
    fn board(name: &str, plugins: Vec<Plugin>) -> Board {
        Board {
            version: 1,
            name: name.into(),
            colour: None,
            plugins,
            pipes: Vec::new(),
            volume: None,
            extras: Default::default(),
        }
    }
    fn assignment(n: usize, assigned: &[(u8, Option<&str>)]) -> SwitchAssignment {
        let mut slots: Vec<SwitchSlot> = (1..=n as u8)
            .map(|slot| SwitchSlot { slot, board: None })
            .collect();
        for (slot, name) in assigned {
            slots[*slot as usize - 1].board = name.map(str::to_string);
        }
        SwitchAssignment { version: 1, slots }
    }

    /// Run a target from scratch and return the host state after it
    fn apply(a: &SwitchAssignment, target: &TargetState) -> HostState {
        state_for(target, a)
    }

    #[test]
    fn no_change_plans_nothing() {
        let boards = vec![
            board("A", vec![plugin("http://x/a")]),
            board("C", vec![plugin("http://x/c"), plugin("http://x/c2")]),
        ];
        for n in [2usize, 4, 8] {
            let a = assignment(n, &[(1, Some("A")), (2, Some("C"))]);
            let (t, _) = target_state(&a, &boards, Some(1), None, &HostState::default());
            assert!(instances_unique(&t.instances), "n={n}");
            let old = apply(&a, &t);
            let ops = plan_ops(&old, &t, &boards, &a);
            assert!(ops.is_empty(), "n={n}: unchanged state plans {ops:?}");
        }
    }

    #[test]
    fn add_a_plugin_to_the_selected_switch_board() {
        let boards = vec![
            board("A", vec![plugin("http://x/a")]),
            board("A2", vec![plugin("http://x/a"), plugin("http://x/delay")]),
        ];
        let a_old = assignment(4, &[(1, Some("A")), (2, Some("A"))]);
        let (t_old, _) = target_state(&a_old, &boards, Some(1), None, &HostState::default());
        let old = apply(&a_old, &t_old);
        let a_new = assignment(4, &[(1, Some("A2")), (2, Some("A"))]);
        let (_t_new, ops) = target_state(&a_new, &boards, Some(1), None, &old);
        // The new plugin gets a fresh instance number above the old ones (2
        // is the old number of slot 2's plugin? no: 2 is free here)
        let add_instance = match &ops[0] {
            Op::Add { instance, uri, .. } if uri == "http://x/delay" => *instance,
            other => panic!("expected the add first, got {other:?} ({ops:?})"),
        };
        assert!(add_instance >= 2, "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: "effect_1:out".into(), to: format!("effect_{add_instance}:in") }), "{ops:?}");
        // The selected switch's output moves from effect_1 to the new plugin
        assert!(ops.contains(&Op::Disconnect { from: "effect_1:out".into(), to: "qzn3t_mixer:input_1".into() }), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: format!("effect_{add_instance}:out"), to: "qzn3t_mixer:input_1".into() }), "{ops:?}");
        assert!(!ops.iter().any(|o| matches!(o, Op::Remove { .. })), "nothing removed: {ops:?}");
        // The add comes before the route swap (so the new tail exists first)
        let add_pos = ops.iter().position(|o| matches!(o, Op::Add { instance, .. } if *instance == add_instance)).unwrap();
        let conn_pos = ops.iter().position(|o| matches!(o, Op::Connect { to, .. } if to == "qzn3t_mixer:input_1")).unwrap();
        assert!(add_pos < conn_pos, "{ops:?}");
    }

    #[test]
    fn remove_a_plugin_and_reorder_a_chain() {
        let boards = vec![
            board("Chain", vec![plugin("http://x/a"), plugin("http://x/b"), plugin("http://x/c")]),
            board("Reordered", vec![plugin("http://x/c"), plugin("http://x/b"), plugin("http://x/a")]),
            board("Short", vec![plugin("http://x/a"), plugin("http://x/c")]),
        ];
        let a_old = assignment(2, &[(1, Some("Chain"))]);
        let (t_old, _) = target_state(&a_old, &boards, Some(1), None, &HostState::default());
        let old = apply(&a_old, &t_old);

        // Remove the middle plugin: a keeps instance 1; c moves from
        // position 2 to position 1 → its number changes from 3 to a fresh
        // one, so the old instance 3 is removed after the new one is wired.
        let a_short = assignment(2, &[(1, Some("Short"))]);
        let (t_short, ops) = target_state(&a_short, &boards, Some(1), None, &old);
        let new_c = t_short.instances[&(1, 1)];
        assert_ne!(new_c, 3, "position 1 of slot 1 was held by old instance 2/3: {ops:?}");
        assert!(ops.contains(&Op::Add { instance: new_c, uri: "http://x/c".into(), params: BTreeMap::new() }), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: "effect_1:out".into(), to: format!("effect_{new_c}:in") }), "{ops:?}");
        assert!(ops.contains(&Op::Disconnect { from: "effect_3:out".into(), to: "qzn3t_mixer:input_1".into() }), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: format!("effect_{new_c}:out"), to: "qzn3t_mixer:input_1".into() }), "{ops:?}");
        assert!(ops.contains(&Op::Remove { instance: 2 }));
        assert!(ops.contains(&Op::Remove { instance: 3 }));
        assert!(instances_unique(&t_short.instances));
        let last_add = ops.iter().rposition(|o| matches!(o, Op::Add { .. })).unwrap();
        let first_remove = ops.iter().position(|o| matches!(o, Op::Remove { .. })).unwrap();
        assert!(last_add < first_remove, "adds before removes: {ops:?}");

        // Reorder: the URIs at instances 1 and 3 change, so those are removed
        // and re-added at the same numbers; the middle plugin stays.
        let a_re = assignment(2, &[(1, Some("Reordered"))]);
        let (t_re, ops) = target_state(&a_re, &boards, Some(1), None, &old);
        // The middle plugin (b → instance 2) is kept; the others are removed
        // and re-added at fresh numbers
        assert!(!ops.iter().any(|o| matches!(o, Op::Remove { instance: 2 })), "{ops:?}");
        assert!(!ops.iter().any(|o| matches!(o, Op::Add { uri, .. } if uri == "http://x/b")), "{ops:?}");
        let new_c = t_re.instances[&(1, 0)];
        let new_a = t_re.instances[&(1, 2)];
        assert!(ops.iter().any(|o| matches!(o, Op::Add { instance, uri, .. } if *instance == new_c && uri == "http://x/c")), "{ops:?}");
        assert!(ops.iter().any(|o| matches!(o, Op::Add { instance, uri, .. } if *instance == new_a && uri == "http://x/a")), "{ops:?}");
        assert!(ops.contains(&Op::Remove { instance: 1 }), "{ops:?}");
        assert!(ops.contains(&Op::Remove { instance: 3 }), "{ops:?}");
        assert!(instances_unique(&t_re.instances));
        // Every add precedes every remove
        let last_add = ops.iter().rposition(|o| matches!(o, Op::Add { .. })).unwrap();
        let first_remove = ops.iter().position(|o| matches!(o, Op::Remove { .. })).unwrap();
        assert!(last_add < first_remove, "{ops:?}");
    }

    #[test]
    fn assign_a_board_to_a_switch_instantiates_it() {
        let boards = vec![
            board("A", vec![plugin("http://x/a")]),
            board("B", vec![plugin("http://x/b0"), plugin("http://x/b1")]),
        ];
        // 2-switch pedal, neither assigned yet; switch 1 selected (empty)
        let a0 = assignment(2, &[]);
        let (t0, ops0) = target_state(&a0, &boards, Some(1), None, &HostState::default());
        assert!(ops0.is_empty(), "empty assignment adds nothing: {ops0:?}");
        let old = apply(&a0, &t0);
        let mut a = a0.clone();
        a.slots[0].board = Some("B".into());
        let (t1, ops) = target_state(&a, &boards, Some(1), None, &old);
        let adds: Vec<_> = ops.iter().filter(|o| matches!(o, Op::Add { .. })).collect();
        assert_eq!(adds.len(), 2, "{ops:?}");
        // Both B plugins use slot 1's instance numbers 1, 2
        assert!(ops.contains(&Op::Add { instance: 1, uri: "http://x/b0".into(), params: BTreeMap::new() }));
        assert!(ops.contains(&Op::Add { instance: 2, uri: "http://x/b1".into(), params: BTreeMap::new() }));
        assert!(ops.contains(&Op::Connect { from: "effect_1:out".into(), to: "effect_2:in".into() }), "{ops:?}");
        // switch 1 is selected, so it is heard immediately
        assert!(ops.contains(&Op::Connect { from: "system:capture_1".into(), to: "effect_1:in".into() }), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: "effect_2:out".into(), to: "qzn3t_mixer:input_1".into() }), "{ops:?}");
        assert!(instances_unique(&t1.instances));
    }

    #[test]
    fn edit_bus_auditions_an_unassigned_board_and_releases_it() {
        let boards = vec![
            board("A", vec![plugin("http://x/a")]),
            board("Solo", vec![plugin("http://x/solo"), plugin("http://x/solo2")]),
        ];
        let a = assignment(4, &[(1, Some("A"))]);
        let (t0, _) = target_state(&a, &boards, Some(1), None, &HostState::default());
        let old = apply(&a, &t0);

        // Audition the unassigned board "Solo"
        let (t1, ops) = target_state(&a, &boards, Some(1), Some("Solo"), &old);
        let bus = t1.edit_bus.clone().unwrap();
        assert_eq!(bus.board, "Solo");
        assert_eq!(bus.private_instances.len(), 2);
        let (p0, p1) = (bus.private_instances[0], bus.private_instances[1]);
        assert!(p0 > 1 && p1 > 2, "private instances above the assigned ones: {p0} {p1}");
        assert!(ops.contains(&Op::Add { instance: p0, uri: "http://x/solo".into(), params: BTreeMap::new() }), "{ops:?}");
        assert!(ops.contains(&Op::Add { instance: p1, uri: "http://x/solo2".into(), params: BTreeMap::new() }), "{ops:?}");
        // Slot 1's own route (switch 1 selected) is untouched
        assert!(!ops.iter().any(|o| matches!(o, Op::Disconnect { to, .. } if to == &slot_dst(1))), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: "system:capture_1".into(), to: format!("effect_{p0}:in") }), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: format!("effect_{p1}:out"), to: edit_bus_dst() }), "{ops:?}");
        // The selected switch's route is not touched
        assert!(!ops.iter().any(|o| matches!(o, Op::Disconnect { to, .. } if to == &slot_dst(1))), "{ops:?}");

        // Leaving the bus releases the unassigned board
        let old2 = apply(&a, &t1);
        let (_t2, ops2) = target_state(&a, &boards, Some(1), None, &old2);
        for n in [p0, p1] {
            assert!(ops2.contains(&Op::Remove { instance: n }), "{ops2:?}");
        }
        assert!(ops2.contains(&Op::Disconnect { from: "system:capture_1".into(), to: format!("effect_{p0}:in") }), "{ops2:?}");
        assert!(ops2.contains(&Op::Disconnect { from: format!("effect_{p1}:out"), to: edit_bus_dst() }), "{ops2:?}");
        assert!(!ops2.iter().any(|o| matches!(o, Op::Remove { instance: 1 })), "switch 1 stays: {ops2:?}");
    }

    #[test]
    fn board_on_a_switch_shares_instances_with_the_bus() {
        let boards = vec![
            board("A", vec![plugin("http://x/a")]),
            board("B", vec![plugin("http://x/b")]),
        ];
        let a = assignment(2, &[(1, Some("A")), (2, Some("B"))]);
        let (t0, _) = target_state(&a, &boards, Some(1), None, &HostState::default());
        let old = apply(&a, &t0);
        // Auditioning B (on switch 2, not selected) adds no instances: the
        // bus connects to B's existing instance
        let (t1, ops) = target_state(&a, &boards, Some(1), Some("B"), &old);
        assert!(!ops.iter().any(|o| matches!(o, Op::Add { .. })), "{ops:?}");
        let bus = t1.edit_bus.clone().unwrap();
        assert!(bus.private_instances.is_empty());
        let b_inst = t0.instances[&(2, 0)];
        assert!(ops.contains(&Op::Connect { from: "system:capture_1".into(), to: format!("effect_{b_inst}:in") }), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: format!("effect_{b_inst}:out"), to: edit_bus_dst() }), "{ops:?}");
        assert!(!ops.iter().any(|o| matches!(o, Op::Remove { .. })), "{ops:?}");
        // Leaving the bus only disconnects the bus route
        let old2 = apply(&a, &t1);
        let (_t2, ops2) = target_state(&a, &boards, Some(1), None, &old2);
        assert!(ops2.contains(&Op::Disconnect { from: format!("effect_{b_inst}:out"), to: edit_bus_dst() }), "{ops2:?}");
        assert!(!ops2.iter().any(|o| matches!(o, Op::Remove { .. })), "{ops2:?}");
    }

    #[test]
    fn edit_bus_moves_between_two_unassigned_boards() {
        let boards = vec![
            board("A", vec![plugin("http://x/a")]),
            board("B", vec![plugin("http://x/b")]),
        ];
        let a = assignment(2, &[(1, Some("A"))]);
        let (t0, _) = target_state(&a, &boards, Some(1), Some("B"), &HostState::default());
        let old = apply(&a, &t0);
        let b_inst = t0.edit_bus.clone().unwrap().private_instances[0];
        // Put A (assigned to switch 1) on the bus: B's private instance goes
        let (t1, ops) = target_state(&a, &boards, Some(1), Some("A"), &old);
        assert!(ops.contains(&Op::Remove { instance: b_inst }), "{ops:?}");
        assert!(!ops.iter().any(|o| matches!(o, Op::Add { .. })), "A is already loaded: {ops:?}");
        assert!(ops.contains(&Op::Disconnect { from: format!("effect_{b_inst}:out"), to: edit_bus_dst() }), "{ops:?}");
        assert!(ops.contains(&Op::Connect { from: "effect_1:out".into(), to: edit_bus_dst() }), "{ops:?}");
        // The switch-1 route to the mixer is untouched
        assert!(!ops.iter().any(|o| matches!(o, Op::Disconnect { to, .. } if to == &slot_dst(1))), "{ops:?}");
        let _ = t1;
    }

    #[test]
    fn two_and_four_and_eight_switches() {
        let boards = vec![
            board("A", vec![plugin("http://x/a")]),
            board("B", vec![plugin("http://x/b0"), plugin("http://x/b1")]),
        ];
        for n in [2u8, 4, 8] {
            let assigned: Vec<(u8, Option<&str>)> = (1..=n)
                .map(|i| (i, match i % 3 {
                    1 => Some("A"),
                    2 => Some("B"),
                    _ => None,
                }))
                .collect();
            let a = assignment(n as usize, &assigned);
            let (t, ops) = target_state(&a, &boards, Some(2), None, &HostState::default());
            assert!(instances_unique(&t.instances), "n={n}");
            let add_count = ops.iter().filter(|o| matches!(o, Op::Add { .. })).count();
            let expected: usize = assigned
                .iter()
                .map(|(_, b)| match b {
                    Some("A") => 1,
                    Some("B") => 2,
                    _ => 0,
                })
                .sum();
            assert_eq!(add_count, expected, "n={n}");
            // Assigning A to the last switch is one add (unless that switch
            // already holds the single-plugin board A)
            let mut a2 = a.clone();
            let last_was_a = a.slots[n as usize - 1].board.as_deref() == Some("A");
            a2.slots[n as usize - 1].board = Some("A".into());
            let old = apply(&a, &t);
            let (t2, ops2) = target_state(&a2, &boards, Some(2), None, &old);
            let added_a = ops2.iter().filter(|o| matches!(o, Op::Add { uri, .. } if uri == "http://x/a")).count();
            assert_eq!(added_a, if last_was_a { 0 } else { 1 }, "n={n}: {ops2:?}");
            assert!(instances_unique(&t2.instances), "n={n}");
            if n != 2 {
                // the last switch is not the selected one (switch 2 is), so
                // no mixer route for it is connected by the plan
                assert!(!ops2.iter().any(|o| matches!(o, Op::Connect { to, .. } if to == &slot_dst(n))), "n={n}: {ops2:?}");
            }
        }
    }

    #[test]
    fn explicit_pipes_are_resolved_to_instance_numbers() {
        let mut b = board("Par", vec![plugin("http://x/a"), plugin("http://x/b")]);
        b.pipes = vec![
            Pipe("0/out".into(), "1/in".into()),
            Pipe("capture_1".into(), "0/in".into()),
            Pipe("1/out".into(), "playback_1".into()),
        ];
        let boards = vec![b];
        let a = assignment(1, &[(1, Some("Par"))]);
        let (t, _) = target_state(&a, &boards, Some(1), None, &HostState::default());
        assert!(t.internal_links.contains(&("effect_1:out".into(), "effect_2:in".into())));
        assert!(t.selected_route.contains(&("system:capture_1".into(), "effect_1:in".into())), "{:?}", t.selected_route);
        assert!(t.selected_route.contains(&("effect_2:out".into(), "qzn3t_mixer:input_1".into())), "{:?}", t.selected_route);
    }

    #[test]
    fn rollback_inverses_restore_connections() {
        let c = Op::Connect { from: "a".into(), to: "b".into() };
        let d = Op::Disconnect { from: "a".into(), to: "b".into() };
        assert_eq!(c.inverse(), Some(d.clone()));
        assert_eq!(d.inverse(), Some(c.clone()));
        assert_eq!(Op::Add { instance: 1, uri: "u".into(), params: BTreeMap::new() }.inverse(), None);
        assert_eq!(Op::Remove { instance: 1 }.inverse(), None);
    }
}
