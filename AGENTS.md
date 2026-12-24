# 120Pedal — notes for the next agent session

(Mainly about the local LV2 editor, which is the part under debug.  Keep this
file current when behaviour changes.)

## Layout

- `gui/` — `qzn3t-gui` (Rust, SDL via `gui/simple`).  Release binary
  `gui/target/release/qzn3t-gui`; it is what `120pedal-gui.service` runs
  (`gui/run.sh` → `qzn3t-gui -c gui/qzn3t_mod_ui.sh -x 1280 -y 640`).
- `gui/src/editor.rs` — the editor **overlay UI** (screens: `Screen::Pedals`,
  `Boards`, `Browse { board }`, `Controls { board, plugin }`, `Prompt`,
  `PickBoard { slot }`, `PickColour { board }`).  It draws the state and calls
  `EditorState` actions; it never talks to the host itself.
- `gui/src/lv2/mod.rs` — `EditorState`: draft (`boards`, `assignment`,
  `edit_bus`), `saved_*` (on disk), `undo`, `committed` host state
  (`plan::HostState`), transaction runner + rollback, **edit bus** (audition).
  Public actions: `add_plugin`, `remove_plugin`, `reorder_plugin`,
  `set_param`, `reset_param`, `audition`, `open_controls`, `set_selected_slot`,
  `assign`, `new_board`, `rename_board`, `recolour_board`, `duplicate_board`,
  `delete_board`, `save`, `undo`, `discard_draft`, `close`.
  `poll()` must be called every frame (the overlay's `Widget::update` does).
- `gui/src/lv2/plan.rs` — pure planner `target_state(...) -> (TargetState,
  Vec<Op>)`; no I/O.  `Op` = Add/Remove/Connect/Disconnect.  Tests cover 2/4/8
  switches, reorder/remove, bus audition/release, explicit pipes.
- `gui/src/lv2/mod_host.rs` — `mod-host` TCP client.  **Each request opens a
  short-lived connection** (mod-host accepts only one client at a time and
  blocks in `accept()` otherwise), NUL-terminated, parses `resp <n> [value]`
  (and bare negative codes).  `HostWorker` runs requests on a thread for
  param_set/get.  Errors → human text (`error_text()`).
- `gui/src/lv2/catalogue.rs` — `Catalogue`, `CataloguePlugin`, `Port`
  (min/max/default/integer/toggled/logarithmic/units), `Port::pos_to_value` /
  `value_to_pos` / `clamp`, `CatalogueLoader` (cache → background scan).
- `gui/src/lv2/lilv_shim.c` — C program built by `gui/build.rs` (needs
  `pkg-config lilv-0`) into `gui/target/{debug,release}/lv2-catalogue`;
  `catalogue::helper_path()` finds it next to the exe (or
  `$QZN3T_LV2_CATALOGUE`).  Cache: `~/.cache/120pedal/lv2-catalogue.json`
  (override `$QZN3T_CACHE_DIR`).
- `gui/src/main.rs` — wiring: CLI args, `EditorOverlay`, `ModeToggle`
  (`controls.rs`) has three segments LIVE | EDIT | WEB.  EDIT sets
  `editor_flag` when `!args.mod_ui` (audio is not restarted; overlay on the
  running host); WEB runs the mode command with argument `web`
  (`examples/mod-ui` → `modep-mod-ui`) and sets `web_flag`; the Web overlay
  (`web_mode.rs`) shows mod-ui's data and its LIVE button sets
  `live_request`/`live_flag` which the toggle turns into a `true` command.
  `--mod-ui` restores the old `qzn3t_mod_ui.sh` path for EDIT.
  Main-screen card names/colours come from `switches.json` + `boards/`
  (`editor::names_from_boards`) when boards exist, else `.names`.
- `pedal_state/src/boards.rs` — `Board`, `Plugin`, `Pipe`, `SwitchAssignment`,
  `load_boards/save_board/load_assignment/save_assignment`, `pedal_cfg_slots`
  (from `midi_driver/examples/pedal.cfg` or `$QZN3T_PEDAL_CFG`), `import_ttl`
  (mod-ui `.ttl` → `Board` + warnings), `emit_files` /
  `write_generated_files` (Initialise, `pedal_<N>`, `.names`).
  `SLOT_STRIDE = 8`: switch N's chain instance numbers start at
  `(N-1)*8+1`.
- `gui/src/web_mode.rs` — Web-mode overlay: polls `/proc` (mod-ui/mod-host
  running), `/var/modep/pedalboards/*.pedalboard/<name>.ttl` (MOD board
  `.ttl`: `<effect_N>` blocks with `lv2:prototype`, `pedal:instanceNumber`,
  and `<effect_N/SYMBOL>` blocks with `ingen:value`; older ingen graph
  `.ttl` too), and mod-host `pedalboard`/`preset` for the loaded board;
  `--web` / `--mod-ui-pedalboards DIR` / `$MOD_UI_PEDALBOARDS_DIR` for
  screenshots/tests.  `gui/qzn3t_mod_ui.sh` accepts `true|false|web`.
- `lv2-sets/` — CLI: `check`, `emit`, `write`, `import <ttl> [--name N]
  [--slot S]`, `emit-pedal-cfg`, `ls`.
- `qzn3t_mixer_8_1.pd` + `qzn3t_mixer_8_1_internal.pd` — mixer with inputs
  1..8 (switch channels, OSC `/v/N`) and input **9 = edit bus** (fixed gain 1,
  no OSC).  `examples/qzn3t` starts it with `-inchannels 9` *before*
  `cfgEffects` so the bus channel exists.
- `plans/local-lv2-editor-plan.md` — the design record (D1–D7, phases,
  manual test checklist).  Status line says implemented; Pi pass pending.
- `PEDALS/` is git-ignored (runtime).  On this Pi it holds `boards/` (starter:
  Overdrive, Overdrive Delay, Delay), `switches.json` (1 Overdrive, 2 Overdrive
  Delay, 3 Delay, 4 Overdrive), `.state` (`selected: 1`), `.settings`, and the
  `cfgEffects` outputs.  `cfgEffects` skips `boards/` and `switches.json` when
  cleaning.

## Running / restarting on the Pi

- `systemctl --user restart 120pedal-gui.service` restarts the GUI; at start
  it runs `gui/qzn3t_mod_ui.sh true` → `examples/qzn3t`: stops the systemd
  `modep-mod-host`, kills `mod-host` and `pd`, starts `mod-host -p 5555`
  (from `~/mod-host`, i.e. the repo's `mod-host/`), starts the 9-input mixer,
  runs `cfgEffects midi_driver/examples/pedal.cfg`, starts `examples/sinco_pedal`
  (read_midi | translate_midi | jack_midi).  The systemd `modep-mod-host`
  service (port 5555, `-n`) must not be running at the same time.
- Rebuild first: `cd gui && cargo build --release` (also rebuilds the
  `lv2-catalogue` helper).  Debug stack: `cd gui && cargo build` then
  `gui/target/debug/qzn3t-gui`.
- Logs: `journalctl --user -u 120pedal-gui.service -n 100 --no-pager` (the GUI's
  stderr + `DBG`/`Error qzn3t_gui` lines go to tag `qzn3t`).  Editor messages
  are logged as `DBG editor: …` / `Error editor: …`.
- `jack_lsp -c` to inspect connections (look for `qzn3t_mixer:input_1..9`,
  `effect_N:*`, `system:capture_1`).
- Headless screenshots (no display needed):
  `SDL_VIDEODRIVER=dummy SDL_RENDER_DRIVER=software QZN3T_PEDALS_DIR=$PWD/PEDALS
  gui/target/debug/qzn3t-gui -c /bin/true -x 1280 -y 640 --screenshot out.bmp
  [--edit | --edit-boards | --edit-browse <board> | --edit-controls <board>.<idx>]
  [--catalogue fixture.json] [--click x,y ...]`.  Convert with `convert out.bmp out.png`.
  `--catalogue` skips the scan (fixture: `{"plugins":[CataloguePlugin...]}`;
  a real scan output can be made with `gui/target/release/lv2-catalogue > cat.json`).

## How the editor is supposed to behave (quick reference)

- Edit bus: `audition(board)` puts a board on `system:capture_1 → effect_<first>:in`
  and `effect_<last>:out → qzn3t_mixer:input_9`.  If the board is assigned to a
  switch its instances are shared (nothing added); if unassigned it is loaded
  on private instances above all others and removed when it leaves the bus.
  Audition never changes `.state` or switch routes.  Opening Controls calls
  `open_controls` which also puts the board on the bus (so it is heard).
- Parameter change: `set_param` stores the value in the draft and, when the
  board is audible (on the bus), sends `param_set <instance> <symbol> <value>`
  to the running instance (30 ms throttle during drag, forced at press/release
  and on reset).  If the board is not on the bus nothing is sent.
- Structure change (`add/remove/reorder/assign/delete/board change`): the
  overlay calls the `EditorState` action → draft changes → `transact(undo)`
  computes `plan::target_state` from the **committed** host state →
  runs ops on a worker thread → on Ok the committed state/draft are updated,
  on failure the done ops are rolled back (`rollback_applied`), the draft
  reverts to `last_committed` (or saved), status `Failed(msg)`, toast
  "Edit failed: …".  Host unreachable → `Unavailable`, toast "mod-host
  unavailable".
- Instance numbers: unchanged plugin at the same (slot, index) keeps its old
  instance number; a changed/new plugin takes its slot's historical number
  `(slot-1)*8+1+i` only if no old instance holds it, otherwise a fresh number
  above the highest old one (adds happen before removes).
- `selected_slot` is read from `.state` at load; the editor does not watch
  `.state` afterwards (if the foot switch is pressed while the editor is open,
  a new `set_selected_slot` may be needed — a known gap to consider).
- `SAVE` writes `boards/*.json`, `switches.json`, and regenerates `Initialise`,
  `pedal_<N>`, `.names`.  `BACK` on Pedals with dirty draft asks
  Save / Discard / Cancel; closing takes the edit bus off and discards.
  `UNDO` is one step (the committed draft before the last change).
- Known state / things to debug:
  - The **start-up path still runs `cfgEffects`** from mod-ui boards
    (`/var/modep/pedalboards/pedal_N.pedalboard`); it does not yet use
    `switches.json` + `boards/` (`lv2-sets write`).  So on a fresh start
    mod-host's instance numbers come from `cfgEffects` (slot 2 is the mono
    `chorus` in `pedal.cfg`), while the editor's committed state assumes
    `initial_host_state` from the generator (slot 2 = Overdrive Delay on
    instances 9..12).  Until start-up uses the generator, the first
    structure edit from the editor renumbers/loads things; the editor's
    "selected slot" route bookkeeping may disagree with jack_midi's actual
    connections.  **This is the first thing to fix or to be aware of while
    debugging.**
  - `editor.rs` press coordinates and paint coordinates must stay in sync
    (helpers `pedal_rows`, `pedals_list`, `board_list`, `control_rows`,
    `browse_rows`, `browse_search`).  The overlay's pointer hit test is the
    whole window, so the `press_*` functions do the hit testing themselves.
  - The Controls screen scroll drag starts only when the press misses all
    rows; sliders drag horizontally from anywhere in the row.
  - The Browse SEARCH button opens the text prompt (on-screen keyboard);
    the `browse_return` field remembers the board while the prompt is open.
  - When `catalogue.state` is `Idle`/`Scanning`, Browse/Controls show
    "Scanning plugins…"; a failed scan shows its message (`Empty`).
  - Sounds: `qzn3t_mixer` is started with 9 inputs by `examples/qzn3t`; the
    old 4-input patch (`qzn3t_mixer_4_1.pd`) does not have `input_9` and
    audition fails with `resp -205`.

## Tests

- `cd pedal_state && cargo test` (boards model, generator, ttl import)
- `cd gui && cargo test` (plan, mod_host client with a fake host, EditorState
  with fake host, editor geometry, editor flag)
- `cd lv2-sets && cargo build && ./target/debug/lv2-sets --pedals-dir ../PEDALS check`
- `perl -c cfgEffects`
- `pd` sanity of the mixer: `timeout 2 pd -noprefs -nogui -noaudio -stderr
  -path . -open qzn3t_mixer_8_1.pd` (no errors).
