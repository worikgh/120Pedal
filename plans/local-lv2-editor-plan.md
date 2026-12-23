# Local LV2 plugin / effect-set editing on the touch screen

> **Status:** plan only (Dec 2026). Nothing in this file is implemented yet.
> This replaces the "EDIT" half of the Live/Edit toggle: today the GUI can only
> change *volumes* of a fixed set of slots; tapping EDIT starts `mod-ui` in a
> web browser. The goal is to build and edit the pedal's LV2 set — which
> plugins, in what order, with what parameters, saved as named sets — on the
> 1280x640 touch screen itself.

## Where things stand

How a pedal set is described and run today:

- **Source of truth is mod-ui.** A MOD pedalboard (`/var/modep/pedalboards/<board>.ttl`
  or `~/.pedalboards/<board>.ttl`) is a Turtle file: `<plugin> lv2:prototype <uri>`,
  `ingen:value` for control port values, `ingen:tail/head` for Jack arcs and
  `resources/<plugin>.ttl` for plugin state (presets, files).
- **`getLV2` / `cfgEffects`** (Perl, root of repo) read those `.ttl` files once
  and flatten them into text files in `PEDALS/`:
  - `Initialise` — `mh add <uri> <instance>` and `mh param_set <instance> <symbol> <value>`
    lines for every plugin, plus internal `jack <a> <b>` pipes;
  - one file per pedalboard (`PEDALS/chorus`, `PEDALS/<board>`) holding the
    capture→effect and effect→playback Jack connections (the *activation* pipes).
  `cfgEffects` clears `PEDALS/` (except `pedal_N`, `README.md`, dotfiles),
  regenerates those files from `midi_driver/examples/pedal.cfg`'s `j LV2 n <board>`
  and `j MONO n <name>` lines, sends everything to `mod-host` over its text
  protocol on `localhost:5555` (`add`, `param_set`, one command per `\0`
  message, blocking on `resp N`), connects the internal Jack pipes and starts
  `mono/` processes. The LV2 instance numbers *are* the 120Pedal slot numbers
  used by the foot switch and by `PEDALS/.state`.
- **`jack_midi`** reads `PEDALS/pedal_<N>` (from the `j LV2 N <board>` /
  `j MONO N <name>` config) as its command table: on a Program Change it connects
  the activation pipes for that board and disconnects the old ones, and writes
  `selected` to `PEDALS/.state` (keeping `choices` volumes).
- **`qzn3t-gui`** shows one fader card per `[slot, volume]` in `.state`,
  labelled from `.names`; volume changes go to `qzn3t_mixer` by OSC `/v/<idx>`
  (and master `/M/<value>`), not to `mod-host`.
- **Live/Edit** (`gui/qzn3t_mod_ui.sh`) kills `mod-host`/`pd` and restarts
  `modep-mod-ui` to edit; going back kills `mod-ui` and runs `examples/qzn3t`
  which runs `cfgEffects` and the MIDI driver. So editing today means: a browser
  on a phone/laptop, a full restart of audio, and instance numbers (slots) can
  be renumbered.

What is useful to reuse / what is missing:

- Reusable: the `.state`/`.names` JSON pattern, the top-bar Live/Edit toggle
  (already has busy/failure feedback), the overlay and scroll-list patterns
  from Settings, the `slot -> name/colour` cards, `pedal_state` validation style,
  and `mod-host`'s existing `add/remove/param_set/param_get` protocol.
- Missing: nothing on screen can talk to `mod-host`; the GUI has no way to ask
  what plugins exist; parameters other than volume are not modelled; `.ttl`
  parsing lives only in Perl (`getLV2`) and mixes "read board" with "flatten to
  shell commands"; the single "current chain" is implicit in `PEDALS/Initialise`
  and `pedal_N`.

## Product goal

On the touch screen, without a web browser and without leaving the audio
running:

1. **Browse** the installed LV2 plugins (searchable, grouped by type, with the
   thumbnail PNGs mod-ui already shows when present).
2. **Build a set**: up to 4 slots (foot-switch limit), each slot one plugin
   chain or board; add a plugin to an empty slot, replace a plugin in a slot,
   remove it, *reorder* the foot switches (slot assignment) and change the
   order of plugins *within* a board.
3. **Tweak parameters**: a generic control-panel screen per plugin, generated
   from its LV2 control ports (label, range, default, scale, units), with a
   touch-friendly knob/slider/switch per port and the ability to reset a port.
