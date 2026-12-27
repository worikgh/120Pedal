# Local LV2 plugin / effect-set editing on the touch screen

> **Status:** implemented (Dec 2026).  The local editor lives in `gui/src/lv2/`
> and `gui/src/editor.rs`, the board/switch model and generator in
> `pedal_state/src/boards.rs`, the offline tool in `lv2-sets/`, and the
> edit-bus mixer channel (input 9) in `qzn3t_mixer_8_1.pd`.  See `README.md`
> ("Local LV2 editor") for the user-facing summary.  The phases below are kept
> as the design record; the Pi manual-test pass (checklist) is still to do.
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

On the touch screen, without a web browser and without stopping the audio:

**The audio must be running the whole time you edit LV2 plugins.** Hearing
the result immediately is the point of editing on the pedal: every parameter
tweak, add, remove, replace or reorder must be audible as you make it, never
after a restart or a trip through Live/Edit. Editing is an overlay on the
running chain, not a separate mode that restarts `mod-host`.

1. **Browse** the installed LV2 plugins (searchable, grouped by type, with the
   thumbnail PNGs mod-ui already shows when present).
2. **Build pedalboards**: an *arbitrary number* of named pedalboards (plugin
   chains), independent of how many foot switches the pedal has; each board is
   a chain of plugins — add a plugin, replace a plugin, remove it, reorder
   plugins within the board, rename/recolour it.
3. **Assign pedalboards to foot switches** — the pedal displays/activates only
   as many boards as it has switches. Today that is 4 (the SINCO pedal's 4
   switches, `midi_driver/examples/pedal.cfg`), and that number may change
   with the hardware. The 4 is *configuration*, not a schema limit: the UI and
   data model must not hardcode it. Assignment is editable: pick a board for
   switch *N*, reassign switches, or leave a switch empty (a slot with no
   board is silent and its switch is a no-op).
4. **Tweak parameters**: a generic control-panel screen per plugin, generated
   from its LV2 control ports (label, range, default, scale, units), with a
   touch-friendly knob/slider/switch per port and the ability to reset a port.
5. **Save / load named boards** ("Clean", "Fuzz + Delay", …) and keep any
   number of them stored; export/import stays compatible with the existing
   `mod-ui` boards so the two can alternate.
6. **Still do Live** — the foot switches, volumes, tuner, mute keep working;
   an assigned board always uses the slot number of its switch, so the mixer
   OSC channels (`/v/<slot>`, `qzn3t_mixer:input_N`) and `.state` entries stay
   tied to the foot switch, never to which board happens to be on it.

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

**Update Dec 27 2026 — mod-ui is back as WEB mode, bridged to PEDALS.** EDIT
is the local editor as designed (D1 unchanged), and the real mod-ui (the
`mod-ui/` git submodule, `worikgh/mod-ui` @ `4ee3723`) serves WEB mode through
`tools/mod-ui/mod-ui-bridge.py`: its storage and mod-host access are bridged
onto the same `PEDALS/boards/*.json` + `switches.json` model with the planner
of `gui/src/lv2/plan.rs` (the Python port in `tools/mod-ui/pedalplan.py`),
so EDIT, WEB, the main screen and the generator share one source of truth.
`tools/pedal-web/mod-ui` remains the fallback editor.  See
`plans/mod-ui-submodule-plan.md`.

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

### D3. Data model: declarative pedalboards + switch assignment, generated outputs

Stop treating `PEDALS/Initialise` + `pedal_N` as the thing to hand-edit.
Introduce **pedalboards** as JSON (consistent with `.state`/`.names`, validated
with a `StateError`-style message) and a separate **switch assignment** that
maps foot-switch slots to boards.

`PEDALS/boards/<name>.json` — one pedalboard (any number of these exist):

```json
{
  "version": 1,
  "name": "Fuzz + Delay",
  "colour": "#e55353",
  "plugins": [
    {"uri": "http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_",
     "params": {"DRIVE": 0.6, "LEVEL": -2.0, "TONE": 0.5, "BYPASS": 1.0}}
  ],
  "pipes": [["effect_0:out", "effect_1:in"]]
}
```

