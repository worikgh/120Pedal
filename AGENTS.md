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
  (min/max/default/integer/toggled/logarithmic/units/scalePoints),
  `Port::pos_to_value` / `value_to_pos` / `clamp`, `Port::is_enum` /
  `option_label` (named options from `lv2:scalePoint`, e.g. gx_amp's
  `model` "12ax7"…"--", `t_model` "Bassman Style"…"Off", `c_model`
  "4x12"…"Off"), `CatalogueLoader` (cache → background scan).
  `Catalogue.version` = `CACHE_VERSION` (4): a cache without the current
  version is ignored and rescanned (`load_cache()` returns `None`), so a
  stale scan from an older `lv2-catalogue` helper is not trusted.  (2: the
  integer min/max fix below; 3: `scalePoints`, briefly written as
  `scale_points` before the serde rename; 4: re-scan those.)
  `ensure_loaded(false)` leaves an already `Ready` catalogue alone, so
  `EditorOverlay::open()` does not replace a `--catalogue` fixture or a
  finished scan with the on-disk cache.
- `gui/src/lv2/lilv_shim.c` — C program built by `gui/build.rs` (needs
  `pkg-config lilv-0`) into `gui/target/{debug,release}/lv2-catalogue`;
  `catalogue::helper_path()` finds it next to the exe (or
  `$QZN3T_LV2_CATALOGUE`).  Cache: `~/.cache/120pedal/lv2-catalogue.json`
  (override `$QZN3T_CACHE_DIR`).  **Integer port ranges**: `lv2:minimum` /
  `lv2:maximum` / `lv2:default` may be integer literals (`lv2:integer` ports
  such as gx_amp's `model` 0..18, `t_model` 0..26, `c_model` 0..18);
  `lilv_node_is_float` is false for those, so the shim accepts
  `lilv_node_is_int` too and calls `lilv_node_as_float` (accepts both).  The
  old code fell back to max 1 → `model`/`t_model`/`c_model` showed as a 0/1
  stepper instead of the enum.  **Scale points**: each port also carries
  `"scalePoints":[{"value":0,"label":"12ax7"},…]` sorted by value (the
  `lv2:scalePoint` labels mod-ui shows for the enumeration options); the
  Rust field is `scale_points` with `#[serde(rename = "scalePoints")]`.
  `lv2-sets/c/lilv_shim.c` is the same file and was fixed identically (keep
  the two in sync).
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
  running), `PEDALS/boards/*.json` + `switches.json` + `.state` (the 120Pedal
  boards; mod-ui `.ttl` pedalboards only when there are no JSON boards),
  `/var/modep/pedalboards/*.pedalboard/<name>.ttl` (MOD board
  `.ttl`: `<effect_N>` blocks with `lv2:prototype`, `pedal:instanceNumber`,
  and `<effect_N/SYMBOL>` blocks with `ingen:value`; older ingen graph
  `.ttl` too), and mod-host `pedalboard`/`preset` for the loaded board;
  `--web` / `--mod-ui-pedalboards DIR` / `$MOD_UI_PEDALBOARDS_DIR` for
  screenshots/tests.  `gui/qzn3t_mod_ui.sh` accepts `true|false|web`.