4. **Save / load named sets** ("Clean", "Fuzz + Delay", …) and switch between
   them; export/import stays compatible with the existing `mod-ui` boards so
   the two can alternate.
5. **Still do Live** — the foot switches, volumes, tuner, mute keep working;
   switching sets or changing slots stays at the same slot numbers so the
   mixer OSC channels and `.state` don't need rewriting.

Non-goals for v1: MIDI-controller mapping for parameters (assigning CCs to
knobs), file-based plugin state (IR files, samples) beyond preserving what is
already in a board, creating new mod-ui boards from scratch in the browser
sense (browser UI, drag-and-drop canvas), and running two hosts at once.

## Key design decisions (and why)

### D1. One LV2 host, one owner: no more mod-ui in the normal flow

`mod-host` is the host 120Pedal already uses; `mod-ui` is only a front-end that
speaks to it over the same port 5555 protocol. The plan is a local **editor**
inside `qzn3t-gui` (new module, e.g. `gui/src/lv2/`) that talks to
`mod-host` directly — `add`, `remove`, `param_set`, `param_get`, `bypass`,
introduced one at a time with confirmation, so an audio glitch or bad URI
never takes down the whole chain. EDIT mode then stops being "quit and start
mod-ui"; it becomes an overlay of the same running app. `qzn3t_mod_ui.sh`
stays as a fallback/advanced entry until the editor has passed a manual test
pass, and is what "Open mod-ui" in the editor could still call.

### D2. Plugin catalogue from lilv, bridged to Rust

Listing plugins and port metadata properly means LV2 discovery (lilv):
`lv2ls` is too thin (no ranges, no labels, no thumbnails). Two options:

