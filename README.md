# 120Pedal - MIDI Guitar Pedal Controller 🎸

A system to control simulated guitar pedals using a MIDI foot controller. Designed primarily for Raspberry Pi 4/5, it allows real-time switching of audio effects via Jack audio connections.

![GUI Screenshot](GUI.png)

*The main screen (1280x640 touch screen): LIVE/EDIT toggle, tuner read-out, settings (gear), MUTE, and one card per effect with a drag fader.*

## Key Features
- Real-time audio routing (<100ms latency)
- Supports any  effects simulator with Jack audio I/O
  - Currently only mono effects are fully supported
- LV2 plugin integration via `mod-host` and `mod-ui`
- MIDI controller configuration
- GUI for setting audio levels of each effect
  - Includes  a mute switch

## System Requirements
- [Raspberry Pi](https://www.raspberrypi.com/) 4 or 5 (recommended)
  - This will probably run an any computer using Linux.  It was developed for and on a Raspberry Pi
- Debian 12 ([Patchbox OS](https://blokas.io/patchbox-os/))
  - Patchbox OS comes with the unessential but useful [Modep](https://blokas.io/modep/) software preinstalled.
- Compatible audio interface
- MIDI foot controller

## Installation

### Recommended OS: Patchbox OS
* Download [Patchbox OS](https://blokas.io/patchbox-os/)
* Ensure the sound card is connected before installing the OS
* Place the file `/ssh` on the root partition
* Patchbox OS default user/password is patch/blokaslabs
* Install with these settings:
   - Select no additional modules during installation
   - Configure your audio interface settings
* Post-installation:
```bash
sudo apt update
sudo apt upgrade
sudo apt install modep-mod-ui git curl build-essential
sudo systemctl disable modep-mod-ui  # Prevent mod-ui from auto-starting
```

For getting the Hot Point to work (that you can set up using `patchbox-config`) it may be necessary to do:
```sh
sudo systemctl disable dnsmasq
sudo systemctl stop dnsmasq
```

Optional: Remove Telemetry
---

Patchbox OS includes opt-out telemetry. To remove:
```bash
sudo apt purge blokas-telemetry
```


### Other distributions

To run LV2 simulators an LV2 host is required.  The host [`mod-host`](https://github.com/worikgh/mod-host) is recommended.

It is a sub module of `120Pedal`

It is possible to use Modep, and in particular, `mod-ui`, an Debian-12, (Debian-13 is unknown) but it is not trivial.  Use [this](https://github.com/worikgh/mod-ui/tree/raspberrypi-bookworm) and follow the instructions in the `README.md`.

`mod-ui` will not play nicely with [Patchstorage](https://patchstorage.com/)  and it will not display the nice PNG images of pedals like it will if you install from Patchbox OS, but it is still very useful

### Software Setup

1. Install required packages:

```bash
sudo apt install dnsmasq git hostapd iw jackd2 libasound2-dev \
libjack-jackd2-dev liblilv-dev libreadline-dev libsdl2-dev \
libsdl2-image-dev lv2-dev pkg-config python3.11-dev libipc-run-perl \
libtry-tiny-perl -y
```

2. Install Rust:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.profile
```

## Configuration

### Creating a Desktop shortcut

Create the file: `.local/share/applications/120Pedal.desktop`

Contents
```
[Desktop Entry]
Name=120Pedal GUI
Exec=$HOME/120Pedal/gui/run.sh
Icon=$HOME/120Pedal/gui/120Pedal.svg
Terminal=false
Type=Application
```

Make executable: `chmod a+x ~/.local/share/applications/120Pedal.desktop`

Put on Desktop

```
cp ~/.local/share/applications/120Pedal.desktop ~/Desktop/
chmod +x ~/Desktop/120Pedal.desktop
```

### Auto-login for `patch`

Ensure `patch` is in group `lightdm`: `sudo usermod -aG lightdm patch`

In the `[Seat:*]` part of the file `/etc/lightdm/lightdm.conf` specify `autologin-session` and `autologin-user`

* `autologin-session` is the sessin to run for autologin.  The file must exist in `/usr/share/xsessions/`
  - E.g: `autologin-session=LXDE` implies the file `/usr/share/xsessions/LXDE.desktop` exists
  - You may need to create it.  It can be a link to an existing file
* `auologin-user` is the user that will be logged in automatically

```
[Seat:*]
autologin-session=LXDE
autologin-user=patch
```

`sudo systemctl restart lightdm`

### Auto-starting the GUI
```bash
mkdir -p ~/.config/autostart
cat > ~/.config/autostart/120pedal.desktop <<EOF
[Desktop Entry]
Type=Application
Name=120Pedal
Exec=/bin/bash -c "sleep 5 && \${HOME}/120Pedal/gui/run.sh"
Comment=120Pedal Controller
X-GNOME-Autostart-enabled=true
X-GNOME-Autostart-Delay=10
EOF
chmod +x ~/.config/autostart/120pedal.desktop
```

### Jack Audio Setup

If not using Patchbox OS (that takes care of this):

1. Identify your audio interface:
```bash
aplay -l | grep "Your Interface Name"
```

2. Create `/etc/systemd/system/jackd.service`:
```ini
[Unit]
Description=JACK Audio Connection Kit
After=sound.target

[Service]
ExecStart=/bin/sh -c 'CARD=$(aplay -l | grep -m1 "Your Interface" | cut -d" " -f2 | tr -d ":"); exec /usr/bin/jackd -d alsa -d hw:$CARD -r 48000 -p 128 -n 2'
Restart=always
User=your_username
Group=audio
LimitMEMLOCK=8589934592
LimitRTPRIO=89
Environment="XDG_RUNTIME_DIR=/run/user/$(id -u your_username)"
Environment="JACK_NO_AUDIO_RESERVATION=1"

[Install]
WantedBy=multi-user.target
```

3. Enable Jack:
```bash
sudo systemctl start jackd
sudo systemctl enable jackd
```

### mod-host Setup

Patchbox OS provides a version of `mod-host` but this uses a forked version

```bash
cd
git clone https://github.com/worikgh/mod-host.git
cd mod-host
make
./mod-host -n -p 5555
```

### mod-ui (WEB mode)

The real `mod-ui` (upstream-derived fork `worikgh/mod-ui`) is a git submodule
at `mod-ui/` (pinned at `4ee3723`): `git submodule update --init mod-ui` after
cloning.  It is not run on its own: WEB mode serves it on port 80 through the
bridge `tools/mod-ui/mod-ui-bridge.py`, which edits the 120Pedal
`PEDALS/boards/*.json` + `switches.json` files and drives `mod-host` with the
local editor's planner (see "The three modes" below).  Prepare its Python
venv and `libmod_utils.so` once (and whenever the submodule changes):

```bash
tools/mod-ui/setup.sh            # idempotent: venv ~/.local/share/mod-ui-env + make -C mod-ui/utils
tools/mod-ui/setup.sh --check    # exit 0 when ready
tools/mod-ui/install.sh          # installs/restarts the modep-mod-ui unit
```

The pip packages come from a local wheelhouse
(`~/.cache/120pedal/mod-ui-wheels`, populate once with network:
`tools/mod-ui/setup.sh --download`); after that setup is offline (tornado is
pinned to 4.5.3 and `collections.MutableMapping` is shimmed by the venv's
`.pth` — no submodule file is edited).  Needs `python3-venv`, `python3-dev`,
`liblilv-dev`, `libjack-jackd2-dev`, `libasound2-dev` (`debian-packages` lists
the first two for a freshly trimmed box).

Tapping **WEB** on the Pi runs `examples/mod-ui`: it stops `mod-host`/`pd`,
starts `mod-host -p 5555` with `PEDALS/Initialise`, runs `setup.sh` and
restarts `modep-mod-ui`.  The browser page is `http://<your-pi-ip>/` (**Not
HTTPS**).  If the submodule/venv is not available the bridge logs why and
runs the fallback editor `tools/pedal-web/mod-ui` instead (the overlay shows
a FALLBACK pill).  Top-banner **LIVE** on the page or on the Pi's overlay
returns to the pedals (`examples/qzn3t`).

## Setting Up Pedals

1. Clone the repository:
```bash
cd
git clone https://github.com/worikgh/120Pedal.git --recurse-submodules
cd 120Pedal/gui
cargo build --release
cd ../midi_driver
cargo build --release
```

2. Configure your pedal setups in the `PEDALS/` directory (see [PEDALS/README.md](PEDALS/README.md))

3. For LV2 simulators:
```bash
./getLV2  # Reads mod-ui pedal configurations
./cfgEffects  # Sets up LV2 simulators and Jack connections
```

**TODO: Make some pedals**

**TODO: Making pedals documentation**

## MIDI Pedal Configuration

The MIDI pedal is driven with three components:

1. A reader: `read_midi` that connects to the device and outputs the MIDI data on its STDOUT
2. A translator: `translate_midi` that reads MIDI on its STDIN and writes (translated) MIDI on its STDOUT
3. An actor: `jack_midi` that reads MIDI on its STDIN and sets up Jack audio pipes

### Example: SINCO MIDI Pedal
![SINCO pedal](SINCO.png)

1. **Read MIDI Input**:
```bash
read_midi SINCO
```

2. **Translate MIDI Commands**:
```bash
translate_midi examples/sinco.cfg
```

3. **Control Jack Connections**:
```bash
jack_midi examples/midi_jack.cfg
```

### Pipeline Example
```bash
(export PATH=$PATH:$(pwd)/midi_driver/target/release
read_midi SINCO | translate_midi examples/sinco.cfg | jack_midi examples/sas_house.cfg)
```

## Pedal Configuration Files
Example pedal definition (`PEDALS/lost_world`):
```
system:capture_1 effect_14:in
effect_13:Out1 system:playback_1
```

## Pedal State File (`PEDALS/.state`)

The GUI and the MIDI driver share a small JSON file, `PEDALS/.state`, that records
which effect slot is active and the volume of each slot.  It is **not** in Git
(`PEDALS/*` is ignored); it is created/maintained on the Pi.

Example (four effect slots, slot 2 active, all volumes at 50%):

```json
{"selected":2,"choices":[[1,0.5],[2,0.5],[3,0.5],[4,0.5]]}
```

Fields:

| Field | Meaning |
|-------|---------|
| `selected` | The slot the foot controller last switched in: an integer `1..=255`, or `null` when none is selected.  It must be one of the slot numbers listed in `choices`. |
| `choices` | One `[slot, volume]` pair per effect slot, in the order the cards are shown on screen.  `slot` is an integer `1..=255`, unique within the file; `volume` is a number from `0.0` (silent) to `1.0` (full), e.g. `0.5` = 50%. |

You can edit the file by hand while the GUI is stopped:

1. Stop the GUI: `systemctl --user stop 120pedal-gui`
2. Edit `PEDALS/.state` (keep it as a single line of JSON, or pretty-print it, as long as it is valid JSON)
3. Start the GUI: `systemctl --user start 120pedal-gui`

The GUI checks the file when it starts.  If it is missing, is not valid JSON, or
violates the rules above (empty `choices`, duplicate or zero slots, a volume outside
`0.0..=1.0`, or a `selected` slot that is not in `choices`), the GUI **exits immediately**
with `Cannot start 120Pedal` and the reason written full-screen (and on stderr/systemd
log), for example:

```
Cannot start 120Pedal
State file /home/puppy/120Pedal/PEDALS/.state is not valid:
  - choices[1]: slot 1 appears more than once
  - choices[1]: volume for slot 1 must be between 0.0 and 1.0 (got 2)
  - `selected` is 7 but there is no such slot in `choices` (slots: 1, 2)
```

Fix the file and restart the GUI.

Who writes the file:

- **GUI (`qzn3t-gui`)** — reads it at start-up; writes it when you move a volume
  control (on release) and remembers the active slot.
- **`jack_midi`** — when the foot controller selects a different effect it rewrites
  the file with the new `selected` value, keeping the existing `choices` (volumes)
  from the file.  If it has to create the file it uses one entry per slot from
  `midi_driver/examples/pedal.cfg` (currently slots 1–4, volume `0.5`).
- **You** — by hand, as described above.

Note: the GUI only shows the slots listed in `choices`.  If the file has fewer entries
than there are pedals, fewer volume controls appear; add the missing `[slot, 0.5]` pairs
to get them back.  A fresh template with the four standard slots is in
`examples/PedalState.json`.

When a switch slot holds a board (`PEDALS/switches.json` + `PEDALS/boards/`), the
volume shown and sent for that slot is the board's own `volume` field from
`PEDALS/boards/<name>.json` (when set); moving a fader writes it to the board and
keeps the matching `choices` entry in step as the fallback.  `.state` alone still
drives volumes when there are no boards (`--mod-ui`).

### Effect names and colours (`PEDALS/.names`, optional)

To show real names instead of "Effect 1", "Effect 2", ... on the cards — and
optionally give each slot its own accent colour — create `PEDALS/.names` next to
`.state`:

```json
{"1": {"name": "Chorus"},
 "2": {"name": "Overdrive", "colour": "#e55353"},
 "3": {"name": "Tremolo", "colour": "#7a5cff"},
 "4": {"name": "Delay", "colour": "#e5a53d"}}
```

- Keys are slot numbers as strings (`"1"`..`"255"`); a slot without an entry keeps
  the "Effect N" fallback.
- `name` is required for each entry, 1–24 characters.
- `colour` is optional: `#rrggbb` or `#rrggbbaa`; it tints the slot number, the
  selected card outline, the ACTIVE badge and the fader.  Light colours get dark
  text and dark colours get light text automatically.
- Like `.state`, the file is checked at start-up: a malformed file (bad JSON, a
  key that is not a slot number, an empty/too-long name, a bad colour) stops the
  GUI with the same `Cannot start 120Pedal` screen explaining what to fix.
- The file is not created automatically and is ignored by Git (`PEDALS/*`).

### GUI settings (`PEDALS/.settings`)

The settings overlay (the gear button in the top bar) stores its options in
`PEDALS/.settings`:

```json
{"master":0.8,"tuner_enabled":true,"brightness":60,"hotspot":false,"hotspot_password":"120pedal"}
```

- `master` — master volume `0.0`..`1.0`, sent to the mixer as OSC `/M/<value>`.  The master is a trim (gain = value², `1.0` = unity), so it can only make the pedal quieter: the channel volumes already include a +6 dB make-up (a 100% fader is now twice the old maximum).  A VU meter in the top-right corner (under the RESTART button) shows the final output level and flashes red when peaking.
- `tuner_enabled` — `true`/`false`; when `false` the tuner shows `TUNER OFF` and
  its audio detector is stopped.
- `brightness` — optional screen brightness as a percentage `1`..`100`.  It is
  written to the Linux backlight device (`/sys/class/backlight/*/brightness`,
  on the Pi `panel_backlight@0`, max 31) and re-applied at start-up.  It is never
  allowed below 1% so the screen cannot go completely dark.  Omit it (or delete
  the file) to leave the hardware brightness alone.
- `hotspot` — `true`/`false`; starts the Wi-Fi access point named **`120Pedal`**
  via NetworkManager (`nmcli`, run as `sudo -n nmcli …`) and re-applies it at
  start-up.  The NetworkManager connection profile is called `120Pedal`
  (`802-11-wireless.mode ap`, `wlan0`, `ipv4.method shared`).
- `hotspot_password` — the WPA2 passphrase for that access point: 8..=63
  printable characters.  It defaults to `120pedal`.  Tap the password line in
  Settings to change it with the on-screen keyboard; changing it while the
  hotspot is on restarts the access point with the new passphrase.  The SSID
  is fixed at `120Pedal`.  The `.settings` file is written with mode `0600`
  because it holds the passphrase.

The hotspot row in Settings has the toggle, `SSID 120Pedal`, and the masked
password.  If `nmcli` fails the toggle reverts and the error is shown;
`nmcli` must be installed and the GUI user able to run it as root
(`sudo -n`, which is the default for the `puppy` user).

The brightness control needs write access to the backlight file.  On Raspberry Pi
OS the stock udev rule already gives it to the `video` group, so running the GUI as
a user in `video` (the default `puppy` user is) is enough.  On another system add
`/etc/udev/rules.d/60-backlight.rules`:

```
SUBSYSTEM=="backlight", ACTION=="add", RUN+="/bin/chgrp video /sys%p/brightness", RUN+="/bin/chmod g+w /sys%p/brightness"
```

then `sudo udevadm control --reload-rules && sudo udevadm trigger --subsystem-match=backlight`
and `sudo usermod -aG video <user>`.  If no backlight device exists the row shows
`not available` and the rest of Settings works as usual.

The overlay also has a **RESTART MIDI DRIVER** button, which runs
`examples/sinco_pedal` to restart the `read_midi | translate_midi | jack_midi`
pipeline.  It works regardless of the GUI's working directory (the script
changes to the repository root so `jack_midi` finds `PEDALS/pedal_<N>`),
shows **Failed** if the pipeline does not come up (e.g. the MIDI pedal is not
attached), and can be used after plugging the pedal in when 120Pedal was
started without it.  A missing or malformed `.settings` file is not fatal: the GUI logs a
warning and uses the defaults (`master` 1.0, tuner on).

## Using the GUI

![Settings overlay](gui_settings.png)

*Settings overlay: master volume, tuner switch, restart MIDI driver.*

![Tuner overlay](gui_tuner.png)

*Full-screen tuner overlay: tap the tuner read-out to open, tap anywhere to close.*

- **LIVE / EDIT / WEB** — the selected third is filled in its colour, outlined,
  and the MIDI-driver LED sits beside the LIVE label.  Tapping switches mode
  (running the `-c` command; EDIT opens the local editor overlay instead);
  the button shows `SWITCHING...` then `SWITCH FAILED` if the command fails, and
  reverts.
- **Tuner read-out** — note, octave and cents while a note is playing; the small dot
  to its right is the MIDI-driver status (filled green = running, red ring with a
  cross = stopped).  Tap the read-out for the full-screen tuner.
- **Gear** — opens Settings: master volume (`/M/<value>` to the mixer), screen
  brightness, tuner on/off, the **Hotspot** (`120Pedal`) toggle and password,
  and a button to restart the MIDI driver pipeline.
- **MUTE** — toggles the mixer mute; the speaker icon is crossed out and the
  button is outlined when muted (`MUTED`).
- **Effect cards** — header with slot number, name (from `PEDALS/.names`), and an
  `ACTIVE` badge on the slot the foot controller last selected.  Drag the fader to
  set the volume; the percentage and bar above it update live.  When the slot
  holds a board (`PEDALS/switches.json` + `PEDALS/boards/`), the volume belongs
  to the **board**, not the switch: lifting the finger stores it as `"volume"`
  in `PEDALS/boards/<name>.json`, so the board plays at that volume on every
  switch that holds it (and after a restart).  `.state`'s `choices` stay the
  fallback for slots without a board (the `--mod-ui` path).
- **Headless snapshots** — `qzn3t-gui -c <cmd> -x 1280 -y 640 --pedals-dir <dir>
  --screenshot out.bmp` (with `SDL_VIDEODRIVER=dummy SDL_RENDER_DRIVER=software`)
  writes one frame; `--click x,y`, `--tuner-open`, `--tuner-demo A,4,12` script
  interactions for review.  The editor screens are scripted with `--edit`,
  `--edit-boards`, `--edit-browse <board>`, `--edit-controls <board>.<index>`
  and `--catalogue <catalogue.json>`.

### Local LV2 editor (EDIT)

Tapping **EDIT** opens a full-screen editor overlay on the *running* pedal —
the audio is never stopped and `mod-host` is not restarted:

- **Pedals** — one row per foot switch (as many as the pedal has: 4 on the
  SINCO), showing the board on that switch and its chain of plugins.  Tap a
  chip for its controls, `+ ADD` to browse plugins, `✕` to remove, `◀`/`▶` to
  reorder, **AUDITION** to play the board end-to-end on the edit bus, and
  **ASSIGN…** to pick another board for the switch.  **BOARDS…** lists every
  board (assigned or not).
- **Boards** — create, duplicate, rename, delete and audition any number of
  boards; boards are independent of the switches.
- **Browse** — installed LV2 plugins (from the `lv2-catalogue` helper, cached
  in `~/.cache/120pedal/lv2-catalogue.json`) with type chips and search.
- **Controls** — a touch slider / switch / stepper per LV2 control port, and
  `↺` to reset to the plugin default.  Edits are heard immediately on the
  edit bus (`param_set` to the running instance) and saved to the board on
  **SAVE**.  The footer says whether the board is audible.
- Every structure change (add, remove, replace, reorder, assign, audition) is
  planned as a transaction (`gui/src/lv2/plan.rs`): new instances are added
  first, connections swapped with a short master fade, old instances removed
  last; on a `mod-host` error the change is rolled back and the error shown.
- **SAVE** writes `PEDALS/boards/*.json`, `PEDALS/switches.json` and the
  generated `Initialise`, `pedal_<N>` and `.names`.  The Live cards take their
  names and colours from these files.  `lv2-sets` (in `lv2-sets/`) validates,
  emits and imports (mod-ui `.ttl`) them offline.
- The **edit bus** is mixer input 9 (`qzn3t_mixer_8_1.pd`); it never changes
  `.state` or the foot-switch routing.  `--mod-ui` keeps the old
  `qzn3t_mod_ui.sh` path when EDIT is tapped.
- **Start-up uses these files**: `examples/qzn3t` runs `lv2-sets write`
  (regenerating `Initialise`, `pedal_<N>`, `.names` and `PEDALS/pedal.cfg`
  from `boards/` + `switches.json`) and `cfgEffects --generated` applies them,
  so mod-host's instances match what the editor expects (fallback to the
  mod-ui boards via `cfgEffects <cfg>` when `boards/` does not exist).

### The three modes (LIVE / EDIT / WEB)

The top-bar toggle has three segments:

- **LIVE** — the pedal is running (`examples/qzn3t`): foot switches, volumes,
  tuner, mute.
- **EDIT** — the local touch-screen editor overlay above; the audio keeps
  running (no mode command is run).  Tapping EDIT again reopens the overlay.
- **WEB** — the real **mod-ui** (`mod-ui/` git submodule) in a browser
  (phone/laptop), bridged to the 120Pedal files: `examples/mod-ui` via
  `qzn3t_mod_ui.sh web` stops `mod-host`/`pd`, starts `mod-host` with the
  generated PEDALS files loaded and restarts the `modep-mod-ui` unit.  The
  unit runs `tools/mod-ui/start.sh` → the bridge `tools/mod-ui/mod-ui-bridge.py`
  (port 80): mod-ui's pedalboard list, load, add/remove/drag/parameters and
  Save are redirected onto `PEDALS/boards/*.json` + `switches.json` (+
  `lv2-sets write`), with the planner from the local editor deciding the
  live mod-host instance numbers (selected switch route untouched; an
  unassigned board is auditioned on the mixer's edit bus, input 9).
  Opening a board in mod-ui puts it on the edit bus so it is heard.  The
  Python venv + `mod-ui/utils/libmod_utils.so` are prepared by
  `tools/mod-ui/setup.sh` (wheelhouse `~/.cache/120pedal/mod-ui-wheels`, then
  offline); when that is not available the bridge falls back to the
  stdlib-Python editor `tools/pedal-web/mod-ui`.  While Web mode is active
  the Pi's screen shows a full-screen **Web overlay** (`gui/src/web_mode.rs`)
  with the data a browser user is changing: whether `mod-ui`/`mod-host` are
  running (from the bridge state file `~/.cache/120pedal/mod-ui/state.json`
  and `/proc`), the browser URL (`http://<hostname>/`), the board open in
  mod-ui with its plugin chain (names and control values from
  `PEDALS/boards/*.json`), and every stored PEDALS board.  The overlay polls
  on a background thread every 2 s.  Its **LIVE** button (also a small LIVE
  pill on the mod-ui page) switches back to Live (runs the mode command with
  `true`, i.e. `examples/qzn3t`).

`qzn3t_mod_ui.sh` accepts `true` (Live), `false` (old EDIT → mod-ui) and
`web` (Web).  A `-c` command that does not know `web` (a custom script) can
treat it like `false`; `examples/mod-ui` is what it runs.

- Building needs the C compiler and `pkg-config` with `lilv-0`
  (`liblilv-dev`) for the `lv2-catalogue` helper (built next to `qzn3t-gui`).

## Manually testing on the Pi

Checklist after a GUI change (run on the Pi with the touch screen):

1. **Touch accuracy** — tap near the top and bottom edges of a fader, the mode
   toggle and the MUTE button; the pressed widget is captured, so a drag that
   leaves the fader still follows the finger and a release outside cancels a button.
2. **Rotation** — the 1280x640 landscape screen is rotated on the 720x1280 DSI
   panel; touch positions must match what is drawn at all four corners.
3. **Hot-unplug MIDI** — unplug the MIDI foot controller: the status dot turns to
   the red ring/cross within ~1 s; replug, or use Settings -> RESTART MIDI DRIVER,
   and it returns to green.
4. **External state edit** — while the GUI runs, change `selected` in
   `PEDALS/.state` (or press a foot switch): the ACTIVE badge and outline move;
   an invalid `.state` stops the GUI with the reason on screen.
5. **Bad files at start-up** — stop the GUI, corrupt `PEDALS/.state` or
   `PEDALS/.names`, start it: `Cannot start 120Pedal` with the reason; fix and restart.
6. **Mode toggle (LIVE / EDIT / WEB)** — tap EDIT: the local editor overlay
   opens on the running audio; tap LIVE to close it.  Tap WEB: `mod-ui`
   starts (`mod-host`/`pd` stopped) and the Web overlay shows the browser
   URL, the loaded pedalboard and the stored boards; tap its LIVE button to
   go back to the pedal.  A failing `-c` command shows `SWITCH FAILED` and
   returns to the previous mode.
7. **Settings** — master volume moves the mixer level and persists in
   `PEDALS/.settings`; the brightness slider dims/brightens the panel and the
   value survives a restart; tuner off shows `TUNER OFF` everywhere.
8. **Hotspot** — in Settings tap the **Hotspot** toggle: a Wi-Fi network
   `120Pedal` appears (password shown masked on the row, default `120pedal`);
   tap the password line to change it with the on-screen keyboard; turning
   the toggle off stops the access point; `"hotspot":true` in `.settings`
   starts it again at GUI start-up.

## Troubleshooting
- Ensure Jack is running before starting mod-host
- Verify your audio interface is properly detected
- Check MIDI device permissions
- Use `journalctl --user -u 120pedal-gui -f` to follow the GUI log
  (`run.sh` pipes it to `systemd-cat -t qzn3t`)
- "Cannot start 120Pedal" on screen: the message says what is wrong with
  `PEDALS/.state` or `PEDALS/.names` — see
  [Pedal State File](#pedal-state-file-pedalsstate)

## Non-LV2 Effects

### Mono Effects

In the directory `mono/`
See the [README](mono/README.md) in that file for description of how they work


### Pure Data

* Sub module: `basic-pure-data-audio-effects`

## Backing up

**Incomplete section**

To back up the state of 120Pedal

* Modep: `tar cfz /tmp/modep.tgz /var/modep/`
* 120Pedal: `tar cfz /tmp/pedals.tgz /home/patch/120Pedal/PEDALS/`

Copy the files `/tmp/modep.tgz` and `/tmp/pedals.tgz` to a safe place