- **`mod-ui/` — git submodule** (`https://github.com/worikgh/mod-ui`, pinned
  at `f9123a10`, branch `master`; `f9123a10` is the one local commit on top of
  `4ee3723`: `utils_lilv.cpp` `_get_plugin_info_mini` zeroes `PluginInfo_Mini`
  and `_fill_plugin_info_mini_from_full` copies `iotype` — a modgui without
  screenshot/thumbnail (gxmetal_amp/head) left uninitialised `gui.*` pointers
  that `get_all_plugins`/ctypes strlen'd → SIGSEGV in `/effect/list`, so the
  WEB page could not load; rebuild `mod-ui/utils` after pulling
  (`tools/mod-ui/setup.sh` does it when the .cpp is newer than the .so)).
  WEB mode runs it through the bridge `tools/mod-ui/mod-ui-bridge.py` (which
  imports `mod.webserver` from the submodule and starts it with `webserver.run()`
  on port 80: `server.py` hardcodes 8888).  The bridge redirects mod-ui's
  storage + host access onto the 120Pedal model:
  - `tools/mod-ui/pedalplan.py` — the Python port of `gui/src/lv2/plan.rs`
    (planner, instance allocation, edit-bus audition, selected route
    untouched) + the PEDALS JSON helpers; the fallback editor imports it too.
  - `tools/mod-ui/bridge_ctx.py` — PEDALS board JSON <-> mod-ui bundle
    (mirror bundles under `$MOD_DATA_DIR/pedalboards`, rewritten from the
    JSON before every read), `get_pedalboard_info` structure from JSON
    (`layout` -> canvas x/y, `:bypass` -> `bypassed`), TTL writer (upstream
    `save_state_mainfile` format; readable by modtools/lilv).
  - `tools/mod-ui/mod-ui-bridge.py` — monkey-patches `mod.host.Host`
    (`load`, `init_host`, `save`, `reset`, `add_plugin`, `remove_plugin`,
    `param_set`, `bypass`, `set_position`, `set_pedalboard_size`, the
    instance-id mapping of the command strings) and the webserver handlers
    (`/pedalboard/list`, `remove`, `factorycopy`, `image`, `info` via
    modtools patch; adds `/api/state`, `/api/live` and a small LIVE pill on
    the page).  Behaviour: opening a board (load_bundle) = audition: planner
    puts it on the edit bus (mixer input 9; in **WEB mode** the mixer is not
    running so the audition target is `mod-monitor:in_1` — mod-host's
    monitor, what mod-ui's `/graph/playback_1` maps to, played out of
    `system:playback_1`; `pedalplan.audition_target()` picks by
    `mixer_running()` = `qzn3t_mixer:input_9` in `jack_lsp`; `jack_lsp` exits
    0 with no output for a missing port, look at stdout).  Only the board
    open in the browser is audible in WEB: opening another board disconnects
    the previous one's `effect_last:out → mod-monitor:in_1` (planner
    edit_bus_route) and `Host.web_audition_sweep` (called before the load)
    disconnects any other `effect_N:out → mod-monitor:in_1` /
    `system:capture_1 → effect_N:in` / dry `capture_1 → mod-monitor:in_1`
    left over (the patched `Host.reset` does not send `remove -1`, so
    mod-ui's old `load_pb_connections` connections would otherwise stay);
    opening an assigned board shares the switch chain, an unassigned one
    gets private instances above the planner's numbers, released when
    another board loads/reset.  The selected switch's route (mixer input N)
    is never connected in WEB.  mod-ui's plugin ids (`/graph/effect_<N>`,
    `effect_<id>`) are mapped to the planner's instance numbers; a new
    plugin gets a fresh number above the assigned slots' strides
    (`(slot-1)*8+1..+8`).  Parameter changes / bypass / plugin drags write
    the board JSON (`params`, `layout`; geometry `size`); Save writes the
    JSON (rename keeps the file and updates `switches.json`; "Save as" makes
    a new board and mod-ui edits it) + `lv2-sets write`; the delete button
    (`/pedalboard/remove/`) removes the JSON.  `snapshots.json` /
    `addressings.json` stay in the mirror bundle (not in the JSON); the
    board JSON's additive `layout`/`size` fields round-trip through
    `pedal_state::Board.extras` (kept by the local editor's save).
  - `tools/mod-ui/setup.sh` — idempotent: venv at `~/.local/share/mod-ui-env`
    (`$MOD_UI_VENV`), pip offline from the wheelhouse
    `~/.cache/120pedal/mod-ui-wheels` (`setup.sh --download` once with
    network), `make -C mod-ui/utils` -> `mod-ui/utils/libmod_utils.so`.
    `setup.sh --check` exit 0 when ready.  Python 3.13 needs tornado 4.5.3
    (not 6.x: `gen.Task`/`web.asynchronous`), and `collections.MutableMapping`
    is patched by a `.pth` + `modui_compat.py` in the venv (no submodule file
    is edited; a venv `sitecustomize.py` would be shadowed by Debian's).
  - `tools/mod-ui/start.sh` — the unit's `ExecStart`: runs the bridge with
    the venv python when `setup.sh --check` passes, else logs why and runs
    the fallback editor (`--fallback`, system python).  `MOD_UI_FORCE_FALLBACK=1`
    forces the fallback.
  - `tools/mod-ui/mod-ui.service` + `install.sh` — the `modep-mod-ui` unit
    (User=puppy, `QZN3T_PEDALS_DIR`, `MOD_HOST_ADDR`, `MOD_DATA_DIR`
    `~/.cache/120pedal/mod-ui`, `MOD_UI_STATE_FILE`
    `~/.cache/120pedal/mod-ui/state.json`, `LV2_PATH=/var/modep/lv2`).  Port 80
    as user puppy via `sudo -n sysctl net.ipv4.ip_unprivileged_port_start=80`
    (the bridge sets it when binding fails; `install.sh` replaces the
    `tools/pedal-web` unit).  The bridge writes the state file every second
    (`mod_ui_running`, `mod_host_running`, `fallback`, `open_board`,
    `selected_board`, `boards`), removes it on SIGTERM.
  - `tools/mod-ui/modgui/` + `tools/mod-ui/install-modgui.py` — the modgui
    assets (pedal pictures, knobs, stylesheets, `modgui.ttl`) of the 61
    Guitarix LV2 bundles, from Patchstorage (the plugin cloud MODEP uses:
    `https://patchstorage.com/gxtubescreamer/` → the rpi-aarch64 `.lv2.tar.gz`
    has `modgui/screenshot-*.png` etc.) and the upstream `moddevices/guitarix`
    source (MOD branch for `gxautowah`'s `modguis.ttl` and the JSON-meta
    `gxmetal_amp`/`gxmetal_head`).  Asset bundles are stored deduplicated
    (`common/<sha1>.<ext>`, per-bundle symlinks).  lilv/mod-ui only finds a
    plugin's `modgui:gui` through the plugin's **own bundle** (`manifest.ttl`
    `rdfs:seeAlso <modgui.ttl>`; `modgui:resourcesDirectory` etc. are
    relative to it; a second bundle with the same URI loses to the
    installed one), so `install-modgui.py` copies the files into
    `$LV2_PATH/<bundle>` and adds the `seeAlso` to its `manifest.ttl`
    (idempotent; `--check`; run from `setup.sh` and `examples/mod-ui`).
    The `/var/modep/lv2/gx*.lv2` that were symlinks into `/usr/lib/lv2` were
    copied to real directories (owned by puppy) first, as `debian-trim.sh`
    wants.  Verified: `GET /effect/list` shows `gui.thumbnail` for 62/79
    plugins, `/effect/image/thumbnail.png?uri=…` serves the PNG.
    **Board pictures**: `bridge_ctx.render_screenshot` renders each mirror
    bundle's `screenshot.png`/`thumbnail.png` with mod-ui's own
    `modtools.pedalboard.take_screenshot` (plugin modgui pictures on the
    canvas + cables + hardware connectors, ~0.2–0.5 s) in `write_bundle`
    (and once for old 1×1 colour tiles in `mirror_sync`); the module's
    `get_pedalboard_info`/`get_plugin_info`/`get_plugin_gui` are re-bound to
    the bridge's PEDALS-JSON versions and `lv2_init` is stubbed for the
    render (a second `init()` empties the port cache → "broken plugin
    port" warnings, no cables).  Fallback when the renderer is unavailable:
    `_png_1x1` colour tile.  `info_from_board` hardware `midi_ins`/
    `midi_outs` must be `[]` (a `{"valid": False}` dict makes the renderer
    KeyError on `midi_in['symbol']`).
  - `tools/mod-ui/tests/` — `fake_host.py` (a fake mod-host: concurrent
    connections like mod-host) and `test_bridge.py`: run with
    `LV2_PATH=/var/modep/lv2 ~/.local/share/mod-ui-env/bin/python -m unittest
    discover -s tools/mod-ui/tests -v` (starts the bridge on an ephemeral
    port against a temp PEDALS copy + fake host; nothing touches the system).
- `tools/pedal-web/mod-ui` — the **fallback** web editor (stdlib Python,
  keeps the `modep-mod-ui` unit's old ExecStart): used only when the
  submodule/venv is unavailable (`start.sh` / `mod-ui-bridge.py --fallback`).
  It edits the same `PEDALS/boards/*.json` + `switches.json`, regenerates
  with `lv2-sets write`, and applies live edits to mod-host with
  `tools/mod-ui/pedalplan.py` (planner from `gui/src/lv2/plan.rs`; edit-bus
  audition on mixer input 9, selected route untouched).  Endpoints:
  `/api/state`, `/api/board?name=`, `/api/save_board`, `/api/save_switches`,
  `/api/set_param`, `/api/audition`, `/api/add_plugin`, `/api/remove_plugin`,
  `/api/move_plugin`, `/api/delete_board`, `/api/volume`, `/api/live`.
  `examples/mod-ui` (WEB) stops `mod-host`/`pd`, starts its own mod-host
  (`-p 5555`, `LV2_PATH=/var/modep/lv2`, loads `PEDALS/Initialise` via
  `cfgEffects --generated`), runs `tools/mod-ui/setup.sh` and restarts
  `modep-mod-ui`; the GUI's Web overlay then shows `mod-host ON`, the
  selected board and the 6 PEDALS boards (`gui/src/web_mode.rs` reads the
  bridge state file `$MOD_UI_STATE_FILE` / `~/.cache/120pedal/mod-ui/state.json`
  — `mod_ui_running`, `mod_host_running` (trusted over the process list when
  the bridge is alive), `fallback` (FALLBACK pill), `open_board` as the loaded
  board — and `PEDALS/boards/*.json`; `mod-ui` `.ttl` pedalboards only when
  there are no JSON boards).  `avahi-daemon` was removed by the trim, so
  `120pedal.local` does not resolve — use the IP (`hostname -I`, e.g.
  `http://192.168.1.116/`).
- `mod-host/src/socket.c` (submodule fork, modified) — **concurrent command
  clients**: upstream accepts one client and serves it until disconnect, so
  mod-ui's persistent connection blocked every other client (the GUI's
  queries, the planner, the fallback editor) — 445 CLOSE-WAIT sockets and a
  wedged mod-host were observed.  The patched `socket_run` serves all
  accepted command connections with `select()` (responses go back to
  `msg.sender_id` as before).  The feedback port (5556) accept stays
  non-blocking.
- `lv2-sets/` — CLI: `check`, `emit`, `write`, `import <ttl> [--name N]
  [--slot S]`, `emit-pedal-cfg`, `ls`.
- `jack_midi` reads the slot named by `.state.selected` at start-up and
  connects that pedal's pipes (`run_from(... initial)`), so audio is routed
  after a (re)start without a foot-switch press.  (`midi_driver && cargo test`
  has 3 pre-existing path-dependent failures in `make_table`/`load_configuration`.)
- `qzn3t_mixer_8_1.pd` + `qzn3t_mixer_8_1_internal.pd` — mixer with inputs
  1..8 (switch channels, OSC `/v/N <value>` sets gain = value²) and input
  **9 = edit bus** (same `value²` gain via OSC `/v/9`, sent by the GUI as
  the selected switch's fader volume so auditioning is as loud as the pedal
  on the main screen).  The OSC volume path works by storing the value from
  `list split 1`'s right outlet in a `[f]` (object 99) and, when `sel`
  matches the channel, banging a per-channel `[f]` (objects 100..108) whose
  output feeds `s $0-vK` — before, the value was dropped (only the channel
  number was sent) and `/v/N` did nothing.  The main fader gain is value²
  (0.5 → 0.25); audition used to be unity, hence 4× too loud.  `examples/qzn3t` starts it with `-inchannels 9` *before*
  `cfgEffects` so the bus channel exists.
  **Master/mute path (`/M/<value>`):** after `route v M`, the `M` outlet
  yields a 2-element list (`<value> <value>`); `list trim` does NOT
  collapse it (both elements are floats), so the bare `[float]` that was
  there failed with `float: no method for '0'` and `/M/0` (mute) did
  nothing.  The chain is now `list trim -> list split 1 -> list trim ->
  float -> s $0-Master` (split takes the second element, the value).
  Keep the `list split 1` on the `M` branch.
  **Gain staging (make-up +6 dB):** `value^2` alone made the pedal quiet
  (a 100% fader = unity, 50% = -12 dB).  Each channel's `*~` output now
  passes through a `*~ 2` make-up (objects 111..119; 100% = +6 dB = double
  the old maximum, 50% = 0.5), so the pedal is about twice as loud.  The
  master stays `value^2` (1.0 = unity): the Settings master only trims down
  (0.5 = -12 dB, 0 = mute).
  **VU meter tap:** the summed signal (pre-master, post make-up) and the
  final output (post master) go to `env~ 512` + `snapshot~ 33` banged by a
  33 ms `metro`, packed and sent as OSC `/meter <final_db> <signal_db>`
  (env~ dB, 100 = full scale RMS) to UDP `127.0.0.1:5201`
  (`netsend -u -b`, `connect` on load; the message `meter <host> <port>`
  re-targets it).  The GUI (`gui/src/meter.rs`) listens on 5201 and draws
  the colour-coded VU bar (green/yellow/orange/red with level) in the space
  below the RESTART button, in the same top layer above overlays; it goes
  red with `PEAK` when final or signal reaches full scale (peak hold 1.5 s).
- **"Clean" sound that ignores fader 0 / mute**: if a dry guitar is still
  heard when every software path is silent, it is the audio interface's
  **hardware Direct Monitor** (Scarlett Solo 4th Gen: the Direct Monitor
  button / a Focusrite Control 2 setting), not the software.  Verified on the
  Pi: at fader 0 `qzn3t_mixer:output_1` and `mod-monitor:out_1` are silent
  (recorded via `jack_rec` on those ports: all zeros) while `effect_9:out` /
  `effect_11:out` are hot; the JACK graph has no other path to
  `system:playback_1`.  To silence it, turn Direct Monitor off on the
  interface (or via Focusrite Control 2); the kernel `snd_usb_audio` driver
  here does not expose Direct Monitor as an ALSA control
  (`amixer -c Gen` only shows `MSD Mode`).
- `plans/local-lv2-editor-plan.md` — the design record (D1–D7, phases,
  manual test checklist).  Status line says implemented; Pi pass pending.
- `PEDALS/` is git-ignored (runtime).  On this Pi it holds `boards/` (starter:
  Overdrive, Overdrive Delay, Delay), `switches.json` (1 Overdrive, 2 Overdrive
  Delay, 3 Delay, 4 Overdrive), `.state` (`selected: 1`), `.settings`
  (master, tuner, brightness, `hotspot`, `hotspot_password`), and the
  `cfgEffects` outputs.  `cfgEffects` skips `boards/` and `switches.json` when
  cleaning.

## Header RESTART button (`gui/src/restart.rs`)

- Always-visible **RESTART** button at the right end of the top bar
  (`Layout.restart`, `restart::restart_bounds`).  It is its own
  *pass-through* layer above every overlay (`Scene::add_pass_through_layer`
  in `main.rs`, added last): it paints on top of Live, Editor, Web, Tuner,
  Settings and prompts, but a press only goes to it when it lands inside the
  button; presses elsewhere fall through to the overlay below.  Overlays
  keep the top-right corner clear via `restart::reserved_top_right`
  (`EditorOverlay::top_bar` and the Web overlay's status pills).
- Tapping it restarts the whole of 120Pedal: `systemctl --user restart
  120pedal-gui.service` when the user service is active, else re-execs the
  current binary with its original argv (`CommandExt::exec`, same PID).
  `$QZN3T_RESTART_CMD` overrides the command (`%self%` → current exe; used
  by tests/dev).  Before the worker starts, the Settings overlay is closed
  (`set_open(false)`) so the new process lands on the main screen and the
  overlay's `update` drops any half-open password keyboard.  Button states:
  `RESTART` → `RESTARTING` while the worker runs → `FAILED` for `FAILED_SHOW`
  (5 s) if the command fails.  Distinct from Settings' RESTART MIDI DRIVER
  (below).
- The **VU meter** (`gui/src/meter.rs`, `VuMeter`/`meter_bounds`) sits in the
  space directly below the RESTART button, in the same pass-through layer
  above every overlay.  It binds UDP 5201 (or `--meter-port` /
  `$QZN3T_METER_PORT`) and reads the mixer's `/meter` packets; the bar fill
  and colour follow the final level (green < -18 dBFS, yellow, orange,
  red at -3 dBFS), a white cap is the decaying peak, a blue tick is the
  pre-master signal level, and the whole area flashes red `PEAK` (1.5 s
  hold) when final or signal reaches full scale.  `--screenshot
  --meter-demo final_db,signal_db` shows a sample (env~ dB, 100 = full
  scale) and binds an ephemeral port.  Headless check: `--meter-demo 93,96`
  (orange), `--meter-demo 101,105` (red PEAK).
- Settings master volume stays `value^2` with 1.0 = unity: it only trims
  down (the +6 dB channel make-up lives in the mixer, not the master).
  (which only runs `examples/sinco_pedal`).

## Settings overlay (`gui/src/settings.rs`)

- Master volume, brightness (sysfs backlight), tuner toggle, **Headphones**
  toggle (headphones icon + "Headphones" label), **Hotspot** toggle
  + password, restart MIDI driver, Close.  Settings persist in
  `PEDALS/.settings` (JSON; written 0600 since it holds the hotspot password;
  keys: `master`, `tuner_enabled`, `brightness`, `hotspot`,
  `hotspot_password`, `headphones`).
- **Headphones** (`settings.headphones`, default off): the mixer is mono
  (`qzn3t_mixer:output_1` → `system:playback_1`, wired by `cfgEffects`), so
  with headphones plugged in the sound is only on the left.  The switch adds
  the second channel link `jack_connect qzn3t_mixer:output_1
  system:playback_2` (`HEADPHONES_SOURCE` / `HEADPHONES_SECOND`), and
  `jack_disconnect` when switched off (a disconnect of an absent link —
  "already disconnected?" exit 1 — counts as success).  It runs on a worker
  thread (`set_headphones` / `start_headphones_link`, `headphones_busy`,
  `headphones_error` shown next to the toggle); `$QZN3T_JACK_CONNECT` /
  `$QZN3T_JACK_DISCONNECT` override the programs (tests use fake scripts).
  `apply_saved_headphones()` re-applies `"headphones":true` at start-up
  (after the mode command has started the mixer) and again whenever
  `live_epoch` increments (a Live mode switch restarts the mixer and drops
  the link).  The panel got taller (`0.86` of the screen, max 600 px) to fit
  the extra row.
- Hotspot: SSID is fixed `120Pedal` (`HOTSPOT_SSID`); the WPA2 passphrase is
  `hotspot_password` (8..=63 printable chars, default `120pedal`).  Turning
  it on/off runs on a worker thread (`SettingsState::set_hotspot` →
  `hotspot_command`): `sudo -n nmcli connection modify|add` the NetworkManager
  profile named `120Pedal` (`802-11-wireless.mode ap`, `wlan0`, band bg,
  `ipv4.method shared`) then `sudo -n nmcli -w 30 connection up 120Pedal`;
  off is `sudo -n nmcli -w 30 connection down 120Pedal`.  The toggle reverts
  and `hotspot_error`/`hotspot_ok=false` is shown when nmcli fails.  On
  start-up `apply_saved_hotspot()` re-applies `"hotspot":true`.
  `$QZN3T_NMCLI` overrides the nmcli binary (tests use a fake script; the
  real command is wrapped in `sudo -n` by `SettingsState::run_nmcli`).
- Tap the password line → on-screen keyboard (`password_buf`,
  `PasswordKeyboard`); OK saves via `set_hotspot_password` and restarts the
  AP when it is on.

## Running / restarting on the Pi

- `systemctl --user restart 120pedal-gui.service` restarts the GUI; at start
  it runs `gui/qzn3t_mod_ui.sh true` → `examples/qzn3t`: stops the systemd
  `modep-mod-host`, kills `mod-host` and `pd`, starts `mod-host -p 5555`
  (from `~/mod-host`, i.e. the repo's `mod-host/`), starts the 9-input mixer,
  runs the generator when `PEDALS/boards/` + `PEDALS/switches.json` exist
  (`lv2-sets write` → `Initialise`, `pedal_<N>`, `.names`, `PEDALS/pedal.cfg`;
  then `cfgEffects --generated` applies those files) and only falls back to
  `cfgEffects midi_driver/examples/pedal.cfg` (mod-ui boards) when they do
  not; then starts `examples/sinco_pedal` (read_midi | translate_midi |
  jack_midi — `jack_midi` reads `PEDALS/pedal.cfg` when present).  The
  systemd `modep-mod-host` service (port 5555, `-n`) must not be running at
  the same time.
- `examples/sinco_pedal` `cd`s to the repo root before launching the
  pipeline because `jack_midi` resolves `PEDALS/pedal_<N>` relative to its
  CWD (the restart button runs the script with the GUI's CWD `gui/`; the
  start-up path has the same CWD).  Without the `cd` `jack_midi` dies with
  `Invalid name for PEDAL file: pedal_1`, `translate_midi` panics on the
  broken pipe, and only `read_midi` is left — the pedal does not respond
  after RESTART MIDI DRIVER.  The script kills all three stale pipeline
  processes, then exits 1 if the pipeline is not up (so Settings shows
  Failed when the pedal is still unplugged); `examples/qzn3t` only warns
  when the driver cannot start at boot (pedal absent), leaving mod-host and
  the mixer running so the driver can be started later from Settings.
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
  [--edit-scroll <px>] [--catalogue fixture.json] [--click x,y ...]`.
  Convert with `convert out.bmp out.png`.  `--edit-scroll 9999` scrolls the
  Controls list to its bottom (e.g. `--edit-controls AMP-X.0 --edit-scroll
  9999` shows Treble … HIGHGAIN; add `--click 700,310` to open the Model
  option list).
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
- Live cards' names/colours come from `PEDALS/switches.json` + `boards/`
  (else `.names`); `EffectStrip::refresh_names` re-reads them (500 ms
  throttle, mtime signature of `switches.json`, `.names`, `boards/` and its
  `*.json`) so a board created/assigned/recoloured in the editor shows on
  the main screen after SAVE without restarting the GUI.
- **Board volume**: a board's volume belongs to the *board*, not the switch
  slot.  `Board::volume: Option<f32>` (0.0..=1.0) is stored in
  `PEDALS/boards/<name>.json` and set by the main screen's fader:
  `EffectStrip::write_touched_board_volumes` calls `pedal_state::set_board_volume`
  when the finger lifts (it also syncs every card showing the same board and
  keeps `.state` `choices` in step as the fallback).  At start-up and when
  `boards/`/`switches.json` change, `effects::slot_boards()` maps slot →
  (board, volume) and the fader moves to the board's volume
  (`EffectChannel::set_value` → OSC `/v/N`); `resend_mixer_levels` prefers
  board volumes too.  `EditorState::save` keeps the on-disk volume (the
  editor has no volume UI, so its draft's `volume` may be stale) — do not let
  a SAVE clobber the fader value.  Slots without a board (or a board with
  `volume: null`) use `.state`'s `choices`.
- Instance numbers: unchanged plugin at the same (slot, index) keeps its old
  instance number; a changed/new plugin takes its slot's historical number
  `(slot-1)*8+1+i` only if no old instance holds it, otherwise a fresh number
  above the highest old one (adds happen before removes).
- `selected_slot` is read from `.state` at load and `EditorState::poll`
  also polls `.state` (every 250 ms): a foot-switch change made by
  `jack_midi` is adopted (`adopt_selected_slot`) without sending host ops,
  so the editor's selected route stays in step with the host (otherwise
  structure edits fail with `resp -206`).
- **External (web editor) changes**: the local editor loads `boards/` +
  `switches.json` once at GUI start; `EditorState::poll` →
  `reload_from_disk()` (500 ms throttle, mtime signature of `switches.json`
  + `boards/*.json`) re-reads them when the web editor (mod-ui bridge /
  fallback) deleted/added/assigned boards while the GUI ran — otherwise EDIT
  kept showing a deleted board and the old switch assignment and ASSIGN… did
  not list new boards.  Only when the draft is clean and no transaction is
  in flight (unsaved local edits are never clobbered); `committed` is
  re-derived with `initial_host_state`, draft/saved synced, edit bus/focus
  cleared.  The main screen's card names already follow `.names` /
  `switches.json` (`EffectStrip::refresh_names`); an unassigned switch
  shows `Effect <N>` (fallback in `effects::effect_name`) and is silent.
- `SAVE` writes `boards/*.json`, `switches.json`, and regenerates `Initialise`,
  `pedal_<N>`, `.names`, `pedal.cfg`.  `save_board` overwrites the file that
  already holds the board (matched by the `name` inside the JSON), not by a
  sanitised file stem — `"Overdrive Delay.json"` (space) is not duplicated as
  `Overdrive_Delay.json`.  `BACK` on Pedals with dirty draft asks
  Save / Discard / Cancel; closing takes the edit bus off and discards.
  `UNDO` is one step (the committed draft before the last change).
- Unsaved changes: the top bar shows a **● UNSAVED** pill while the draft is
  dirty (SAVE is filled green); after SAVE a "Saved" toast appears below the
  top bar (toasts are drawn over the screen, after the screen paint).
- Prompt dialogs: `prompt_panel()` returns `(panel, buttons)` with the buttons
  being the **bottom** 64 px (`rest.split_bottom(64)` → `(rest, bottom)` —
  the destructuring order is easy to get wrong); `prompt_keys` lays out
  A-Z, 0-3 in 3 rows of 10 and 4-9 + space + backspace in the last row.
  Cancel/OK of a prompt returns to the screen that opened it (`prompt_return`:
  Boards / PickColour / Browse; Pedals otherwise).
- Boards screen: `selected_board` is the highlighted board (not `state.focus`,
  which is the open Controls plugin).  Tap a row's main area → selects that
  board and puts it on the edit bus (first tap); tapping the selected row
  again opens the Pedals screen.  Row buttons (same split as `paint_boards`:
  right 285 px → AUDITION/STOP 95, RENAME 95, COLOUR 95): AUDITION/STOP
  toggles the edit bus, RENAME opens the text prompt (pre-filled), COLOUR
  opens the colour picker; New / Duplicate / Rename / Delete act on
  `selected_board`.  `NEW` selects the new board and returns to Boards.
  Never shadow the pointer `x/y` with the row position in `press_*`
  (that broke every Boards tap: the row `y` was compared with the row top).
- Known state / things to debug:
  - **Start-up now uses the generator** when `boards/` + `switches.json`
    exist: `examples/qzn3t` runs `lv2-sets write` then `cfgEffects
    --generated`, so mod-host's instances and routes match the editor's
    `initial_host_state` (slot 1 = 1..2, slot 2 = 9..12, slot 3 = 17..18,
    slot 4 = 25..26).  Before this the mod-ui-board `cfgEffects` path left
    the editor's committed state out of step and the first structure edit
    (e.g. ASSIGN a board) failed with `resp -205`.  In the fallback
    (no `boards/`) the old mismatch still applies.
  - `PEDALS/chorus` (mono effect) is no longer used once the generator runs
    (slot 2 is the "Overdrive Delay" board); `cfgEffects --generated` keeps
    whatever files are in `PEDALS/`, so delete a stale `chorus` by hand.
  - `editor.rs` press coordinates and paint coordinates must stay in sync
    (helpers `pedal_rows`, `pedals_list`, `board_list`, `control_rows`,
    `browse_rows`, `browse_search`).  The overlay's pointer hit test is the
    whole window, so the `press_*` functions do the hit testing themselves.
  - Controls screen: **one row per port; the list scrolls** (AMP-X / gx_amp
    has 14 ports, only ~6 rows fit at 1280x640 — Treble, Cabinet, Presence,
    Model, Tonestack Model, Cab Model, HIGHGAIN are below the fold).  There
    is a **scroll thumb on the right edge of the list** (`paint_controls`,
    via `max_scroll`) so the list is visibly scrollable.  The scroll drag
    starts when the press misses all *visible* rows: the label area / side
    margins / gaps / the strip below the last row (the old code did not clip
    hit-testing to the list, so a tap on the clipped strip hit an invisible
    row — e.g. a Treble drag — instead of scrolling; `press_controls` now
    skips rows outside `list` and intersects the row rect with the list).
    `max_scroll` for Controls must add `self.scroll` back when deriving the
    content height from the laid-out row rects (they already have
    `- self.scroll` applied): otherwise the maximum shrinks as the user
    scrolls and the list stops about half way (Tonestack Model / Cab Model /
    HIGHGAIN stayed off-screen).  Sliders drag horizontally from anywhere in
    the (visible) row.  Row types: **toggled** ports (BYPASS, HIGHGAIN) are
    switches (tap flips); **enumerations with scale points** (`Port::is_enum`,
    e.g. gx_amp's Model / Tonestack Model / Cab Model) draw a select box with
    the current option's label (the web front end's name: "12ax7", "Bassman
    Style", "4x12") and a tap opens `Screen::PickOption` (a scrollable list
    of the named options, `press_pick_option` / `paint_pick_option`); the
    Controls scroll offset is kept in `controls_scroll` and restored on
    return (tap an option sets it, BACK returns unchanged).  **Integer ports
    without scale points** are -/+ steppers with step 1; toggles flip on
    press.  The footer AUDITION / STOP button toggles the edit bus
    (`controls_audition_button`, same rect in paint and press).
    `--edit-scroll <px>` (screenshot mode) scrolls the editor list, e.g.
    `--edit-controls AMP-X.0 --edit-scroll 9999` shows the bottom rows.
  - The Browse SEARCH button opens the text prompt (on-screen keyboard);
    the `browse_return` field remembers the board while the prompt is open.
  - When `catalogue.state` is `Idle`/`Scanning`, Browse/Controls show
    "Scanning plugins…"; a failed scan shows its message (`Empty`).
  - Sounds: `qzn3t_mixer` is started with 9 inputs by `examples/qzn3t`; the
    old 4-input patch (`qzn3t_mixer_4_1.pd`) does not have `input_9` and
    audition fails with `resp -205`.  The internal patch must keep
    `#X connect 15 0 13 0;` (`msg 1` → `s $0-Master`): without it the master
    gain is 0 until an OSC `/M/...` arrives and the whole mixer is silent.
    The GUI sends `/M/<value>` (not the literal `/M/{}`).
  - After a mode switch back to LIVE the mixer is restarted by
    `examples/qzn3t`; `ModeToggle::live_epoch` increments and the GUI re-sends
    the `.state` channel volumes and the master volume (`resend_mixer_levels`).

## Tests

- `cd pedal_state && cargo test` (boards model, generator, ttl import;
  `import_ttl_warns_about_parallel_pipes_and_state` is flaky — HashMap order)
- `cd gui && cargo test` (plan, mod_host client with a fake host, EditorState
  with fake host, editor geometry, editor flag, web_mode state file /
  cmdline detection; the web_mode snapshot tests set `MOD_UI_STATE_FILE` /
  `QZN3T_PEDALS_DIR` to temp paths via a test env lock)
- `cd lv2-sets && cargo build --release && ./target/release/lv2-sets check`
- `perl -c cfgEffects`
- bridge: `LV2_PATH=/var/modep/lv2 ~/.local/share/mod-ui-env/bin/python -m
  unittest discover -s tools/mod-ui/tests -v` (27 tests: planner, JSON <->
  mod-ui mapping, live bridge over fake host + temp PEDALS, install-modgui
  manifest merging, screenshot render, WEB audition target)
- `tools/mod-ui/install-modgui.py --check` (all 61 gx bundles have their
  modgui assets next to the installed plugin)
- `tools/mod-ui/setup.sh --check`
- `pd` sanity of the mixer: `timeout 2 pd -noprefs -nogui -noaudio -stderr
  -path . -open qzn3t_mixer_8_1.pd` (no errors).