- **A — small C helper** `lv2-catalogue` (new crate or a C program built by a
  build script) using `lilv` directly — the same library `mod-host` and mod-ui
  use, already installed (`liblilv-dev` is in the README's apt line).
- **B — call into the existing `mod-ui` Python** (`mod-ui`'s
  `webserver/plugins` module) in a subprocess. Works only where mod-ui is
  installed, slow to start.

**Recommend A.** It outputs one JSON document (or a cache file
`~/.cache/120pedal/lv2-catalogue.json`, keyed by `lv2_features` bundle
timestamps) with, per plugin: URI, name, author, category class (AudioEffect,
Delay, Reverb, Distortion, …), audio in/out counts, MIDI in/out, the control
ports (`symbol`, `name`, `min`, `max`, `default`, `integer`/`toggled`,
`logarithmic`, `units` label) and thumbnail path. Loading the catalogue is done
off the UI thread with a "Scanning plugins…" state. Keep it in Rust `lv2` code
(`lv2-catalogue` crate so `cfgEffects`' successor and tests can share it too).

### D3. Data model: a declarative set file, generated outputs

Stop treating `PEDALS/Initialise` + `pedal_N` as the thing to hand-edit.
Introduce **effect sets** as JSON (consistent with `.state`/`.names`, validated
with a `StateError`-style message):

`PEDALS/sets/<name>.json` — one set:

```json
{
  "version": 1,
  "name": "Fuzz + Delay",
  "slots": [
    {"slot": 1, "label": "Chorus", "colour": "#e55353",
     "plugins": [
       {"uri": "http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_",
        "params": {"DRIVE": 0.6, "LEVEL": -2.0, "TONE": 0.5, "BYPASS": 1.0}}
     ],
     "pipes": [["effect_0:out", "effect_1:in"]]}
  ]
}
```

- `slot` is the foot-switch slot 1..4 (stable: the activated pipes for every
  slot are connected/disconnected by `jack_midi` by slot number).
- `plugins` is the chain for that slot in order; the GUI assigns
  `mod-host` instance numbers internally (no fixed global numbering any more)
  and rewrites Jack names accordingly.
- `pipes` are only for non-serial graphs (parallel paths, sends); a simple
  chain needs none and is wired in order out→in.
- `PEDALS/sets/current` (or a symlink, or `"set": "Fuzz + Delay"` in
  `.settings`) names the active set. `PEDALS/.names` is derived from the active
  set (kept so existing code/docs keep working).
- Hand-written and **mod-ui boards** are also valid inputs: `getLV2`'s reader
  becomes a converter `ttl → Set` (move the Turtle parsing out of `getLV2`
  into Rust, or keep the Perl script as `board-import` one more phase) with
  warnings for unsupported arcs (MIDI-only plugins, multi-playback, state
  files).

At start-up (Live) a single `lv2-sets` step reads the active set and produces
what `cfgEffects` produced: `mod-host` `add`/`param_set` commands for every
plugin in every slot, internal pipes, `PEDALS/pedal_<slot>` activation pipes
for `jack_midi`, and `mod-host` instance ids recorded in a runtime file (e.g.
`PEDALS/.runtime`) so the GUI can map a card's slot to its instance number for
parameter edits. **Phase 1 can generate exactly the existing `Initialise` and
`pedal_N` files**, so `jack_midi`, `cfgEffects` and the `mod-host` start-up
path are unchanged while the editor is built on top.

### D4. Live editing semantics (what "Edit" does to the running pedals)

Two levels, both on the running host, controlled by the existing Live/Edit toggle:

- **While in Live**: nothing can change structure; the cards are the current
  UI. Tapping **EDIT** unlocks the overlay and shows the editor pages.
- **Parameter edits inside a slot**: computed against the set in memory. For
  the *currently selected* slot, a change is applied immediately to `mod-host`
  (`param_set`, rate-limited like volume OSC) and written to the set on finger
  release, so you can hear it. For unselected slots the values are just saved
  into the set; they take effect when that slot is next instantiated/selected.
- **Structure edits** (add/remove/replace/reorder a plugin, add/remove a
  slot): applied as a transaction — build the new pipes and add the new
  instance(s) first (they are silent until connected) with a short master
  fade-out via `/M/` to cover the gap, swap connections, remove the old
  instance(s), fade back. If anything fails (`mod-host` `resp -N`), disconnect
  the new pieces and leave the old chain intact, showing the `mod-host` error.
  Pushing structure edits immediately (rather than only on exit of EDIT) means
  what you hear is what gets saved; the fade-out is under ~50 ms so tapping
  buttons does not sound like drop-outs.
- The selected slot must stay audible while editing it: never disconnect
  capture→effect for the currently selected slot until its replacement is
  wired.
- **Save/Undo**: edits mutate a draft copy of the set; "Live" discards nothing
  but asks "Keep changes? Save / Discard / Cancel" if the draft differs from
  the saved set. A one-step "Undo last change" stack (in memory) covers
  fat-finger taps. Because edits are already applied, discarding means
  reapplying the saved set — same transaction path.

### D5. Slot count and `.state`/mixer compatibility

Keep 4 slots (the SINCO pedal has 4 switches; `midi_driver/examples/pedal.cfg`
has 4 entries). Slot → mixer channel mapping (`qzn3t_mixer:input_N`, OSC
`/v/<slot>`) stays by slot number. Changing which plugins are in slot 3 must
not change slot 3's `.state` entry or volume; `save_pedal_set` writes
`.names` from slot labels and leaves `.state` alone. Adding/removing slots in
v1 is limited to reordering the existing 4 and choosing **none** (a slot with
no plugins is silent and its foot switch is a no-op); arbitrary slot counts
are a later extension once `jack_midi`'s command table is generated from the
set (it already reads `pedal_N` files).

### D6. UI: an editor overlay, not a new app

The main screen stays the stage view. EDIT opens a full-screen editor
overlay (same style as Settings/Tuner overlays) with its own top bar
(`< Back`, title — set name, `SAVE`, `...`) and three screens:

1. **Set screen** (default in Edit): one row per slot 1–4, each row showing
   the chain as plugin chips (`[OD] → [Delay] → [Reverb]`), with `+` to add a
   plugin at the end, tap a chip to open its controls, `✕` to remove, drag
   handle to reorder within the chain. Below: set picker ("Sets…" — list
   `PEDALS/sets/*.json`, tap to load, button to save-as/new, rename/delete),
   an "Import mod-ui board" action while D3's converter exists, and the
   selected-slot indicator.
2. **Browse screen** (from `+`): search box (on-screen keyboard supplied by the
   environment or a simple grid of A–Z keys — decide during Phase 2 based on
   what the panel's OS keyboard does on the Pi; a plain filter by type chips
   "ALL / Distortion / Delay / Reverb / Modulation / Other" is a fallback),
   scrollable list of plugin rows: thumbnail + name + author + type,
   *Add to slot N* on tap. Rows use ≥ 56 px touch height.
3. **Controls screen** (from tapping a chip): header with plugin name and
   back; one row per control port in catalogue order: label, big slider
   (drag), numeric value with unit, `↺` reset-to-default; switches for
   `toggled` ports, `bypass` shown as a `BYPASS` switch at the top. For a
   port flagged `integer` use a -/+ stepper instead of a continuous track.
   Logical/logarithmic ports use the catalogue's scale so the thumb feels
   right. Scroll for plugins with many ports (Guitarix amps have a dozen+).
   A footer "LIVE: audible" / "not selected — changes saved, heard when
   selected" removes the uncertainty about edits on inactive slots.

Ergonomics constraints from the UI plan apply: 56 px minimum targets, dark
stage theme, colour + text (not colour alone) for the selected slot and for
the `ACTIVE` indicator, no pointer, press feedback on Down, captured drag,
busy state on every host operation that is asynchronous (add/remove) with a
toast on failure, and a global "Preparing…" state if the host is restarted.

### D7. Where the code lives

- `pedal_state` (or a new sibling crate `pedal_set`): the `Set` types,
  validation, save/load, `ttl → Set` conversion, `Set → Initialise / pedal_N /
  .names` generation; tests with fixture sets and the boards in this repo.
- New crate `lv2-catalogue`: lilv-based scan, JSON output, cached; used by
  the GUI and by the generator/validator CLI tests.
- `gui/src/lv2/`: `mod_host.rs` (client: connect, one command/response at a
  time, timeouts, error mapping to human text), `editor.rs` (overlay screens,
  draft state, undo, transactions), `catalogue.rs` (loading/caching JSON).
  Follow the existing widget pattern (`Input`/`paint`) and `theme`.
- `cfgEffects`/`getLV2`: keep in v1; Phase 4 replaces their `mh`/`jack`/pedal_N
  emission with the Rust generator, leaving thin wrappers (or removing them
  and updating `examples/qzn3t`).
- `jack_midi`: unchanged in v1 (it only reads `pedal_<slot>` and writes
  `.state.selected`). Later optional: it could reload `pedal_<slot>` when the
  set changes at runtime if the editor is allowed to change sets while Live
  is off.

## Phased plan

| Phase | Scope | Estimate |
|-------|-------|----------|
| 0 | Foundations: `mod-host` client + catalogue helper | 2–3 days |
| 1 | Set model, import/export, generator that reproduces today's files | 2–3 days |
| 2 | Editor UI: Set screen, Browse, Controls (parameter edit on a running host) | 3–4 days |
| 3 | Live structure edits: add/replace/remove/reorder transactions, save/load sets, undo | 3–4 days |
| 4 | Retire mod-ui from the flow, docs, Pi test pass | 1–2 days |

### Phase 0 — Talk to the host and list the plugins

- `mod_host.rs`: blocking-with-timeout client (coroutine on a worker thread,
  request/response channel to the UI thread so the frame loop never waits on
  5555). Commands needed: `add`, `remove`, `param_set`, `param_get`, `bypass`
  (or `param_set :bypass`), `preset`/`load` not needed for v1. Map resp
  codes from the table in `cfgEffects`' comment to messages ("plugin not
  found", "invalid param symbol", "instance invalid", …).
- Verify the response format of `param_get` and `add` against
  `mod-host/src/protocol.c` before writing the parser; add integration tests
  behind an env var (`TEST_MOD_HOST=1`) that start a throwaway `mod-host` on a
  spare port if available.
- `lv2-catalogue` helper: write JSON to `~/.cache/120pedal/`, re-scan on demand
  (a "Rescan" button in Settings or the Browse screen), no UI-thread work
  during scanning. Handle missing lilv / empty plugin dirs with a readable
  empty state, not a crash.
- Note: thumbnails — use `<plugin>.png` next to `manifest.ttl` where present
  (as mod-ui does); fall back to a coloured tile with the plugin initials
  (same contrast rule as `.names`).

### Phase 1 — Set model and the generator

- Define `sets/<name>.json` (schema above), validation rules (slot unique in
  1..=4, slot label ≤ 24 chars, colour format reused from `pedal_state`,
  plugin URIs non-empty, one plugin minimum per non-empty slot, params
  within the catalogue range when the catalogue is available — warn, do not
  reject, when the catalogue isn't loaded), and `sets/current`.
- `set -> files` generator: allocate instance numbers deterministically
  (slot order, chain order), emit the `mh` lines as `Initialise` plus the
  `jack` pipes for internal chains, and `pedal_<slot>` activation files
  (capture_1 → first plugin's in, last plugin's out → playback_1; for mono
  slots the same shape as `getLV2` makes for the pedal files), and `.names`.
  Tests: given the current `PEDALS/` output style and the `pedal.cfg` slots,
  the generated files equal the current ones for serial chains (the real
  `pedal_1/3/4` here are one-liners because they were overwritten by
  `cfgEffects` for MONO or sparse configs — pin the expected result from
  `Initialise` + `getLV2`, not from the stale files).
- `ttl -> set` importer: port `read_turtle` semantics (triples, `;`/`,`
  lists, `ingen:value`, `ingen:tail/head`, plugin state resources listed but
  not interpreted), map one board to the slot currently holding it via
  `pedal.cfg`; report unsupported features in a list the UI can show ("built
  with 2 warnings"). Keep the Perl script until this is trusted; compare
  outputs for every board on the Pi.
- A CLI test binary (`lv2-sets check <file>`, `lv2-sets emit <set>`) for
  offline round-trip tests and for use by `examples/qzn3t` in Phase 4.

### Phase 2 — Editor UI with parameter editing

- Editor overlay shell: entry/exit from the existing EDIT half of the
  Live/Edit toggle (replace the `run_command(qzn3t_mod_ui.sh false)` branch
  with "open editor" in a `--editor` feature flag or config switch at first,
  so it can be compared side by side with mod-ui). Busy/failure toast reuse.
- **Set screen** and **Controls screen** first, on the *active* set loaded
  from `sets/current` (or generated on the fly from the legacy files when
  no set exists yet): tapping a plugin chip opens its controls, and moving a
  control sends `param_set` to that plugin's instance on the running host if
  its slot is selected (live audition); otherwise it edits the draft. Save on
  release + debounce with "Saved" / "Unsaved" indicator. `↺` per port.
- **Browse screen**: catalogue list with type chips + substring search (on-
  screen keyboard if the panel has none; otherwise a search field that takes
  the environment keyboard). Add-to-slot in Phase 3; in Phase 2 the screen
  is reachable read-only (browse/preview controls).
- Parameter control widgets: horizontal slider (drag, captured input,
  position → value using linear or logarithmic scale, snap for integer
  ports), toggle switch, numeric readout with unit and default marker; tests
  for value↔position mapping, clamping, and catalogue-driven layout (ports
  without min/max use 0..1).
- Screenshot harness: extend the existing `--click`/`--screenshot` scripting
  with `--edit`, `--edit-controls <slot>.<index>` and `--catalogue <fixture>`
  so all editor screens can be reviewed headlessly.

### Phase 3 — Live structure editing and sets

- Transaction engine in `lv2/editor.rs`: given old and new set state on a
  running host, diff → plan (adds first, connect new internal pipes, swap
  external capture/playback pipes around the selected slot with master fade,
  removes last, on any error roll back the plan). All host commands on the
  worker thread; UI shows a small spinner on the touched row and reverts the
  draft if the plan fails. Unit-test the planner (pure function
  `old, new -> Vec<Op>`) without a host.
- Set screen becomes editable: `+` (add plugin to end of slot / empty slot),
  chip `✕` remove, drag-reorder chips within a slot, drag-reorder slot rows
  (changes which plug-in chain is on foot-switch 1..4 — must move the
  `pedal_<slot>` mapping so `jack_midi` still activates the right pipes; the
  simplest is to write the activation files and have `jack_midi` re-read on
  next switch, with an explicit note that the currently connected slot stays
  until the next switch, or disconnect/reconnect via the same transaction).
- Save / Load / Save As / New / Delete / Rename sets; "Sets" list with
  current marked; switching sets = transaction to the target set, then write
  `sets/current`, `.names`, `pedal_N`, `Initialise` and update `.state.choices`
  only for slots that no longer exist (with 4 fixed slots they don't change).
- Undo (one step) and "discard draft" confirmation when leaving Edit.
- "Import mod-ui board" picker on the Sets screen using the Phase 1 importer.
- Guard rails: prevent removing the last plugin of the selected slot without
  the fade transaction; disallow the same URI placed twice on one chain only
  if `mod-host` needs distinct instance numbers (it does — instance ids are
  per-add, fine); warn when a plugin has no audio in/out (skip adding).

### Phase 4 — Retire mod-ui from the normal flow, docs, Pi pass

- `examples/qzn3t` uses the generator instead of `cfgEffects`, or `cfgEffects`
  gains a branch `cfgEffects --from-set`; keep the Perl path for one release
  with a log line saying which path ran.
- Keyboard/touch polish found in testing: scroll inertia for long control
  lists, larger hit areas on chips in the chain row, text fit for long plugin
  names (two lines / ellipsis), rotation not affected (same 1280x640 logical).
- Update `README.md` (editor screenshots, `sets/*.json` format, "how to go
  back to mod-ui", manual test checklist additions below), the `PEDALS/`
  README and `plans/ui-improvement-plan.md`'s open question about EDIT.
- Performance check on the Pi 4: catalogue scan time (cache makes it once),
  frame time with a scrolled 60-plugin list, latency of `param_set` while
  dragging on a selected slot.

## Manual test checklist to add for the Pi

1. Start with the stock set; tap EDIT; browse; open a plugin's controls;
   change DRIVE on the selected slot and hear it live; leave EDIT; value
   persists in the set and after restart.
2. Change a control on a non-selected slot; it is not heard until that foot
   switch is pressed; then it is.
3. Add a second plugin to slot 2; hear the chain change without a click or
   drop-out beyond the short fade; with no audio playing confirm current draw
   stays comfortable (host add latency). Remove it again; slot 2's volume and
   `.state` entry are unchanged.
4. Reorder two plugins in a slot; audio order changes correctly and matches
   after restart.
5. Reorder foot-switch slots 1–4; foot switch 2 now activates the chain that
   was in slot 1; `.state.selected` and card `ACTIVE` follow the same slot.
6. Save as a new set, switch sets, restart the GUI, confirm `sets/current`,
   `.names`, `pedal_N`, `Initialise` and the running chain agree.
7. Import a mod-ui board (including one with parallel pipes and a state
   resource) — it is listed with its warnings and plays identically.
8. Failure paths: unplug/hang mod-host (or point at a dead port) → the editor
   shows "host unavailable" and does not lose the saved set; add a URI that
   fails to instantiate → everything stays as before, with the host's error
   message on screen.
9. Touch stress: 56 px targets at screen edges, drag sliders with the finger
   leaving the row, scroll a long control list while a slider is captured.
10. Tapping the existing EDIT route with the editor feature switched off still
    runs the `qzn3t_mod_ui.sh` path as before.

## Risks / open questions

- **mod-host `param_get`/`param_set` units**: values are in the plugin's raw
  port units (as `param_set` lines in `Initialise` show: e.g. `LEVEL -2.0`,
  `GAIN 100.0`), so the control widgets must be catalogue-driven; verify
  `param_get` response format on the Pi before Phase 2.
- **mod-ui compatibility**: mod-ui's pedalboards may use LV2 state (IR files,
  preset snapshots), MIDI-through, multiple audio ins/outs and stereo. v1
  converts only what `getLV2` handled (mono, one output). Import must warn
  and keep the original `.ttl` untouched; the "Open mod-ui" escape hatch
  remains for those boards.
- **Renumbering**: plugin instance numbers visible in Jack (`effect_N`) will
  change on reload with the generator. Nothing outside `PEDALS/` should
  depend on them *except* the user's `jack_midi` config files, which name
  `effect_N:...` in the command-table entries. Those must either be
  generated alongside `pedal_<slot>` or the generator must keep assigning
  instance numbers the same way as `cfgEffects` (slot-based dense numbering)
  so existing `examples/*.cfg` stay valid. **Confirm this before Phase 1
  is merged** — the plan assumes generated config replaces the static
  `effect_N` names in `midi_driver/examples/*.cfg`.
- **Touch keyboard**: does Patchbox/LXDE provide one on the Pi for a fullscreen
  SDL window? If not, the Browse screen needs its own (Phase 2 decision).
- **Execution model**: parameter changes during a touch drag need to reach
  `mod-host` within the drag (rate-limited, latest value wins), not queued per
  move; the protocol's blocking read per command sets the practical rate.
  Measure before polishing.
- Should slot count ever exceed 4 (and the SINCO's switches)? Out of scope
  for v1; keeping slots fixed at 4 keeps the MIDI table and mixer mapping
  untouched.