Here the board has one plugin; a board with two plugins `[bossds1, delay]`
gets `"pipes": [["effect_0:out", "effect_1:in"]]` or simply relies on the
implicit serial order.

`PEDALS/switches.json` — which board each foot-switch slot has (one entry per
switch the pedal's config declares):

```json
{
  "version": 1,
  "slots": [
    {"slot": 1, "board": "Fuzz + Delay"},
    {"slot": 2, "board": "Clean"},
    {"slot": 3, "board": null},
    {"slot": 4, "board": "Clean"}
  ]
}
```

- A **board** is just a plugin chain with parameters and pipes; it has no
  slot number of its own and can be assigned to any switch (or none).
- `slot` is the foot-switch slot — the number `jack_midi` switches by
  (`Program Change` byte → `pedal_<slot>`), matching the number of buttons on
  the pedal. The list of valid slots comes from `midi_driver/examples/pedal.cfg`
  (generated config / `pedal_N` files), *not* from a schema constant: today
  there are 4, a different pedal with more or fewer switches simply has a
  longer or shorter list, and more entries can be added without touching the
  board files.
- Several switches may point at the same board (two switches on the same
  chain); `null` means an empty switch. Each switch has at most one board.
- `plugins` is the chain in order; the GUI assigns `mod-host` instance numbers
  internally (no fixed global numbering any more) and rewrites Jack names
  accordingly.
- `pipes` are only for non-serial graphs (parallel paths, sends); a simple
  chain needs none and is wired in order out→in.
- `PEDALS/.names` and `PEDALS/.state.choices` are derived from the assignment:
  `.names[slot]` is the label/colour of the board assigned to that switch
  (falling back to "slot N" when empty); `.state` keeps one entry per switch
  slot, independent of which board is on it.
- Hand-written and **mod-ui boards** are also valid inputs: `getLV2`'s reader
  becomes a converter `ttl → Board` (move the Turtle parsing out of `getLV2`
  into Rust, or keep the Perl script as `board-import` one more phase) with
  warnings for unsupported arcs (MIDI-only plugins, multi-playback, state
  files).

At start-up (Live) a single `lv2-sets` step reads `switches.json` plus the
assigned boards and produces what `cfgEffects` produced: `mod-host`
`add`/`param_set` commands for every plugin of every assigned board, internal
pipes, `PEDALS/pedal_<slot>` activation pipes for `jack_midi`, and `mod-host`
instance ids recorded in a runtime file (e.g. `PEDALS/.runtime`) so the GUI can
map a switch's board to its instance numbers for parameter edits. **Phase 1
can generate exactly the existing `Initialise` and `pedal_N` files**, so
`jack_midi`, `cfgEffects` and the `mod-host` start-up path are unchanged while
the editor is built on top. Boards that are stored but not assigned to any
switch are not instantiated at start-up; assigning one is a live structure
edit (D4 transaction) so it is heard immediately.

### D4. Live editing semantics (what "Edit" does to the running pedals)

Two levels, both on the running host, controlled by the existing Live/Edit toggle:

- **While in Live**: nothing can change structure; the cards are the current
  UI. Tapping **EDIT** unlocks the overlay and shows the editor pages.
- **Auditioning the whole board**: editing a board is meant to be heard as a
  board, not only through whichever switch happens to select it. While in the
  editor, any board open for editing — on a switch, on an unselected switch, or
  *unassigned* — can be put on the **edit bus**: a dedicated input→board→output
  route on the running host (a spare mixer channel, or the selected switch's
  route while that switch's board is the one open) so playing through the
  board is heard end-to-end. Entering the Controls screen for a plugin of a
  board whose switch is not selected switches the edit bus to that board (with
  the same fade transaction); it does not disturb the Live selection, the
  pedal's `/v/<slot>` volumes or `.state`. The Controls footer then says
  "AUDITIONING: audible" instead of "matched only when its switch is pressed".
  Leaving the editor restores the normal switch routing. So: yes — with the
  edit bus designed in, a whole pedalboard can be played through and heard
  while editing any plugin in it; without it, an unselected or unassigned
  board would only be heard after pressing a switch that has it.
- **Parameter edits inside a board**: computed against the board in memory.
  For the board currently on the edit bus (which includes the *currently
  selected* switch's board), a change is applied immediately to `mod-host`
  (`param_set`, rate-limited like volume OSC) and written to the board on
  finger release, so you can hear it. For boards not on the bus, the values
  are just saved into the board; they take effect when that board is next
  auditioned/selected/assigned.
- **Structure edits** (add/remove/replace/reorder a plugin, rename/recolour a
  board, reorder plugins inside a board, assign/unassign a board to a switch,
  switch the edit-bus board):
  applied as a transaction — build the new pipes and add the new
  instance(s) first (they are silent until connected) with a short master
  fade-out via `/M/` to cover the gap, swap connections, remove the old
  instance(s), fade back. If anything fails (`mod-host` `resp -N`), disconnect
  the new pieces and leave the old chain intact, showing the `mod-host` error.
  Pushing structure edits immediately (rather than only on exit of EDIT) means
  what you hear is what gets saved; the fade-out is under ~50 ms so tapping
  buttons does not sound like drop-outs.
- The board on the edit bus (and the selected switch's board) must stay
  audible while editing it: never disconnect capture→effect for the currently
  selected switch or the auditioned board until its replacement is wired.
- **Save/Undo**: edits mutate draft copies of the changed boards (and the
  switch assignment); "Live" discards nothing but asks "Keep changes?
  Save / Discard / Cancel" if a draft differs from what's stored. A one-step
  "Undo last change" stack (in memory) covers fat-finger taps. Because edits
  are already applied, discarding means reapplying the saved boards and
  assignment — same transaction path.

### D5. Arbitrary boards, pedal-sized switch table, `.state`/mixer compatibility

The number of **boards** is arbitrary: store as many as you like in
`PEDALS/boards/`, independent of the pedal. The number of **switch slots** is
whatever the pedal has — today 4, from `midi_driver/examples/pedal.cfg`'s
`j LV2 N ...` / `j MONO N ...` lines; a different pedal with more or fewer
switches just declares more/fewer entries. That list is read from config (and
regenerated `pedal_N` files); the GUI, data model and validation rules treat N
as a variable (`slots` is a list/object keyed by slot number, never a fixed
`[T; 4]`, and no `1..=4` range check), with a unit test confirming e.g. 2, 4
and 8 switches work.

Switch slot → mixer channel mapping (`qzn3t_mixer:input_N`, OSC `/v/<slot>`)
stays by switch slot number. Changing which board or plugins are on switch 3
must not change switch 3's `.state` entry or volume; `save_assignment` writes
`.names` from the board's label/colour and leaves `.state` alone. Reassigning
switches is just editing `switches.json` — no board files are moved or
renumbered. A slot with `null` is silent and its foot switch is a no-op.
`jack_midi`'s command table is generated from `switches.json` (one `pedal_<slot>`
per non-null slot), so adding a switch later is a config change, not a code
change.

### D6. UI: an editor overlay, not a new app

The main screen stays the stage view. EDIT opens a full-screen editor
overlay (same style as Settings/Tuner overlays) with its own top bar
(`< Back`, title — `Pedals` / `Boards` / board or plugin name, `SAVE`, `...`)
and these screens:

1. **Pedals screen** (default in Edit): one row per *foot-switch slot* the
   pedal actually has (from `switches.json`, today 4; not rounded to a fixed
   number). Each row shows the *assigned board*: its name/colour, then its
   chain as plugin chips (`[OD] → [Delay] → [Reverb]`), with `+` to add a
   plugin at the end, tap a chip to open its controls, `✕` to remove, drag
   handle to reorder within the chain. A row with no board says "Empty" and the
   whole row is a *Choose board* target. Above/below the rows: a *Boards…*
   picker listing every `PEDALS/boards/*.json` (tap to preview/edit, button to
   new/rename/delete) and **Assign**: pick a board then tap a switch row (or
   tap **Assign…** on a row → list of boards), plus **Unassign**. This is how a
   board gets onto a MIDI button. "Import mod-ui board" lives here while D3's
   converter exists. The selected-slot indicator is shown on the row matching
   `.state.selected`.
2. **Boards screen** (from *Boards…*): flat list of all boards — thumbnail/
   colour, name, number of plugins, which switch(es) it is assigned to
   ("Unassigned" otherwise), tap to open its chain/controls, `...` for
   rename/recolour/duplicate/delete. Creating a board here does not require a
   free switch.
3. **Browse screen** (from `+` inside a board): search box (on-screen keyboard
   supplied by the environment or a simple grid of A–Z keys — decide during
   Phase 2 based on what the panel's OS keyboard does on the Pi; a plain
   filter by type chips "ALL / Distortion / Delay / Reverb / Modulation /
   Other" is a fallback), scrollable list of plugin rows: thumbnail + name +
   author + type, *Add to board* on tap. Rows use ≥ 56 px touch height.
4. **Controls screen** (from tapping a chip): header with plugin name and
   back; one row per control port in catalogue order: label, big slider
   (drag), numeric value with unit, `↺` reset-to-default; switches for
   `toggled` ports, `bypass` shown as a `BYPASS` switch at the top. For a
   port flagged `integer` use a -/+ stepper instead of a continuous track.
   Logical/logarithmic ports use the catalogue's scale so the thumb feels
   right. Scroll for plugins with many ports (Guitarix amps have a dozen+).
   A footer "AUDITIONING: audible on the edit bus" (with the board name) /
   "not on the edit bus — tap to audition" lets you hear the whole board before
   committing to a switch. Auditioning is one tap from the Pedals or Boards
   row and never changes the Live switch assignment.

Ergonomics constraints from the UI plan apply: 56 px minimum targets, dark
stage theme, colour + text (not colour alone) for the selected slot and for
the `ACTIVE` indicator, no pointer, press feedback on Down, captured drag,
busy state on every host operation that is asynchronous (add/remove) with a
toast on failure, and a global "Preparing…" state if the host is restarted.

### D7. Where the code lives

- `pedal_state` (or a new sibling crate `pedal_set`): the `Board` and
  `SwitchAssignment` types, validation, save/load, `ttl → Board` conversion,
  `(assignment, boards) → Initialise / pedal_N / .names` generation; tests with
  fixture boards and the boards in this repo.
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
  `.state.selected`; `pedal_<slot>` is generated from `switches.json` for
  whatever slots the config declares). Later optional: it could reload
  `pedal_<slot>` when a switch's board changes at runtime. The editor's
  **edit bus** is separate: a reserved mixer channel (e.g. `qzn3t_mixer:input_edit`,
  or the next free one) that the editor connects capture→board→mixer to while
  auditioning; `jack_midi` never touches it. Confirm `qzn3t_mixer` can accept
  one extra input channel, or reuse the selected switch's input while its
  board is the one being edited.

## Phased plan

| Phase | Scope | Estimate |
|-------|-------|----------|
| 0 | Foundations: `mod-host` client + catalogue helper | 2–3 days |
| 1 | Board model + switch assignment, import/export, generator that reproduces today's files | 3–4 days |
| 2 | Editor UI: Pedals/Boards screens, Browse, Controls (parameter edit on a running host) | 3–4 days |
| 3 | Live structure edits: add/replace/remove/reorder transactions, edit-bus audition, board create/delete, switch assignment, undo | 4–5 days |
| 4 | Retire mod-ui from the flow, docs, Pi test pass — *revised Dec 27 2026: the real mod-ui is back as WEB mode, bridged to PEDALS (`plans/mod-ui-submodule-plan.md`), with the fallback editor `tools/pedal-web/mod-ui`* | 1–2 days |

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

### Phase 1 — Board model and the generator

- Define `boards/<name>.json` and `switches.json` (schemas above), validation
  rules (board name non-empty and unique, name ≤ 24 chars, colour format
  reused from `pedal_state`, plugin URIs non-empty, params within the catalogue
  range when the catalogue is available — warn, do not reject, when the
  catalogue isn't loaded; switch slots are the numbers declared in the pedal
  config, each appearing at most once, each board referenced must exist, a
  board may appear on several switches). No literal `1..=4` anywhere: slot
  count is data, and a test runs the generator with a 2-switch and an
  8-switch config.
- `(switches.json, boards) -> files` generator: allocate instance numbers
  deterministically (slot order, chain order), emit the `mh` lines as
  `Initialise` plus the `jack` pipes for internal chains, and `pedal_<slot>`
  activation files (capture_1 → first plugin's in, last plugin's out →
  playback_1; for mono slots the same shape as `getLV2` makes for the pedal
  files), and `.names` from the board on each switch.
  Tests: given the current `PEDALS/` output style and the `pedal.cfg` slots,
  the generated files equal the current ones for serial chains (the real
  `pedal_1/3/4` here are one-liners because they were overwritten by
  `cfgEffects` for MONO or sparse configs — pin the expected result from
  `Initialise` + `getLV2`, not from the stale files).
- `ttl -> board` importer: port `read_turtle` semantics (triples, `;`/`,`
  lists, `ingen:value`, `ingen:tail/head`, plugin state resources listed but
  not interpreted); each imported board gets its own `boards/<name>.json` and
  is assigned to the switch slot that holds it in `pedal.cfg`; report
  unsupported features in a list the UI can show ("built with 2 warnings").
  Keep the Perl script until this is trusted; compare outputs for every board
  on the Pi.
- A CLI test binary (`lv2-sets check <board>`, `lv2-sets emit`) for offline
  round-trip tests and for use by `examples/qzn3t` in Phase 4.

### Phase 2 — Editor UI with parameter editing

- Editor overlay shell: entry/exit from the existing EDIT half of the
  Live/Edit toggle (replace the `run_command(qzn3t_mod_ui.sh false)` branch
  with "open editor" in a `--editor` feature flag or config switch at first,
  so it can be compared side by side with mod-ui). Busy/failure toast reuse.
- **Pedals screen** and **Controls screen** first, on the *assigned* boards
  loaded from `switches.json` + `boards/` (or generated on the fly from the
  legacy files when no switch assignment exists yet): tapping a plugin chip or
  a board row, or tapping **Audition** on a board, puts that board on the edit
  bus (within the 4-switch SINCO the 4 assigned boards already span the
  switches; the bus makes any of them, and any later unassigned board,
  playable through its whole chain) so playing through it is heard
  end-to-end; moving a control sends `param_set` to that plugin's instance on
  the running host while the board is on the bus (live audition); otherwise it
  edits the draft. The bus is switched by the fade transaction, never by
  restarting the host or changing the Live selection. Save on release + debounce with "Saved" /
  "Unsaved" indicator. `↺` per port. The **Boards screen** is read-only here
  (list, preview chains).
- **Browse screen**: catalogue list with type chips + substring search (on-
  screen keyboard if the panel has none; otherwise a search field that takes
  the environment keyboard). Add-to-board in Phase 3; in Phase 2 the screen
  is reachable read-only (browse/preview controls).
- Parameter control widgets: horizontal slider (drag, captured input,
  position → value using linear or logarithmic scale, snap for integer
  ports), toggle switch, numeric readout with unit and default marker; tests
  for value↔position mapping, clamping, and catalogue-driven layout (ports
  without min/max use 0..1).
- Screenshot harness: extend the existing `--click`/`--screenshot` scripting
  with `--edit`, `--edit-controls <board>.<index>` and `--catalogue <fixture>`
  so all editor screens can be reviewed headlessly.

### Phase 3 — Live structure editing, boards and switch assignment

- **Edit bus (audition route)**: implement the input→board→output route the
  editor uses to play any board through end-to-end while editing it. Pick the
  mechanism first: either a reserved extra `qzn3t_mixer` input channel
  (`input_edit`, volume fixed at 1.0 for the editor or toggled by a mute/level
  control in the editor footer), or temporarily reuse the selected switch's
  capture/mixer pipes while its board is the one being edited. The bus is on
  the running `mod-host` — no restart; switching the bus from board A to board
  B is the same fade transaction as a structure edit, so the previous board
  stops cleanly and the new one is heard from its head. It never changes
  `.state.selected`, `.state.choices`, or the pedal's foot-switch routing, and
  leaving Edit restores the switch's own pipes. Phase 2 uses this bus for
  live parameter audition; Phase 3 makes it switch to whichever board is
  opened/selected for editing and merges it with the structure transactions.
- Transaction engine in `lv2/editor.rs`: given old and new `(assignment,
  boards)` state plus the edit-bus board on a running host, diff → plan (adds
  first, connect new internal pipes, swap external capture/playback pipes
  around the selected switch's board and around the edit-bus board with master
  fade, removes last, on any error roll back the plan). One plan covers:
  plugin add/remove/replace/reorder inside a board, board assignment change on
  a switch, switching a switch to a different board, and switching the edit bus
  to another board. All host commands on the worker thread; UI shows a small spinner on
  the touched row and reverts the draft if the plan fails. Unit-test the
  planner (pure function `old, new -> Vec<Op>`) without a host, with cases
  for N = 2, 4, 8 switches.
- Pedals screen becomes editable: `+` (add plugin to end of a board), chip
  `✕` remove, drag-reorder chips within a board. Assigning a board to a switch
  (or swapping two switches' boards) is an assignment edit: instantiate the
  new board's plugins and connect them to that slot's capture/mixer pipes in
  the transaction, then write `pedal_<slot>` so `jack_midi` activates the
  right pipes on the next switch — the currently connected slot stays on its
  old board until the next switch, noted in the UI; if the switch being
  reassigned is the selected one, also disconnect/reconnect via the same
  transaction so it is heard immediately.
- Boards screen editable: New / Duplicate / Rename / Recolour / Delete board,
  "Assigned to: switch N" chips. Creating a new board adds it as unassigned;
  deleting a board that is on a switch asks and unassigns it first (a
  transaction if it is the selected switch). Any number of boards can exist.
- Save / Load / Save As / Delete / Rename boards; switching a switch to another
  board = transaction to that board, then write `.names` (and `pedal_<slot>` /
  `pedal_N` / `Initialise`) and update `.state.choices` only for slots that no
  longer exist; switch slots only change when the pedal config (`pedal.cfg`)
  does.
- Undo (one step) and "discard draft" confirmation when leaving Edit.
- "Import mod-ui board" action on the Boards screen using the Phase 1
  importer.
- Guard rails: prevent removing the last plugin of the selected switch's board
  without the fade transaction; disallow the same URI placed twice on one
  chain only if `mod-host` needs distinct instance numbers (it does — instance
  ids are per-add, fine); warn when a plugin has no audio in/out (skip
  adding).

### Phase 4 — Retire mod-ui from the normal flow, docs, Pi pass

- `examples/qzn3t` uses the generator instead of `cfgEffects`, or `cfgEffects`
  gains a branch `cfgEffects --from-switches`; keep the Perl path for one release
  with a log line saying which path ran.
- Keyboard/touch polish found in testing: scroll inertia for long control
  lists, larger hit areas on chips in the chain row, text fit for long plugin
  names (two lines / ellipsis), rotation not affected (same 1280x640 logical).
- Update `README.md` (editor screenshots, `boards/*.json` and
  `switches.json` format, how the switch count comes from the pedal config,
  "how to go back to mod-ui", manual test checklist additions below), the
  `PEDALS/` README and `plans/ui-improvement-plan.md`'s open question about
  EDIT.
- Performance check on the Pi 4: catalogue scan time (cache makes it once),
  frame time with a scrolled 60-plugin list, latency of `param_set` while
  dragging on a selected switch.

## Manual test checklist to add for the Pi

1. Start with the stock assignment; tap EDIT; browse; open a plugin's
   controls; change DRIVE on the selected switch's board and hear it live;
   leave EDIT; value persists in the board and after restart.
2. Audition the whole board: open a board on a non-selected switch (and then
   an unassigned board), play through it end-to-end, hear the entire chain;
   change a control and hear it immediately; leaving the board (or Edit)
   returns to the Live switch routing without changing `.state.selected` or
   any `/v/<slot>` volume. Change a control on a board not on the edit bus; it
   is saved but not heard until that board is put on the bus or its switch is
   pressed; then it is.
3. Create 3 more boards than there are switches (e.g. 7 boards on the 4-switch
   SINCO); they are all listed on the Boards screen; audition an unassigned one
   on the edit bus and hear it; assign one of the extras to switch 2; it is
   heard immediately if switch 2 is selected and on the next press otherwise;
   its plugins were not instantiated before assignment; after an audition
   they are released when the board leaves the bus and is not on any switch.
4. Add a second plugin to switch 2's board; hear the chain change without a
   click or drop-out beyond the short fade; with no audio playing confirm
   current draw stays comfortable (host add latency). Remove it again; switch
   2's volume and `.state` entry are unchanged.
5. Reorder two plugins in a board; audio order changes correctly and matches
   after restart.
6. Reassign boards between switches 1 and 2; foot switch 2 now activates the
   board that was on switch 1; `.state.selected`, the card `ACTIVE` and the
   mixer channel stay on switch numbers, never follow the board.
7. Save, rename, duplicate and delete a board; delete one that is assigned to
   a switch and confirm it asks; restart the GUI, confirm `switches.json`,
   `boards/`, `.names`, `pedal_N`, `Initialise` and the running chain agree.
8. Swap `pedal.cfg` for a 2-switch and an 8-switch variant (or point the
   config at more `j LV2 n pedal_n` lines) and restart: the Pedals screen
   shows 2 / 8 rows, `pedal_N` files exist for exactly those slots, and
   assigning a board to the new switch works without code changes.
9. Import a mod-ui board (including one with parallel pipes and a state
   resource) — it is listed with its warnings, assigned to the switch named
   in `pedal.cfg`, and plays identically.
10. Failure paths: unplug/hang mod-host (or point at a dead port) → the editor
    shows "host unavailable" and does not lose saved boards; add a URI that
    fails to instantiate → everything stays as before, with the host's error
    message on screen.
11. Touch stress: 56 px targets at screen edges, drag sliders with the finger
    leaving the row, scroll a long control list while a slider is captured.
12. Tapping the existing EDIT route with the editor feature switched off still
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
- **Audition path for unassigned boards**: the edit bus adds one input channel
  to `qzn3t_mixer` (or reuses the selected switch's input). Confirm whether the
  PoD patch accepts an extra input channel without rebuilding it; if not, the
  reuse-selected-switch variant is the fallback (then only the selected
  switch's capture/mixer pipes carry the audition, and switching the bus is a
  disconnect/reconnect of those pipes via the fade transaction).
- **Switch count**: the pedal has as many switch slots as it has buttons
  (today 4 on the SINCO). The editor and data model take the count from the
  pedal config (`pedal.cfg` / `pedal_N`), so a different or larger pedal works
  without code changes; what must be kept in mind is the mixer side
  (`qzn3t_mixer` channel per switch, OSC `/v/<slot>`) and that `jack_midi`'s
  MIDI Program Change byte equals the slot number. Arbitrary *board* counts
  have no such constraint; the number of instantiated plugins does grow with
  the number of *assigned* switches (all assigned boards are hosted at once),
  so a pedal with many switches has CPU cost to measure.
