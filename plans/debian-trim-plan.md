# 120Pedal: remove everything that is not here for 120Pedal

> **Status:** executed Dec 2026 — packages A/B/C + autoremove purged, apt cache
> and journal cleaned, caches removed, `midi_driver`/`lv2-sets` rebuilt,
> `hanihi/target` and personal dirs (§4) left in place.  Note: `guitarix-lv2`
> had to be reinstalled (the `/var/modep/lv2/gx_*` entries are symlinks into
> `/usr/lib/lv2`, not copies) and `swh-plugins`/`tap-plugins` marked manual.
> The disk is effectively full: `/` is 57G with **933M free (99 % used)**;
> `/home` 40G, `/usr` 7.2G, `/var` 6.4G (3.8G journal + 1.4G apt cache).
>
> **Keep** = needed to build, run, debug or recover 120Pedal.
> **Remove** = not needed for any of those (even if it is a Debian package).
> **Keep (base)** = not 120Pedal, but the box does not boot or cannot be
> administered without it; optional to drop later.

## 1. What stays

| Tool | On this machine | Keep |
|---|---|---|
| **Hānihi** | `~/hanihi` (source, 25G of which 24G is `target/`), installed binaries `~/.local/bin/hānihi-{cli,analyse,mcp-server-ro,mcp-server-rw}` | source and installed binaries; `hanihi/target/` is rebuildable |
| **OpenCode** | `~/.opencode/bin/opencode` (self-contained Bun binary, 251M), `~/.local/share/opencode` (session store, 679M), `~/.config/opencode`, `~/.cache/opencode` | binary, sessions, config.  OpenCode bundles its own runtime — **do not keep Debian `nodejs`/`npm` for it** |
| **120Pedal** | `~/120Pedal` (2.2G incl. `*/target`), `~/PEDALS` (runtime: `boards/`, `switches.json`, `.state`, `.settings`, generated files), `~/.cache/120pedal` (LV2 scan cache), `~/.pedalboards` | repo source, `PEDALS/`, cache; `*/target` rebuildable |
| **120Pedal runtime** | `jackd2` (`jack.service`), `puredata` + `puredata-core/common/gui` (`pd` for `qzn3t_mixer_8_1.pd`), LV2 set `/var/modep/lv2` (75 dirs, incl. 56 `gx_*` — `LV2_PATH` in `examples/qzn3t`), `swh-plugins`, `tap-plugins`, `lilv-utils`, `liblilv-0-0`/`liblilv-dev`, `libsdl2-dev`/`libsdl2-image-dev` (GUI), `libasound2-dev`, `libjack-jackd2-dev`, `libfftw3-dev`, `libsndfile1-dev`, `liblo-dev`, `libmxml-dev`, `libportmidi-dev`, `libpulse-dev`, `libcairo2-dev`, `libxft-dev`, `libfltk1.3-dev`, `build-essential`/`gcc`/`make`/`cmake`/`meson`/`ninja-build`/`pkg-config`, `~/.cargo` + `~/.rustup` toolchain (the compiler 120Pedal builds with) | `jack.service`, `modep-mod-host.service`, `120pedal-gui.service` (user), the repo and `PEDALS/` |
| **Admin / recovery (keep (base))** | `ssh`, `sudo`, `git`, `systemd`, `NetworkManager`, `wpa_supplicant`, `hostapd`, `dnsmasq` (hotspot), `tmux`, `vim-tiny`, `nano`, `htop`, `strace`, `7zip`, `unzip`, `zip`, `pciutils`, `usbutils`, `alsa-utils`, `python3` + `python3-gpiozero`/`libgpiod`/`rpi-lgpio`/`smbus2`/`spidev`, `tzdata`, `locales`, `man-db`, `libgtk-3-0t64`/`mesa-*` (SDL/GTK dep chain) | small; keeps the box operable and recoverable |
| **Kernel** | running `6.18.34+rpt` image + headers | keep the `6.18.34` pair; one older pair (`6.18.29`) only if you want a rescue entry |

## 2. What goes — Debian packages to purge

Everything below is a `apt-get purge` (configs too).  The simulation in §3
was run against the actual apt state: `0 newly installed, 0 upgraded`, only
`Purg` lines (~795 packages = 169 named + dependency closure, ~3.5G).

### 2.1 Non-120Pedal applications

| Group | Packages | Size |
|---|---|---:|
| Music workstations / editors | `audacity` `audacity-data` `lmms` `lmms-common` `rosegarden` `qtractor` `hydrogen` `hydrogen-data` `hydrogen-doc` `hydrogen-drumkits` `yoshimi` `yoshimi-data` `yoshimi-doc` `zynaddsubfx` `zynaddsubfx-data` `alsaplayer-jack` `alsaplayer-common` `alsaplayer-text` `qjackctl` | ~480 MB |
| Guitarix | `guitarix-lv2` (the 56 `gx_*.lv2` files live in `/var/modep/lv2` and stay usable through `LV2_PATH`; only the Debian app package goes) | 20 MB |
| Video / speech | `mkvtoolnix` `mplayer` `vlc-plugin-base` `vlc-plugin-video-output` `vlc-data` `mpv` (if present) `pocketsphinx-en-us` | ~100 MB |
| Office / KDE / okular | `okular` `okular-data` `okular-doc` `libokular6core3` `sonnet6-plugins` `qml6-module-org-kde-sonnet` `qml6-module-org-kde-kirigamiaddons-formcard` `qml6-module-org-kde-kquickcontrolsaddons` `kaccounts-providers` `kactivitymanagerd` `kded6` `keditbookmarks` `kdeconnect` `kdeconnect-libs` `qml6-module-org-kde-kdeconnect` `systemsettings` `plasma-desktoptheme` `libplasma6` `libplasmaquick6` `kio6` `polkit-kde-agent-1` and the `libkf6*` set (107 packages: archive, auth, bluezqt, bookmarks, breezeicons, codecs, colorscheme, completion, config, contacts, coreaddons, crash, dbusaddons, doctools, globalaccel, guiaddons, i18n, iconthemes, iconwidgets, itemmodels, itemviews, jobwidgets, kcmutils, kio*, modemmanagerqt6, notifications, package, parts, people, prison, pty, pulseaudioqt5, purpose, qqc2desktopstyle, runner, service, solid, sonnet, statusnotifieritem, svg6, textwidgets, threadweaver, wallet, widgetsaddons, windowsystem, xmlgui) | ~105 MB + 103 MB |
| Ruby (only there for a font) | `ruby` `ruby3.3` `ruby-rubygems` `ruby-sdbm` `ruby-csv` `ruby-did-you-mean` `ruby-net-telnet` `ruby-ruby2-keywords` `ruby-webrick` `ruby-xmlrpc` `libruby` `libruby3.3` `rake` `rubygems-integration` | ~37 MB |

### 2.2 Development stacks not used by 120Pedal

| Group | Packages | Size |
|---|---|---:|
| TeX Live / docbook | `texlive` `texlive-base` `texlive-binaries` `texlive-latex-base` `texlive-latex-recommended` `texlive-latex-extra` `texlive-bibtex-extra` `texlive-fonts-recommended` `texlive-pictures` `texlive-science` `texlive-plain-generic` `texlive-extra-utils` `texlive-lang-greek` `texlive-luatex` `texlive-formats-extra` `texlive-xetex` `tex-common` `tex-gyre` `tipa` `lmodern` `preview-latex-style` `dblatex` `dblatex-doc` `docbook` `docbook-dsssl` `docbook-xml` `docbook-xsl` `docbook-utils` `xmlto` `itstool` | ~700 MB |
| Emacs | `emacs-nox` `emacs-common` `emacs-el` `emacs-bin-common` `emacsen-common` (+ user data `~/.emacs*`, 57M) | ~150 MB |
| LilyPond / Guile | `lilypond` `lilypond-data` `lilypond-fonts` `guile-2.2` `guile-2.2-libs` `guile-3.0-libs` | ~120 MB |
| Java | `openjdk-21-jre` `openjdk-21-jre-headless` `default-jre` `default-jre-headless` | ~195 MB |
| Clang / LLVM 19 (only used as the LTO front-end of the *apt* rustc) | `llvm-19` `llvm-19-dev` `llvm-19-linker-tools` `llvm-19-runtime` `llvm-19-tools` `clang-19` `clang-tools-19` `libclang-cpp19` `libclang1-19` `libclang-common-19-dev` `libclang-rt-19-dev` | ~650 MB |
| Node.js / npm + the `node-*` / `libjs-*` / webpack / eslint / babel tree (392 packages) | `nodejs` `nodejs-doc` `npm` `libnode115` `libnode-dev` `webpack` `eslint` `handlebars` `node-*` `libjs-*` + caches `~/.npm`, `~/.cache/pnpm`, `~/.local/share/pnpm` (1.2G), `/usr/local/lib/node_modules/pnpm`, `/usr/local/bin/{pnpm,pnpx}` | ~120 MB + 1.5G cache |
| Apt-packaged Rust (a second toolchain) | `rustc` `cargo` `libstd-rust-dev` `libstd-rust-1.85` `rust-llvm` — 120Pedal builds with rustup (`~/.cargo/bin/cargo`, `~/.rustup/toolchains/stable-*`) | ~420 MB |

### 2.3 Services, firmware, old kernels, debug tools

| Group | Packages | Why |
|---|---|---|
| cloud-init | `cloud-init` `rpi-cloud-init-mods` | unused on this SD image |
| RPi Connect | `rpi-connect-lite` | remote access is via SSH |
| Bluetooth | `bluez` `bluez-firmware` | controller and MIDI pedal are USB |
| Avahi | `avahi-daemon` | mDNS not used |
| Mail | `exim4-base` `exim4-config` `exim4-daemon-light` | running service, local mail only |
| Unused-radio firmware | `firmware-atheros` `firmware-mediatek` `firmware-realtek` `firmware-libertas` | `firmware-brcm80211` stays: that is the Pi's Wi-Fi |
| Old kernels | `linux-image-6.12.75+rpt-rpi-2712` `linux-image-6.12.75+rpt-rpi-v8` `linux-headers-6.18.29+rpt-*` | drop the `6.12` pair; the `6.18.29` header pair only if you don't want a 6.18.29 fallback kernel |
| Debug | `gdb` `linux-perf` | only if you never attach to mod-host |
| Misc | `rsync` `ntfs-3g` `gpm` | optional |

**`raspi-firmware` caveat:** purging `ntfs-3g` also purges `raspi-firmware`
(apt shows it as a dependency).  If you ever update the boot firmware, reinstall
`raspi-firmware` first; or leave `ntfs-3g` in place.

### 2.4 Qt / KDE — before you remove it

Every Qt5/Qt6 package in the list (`libqt5*`, `libqt6*`, `qt6-*`, `qml6-*`,
`qml-module-*`, `qtbase5-dev`, `qttools5-dev`, `qttools5-dev-tools`,
`qttranslations5-l10n`, `libqt5svg5-dev`, `libqt5xmlpatterns5-dev`,
`libqt6test6`, `libvulkan-dev`) is there because an app in §2.1 needs it.
`apt-cache rdepends --installed libqt5core5t64` also lists `libsuil-0-0` (the
lilv LV2-UI host library): `mod-host` and `lv2-catalogue` do not load LV2 UIs,
so losing Qt5 UI support is harmless.  If you want SUIL's Qt5 path kept, remove
`'libqt5*'` from array `A` (~150 MB stays).  `mesa-vulkan-drivers` (69M) is
**not** in the list — it is pulled by `mesa-libgallium` → `libegl-mesa0` →
`libgbm1` → SDL/GTK chain.

## 3. The package list (bash array — keep the quotes on globs)

`apt-get` needs the glob characters to reach it, so the list is a bash array
(`"${A[@]}"` keeps each quoted glob).  **Verified with `apt-get -s purge` on
this machine: A = 306, B = 468, C = 24, total 795 removals, 0 new installs.**

```sh
A=(   # apps, Qt/KDE, ruby — ~800 MB + deps
  audacity audacity-data lmms lmms-common rosegarden qtractor
  hydrogen hydrogen-data hydrogen-doc hydrogen-drumkits
  yoshimi yoshimi-data yoshimi-doc zynaddsubfx zynaddsubfx-data
  alsaplayer-jack alsaplayer-common alsaplayer-text qjackctl guitarix-lv2
  mkvtoolnix mplayer vlc-data vlc-plugin-base vlc-plugin-video-output pocketsphinx-en-us
  okular okular-data okular-doc libokular6core3
  kdeconnect kdeconnect-libs qml6-module-org-kde-kdeconnect
  kio6 'libkf6*' plasma-desktoptheme libplasma6 libplasmaquick6 systemsettings
  kaccounts-providers kactivitymanagerd kded6 keditbookmarks sonnet6-plugins
  qml6-module-org-kde-sonnet qml6-module-org-kde-kirigamiaddons-formcard \
  qml6-module-org-kde-kquickcontrolsaddons polkit-kde-agent-1
  'libqt5*' 'libqt6*' 'qt6-*' 'qml6-*' 'qml-module-*'
  qtbase5-dev qttools5-dev qttools5-dev-tools qttranslations5-l10n
  libqt5svg5-dev libqt5xmlpatterns5-dev libqt6test6 libvulkan-dev
  ruby ruby3.3 ruby-rubygems ruby-sdbm ruby-csv ruby-did-you-mean ruby-net-telnet
  ruby-ruby2-keywords ruby-webrick ruby-xmlrpc libruby libruby3.3 rake rubygems-integration
)
B=(   # tex/emacs/lilypond/java/llvm/node/apt-rust — ~2.2 GB + deps
  texlive texlive-base texlive-binaries texlive-latex-base texlive-latex-recommended
  texlive-latex-extra texlive-bibtex-extra texlive-fonts-recommended texlive-pictures
  texlive-science texlive-plain-generic texlive-extra-utils texlive-lang-greek
  texlive-luatex texlive-formats-extra texlive-xetex tex-common tex-gyre tipa lmodern
  preview-latex-style dblatex dblatex-doc docbook docbook-dsssl docbook-xml docbook-xsl
  docbook-utils xmlto itstool
  emacs-nox emacs-common emacs-el emacs-bin-common emacsen-common
  lilypond lilypond-data lilypond-fonts guile-2.2 guile-2.2-libs guile-3.0-libs
  openjdk-21-jre openjdk-21-jre-headless default-jre default-jre-headless
  llvm-19 llvm-19-dev llvm-19-linker-tools llvm-19-runtime llvm-19-tools
  clang-19 clang-tools-19 libclang-cpp19 libclang1-19 libclang-common-19-dev libclang-rt-19-dev
  nodejs nodejs-doc npm libnode115 libnode-dev webpack eslint handlebars
  'node-*' 'libjs-*'
  rustc cargo libstd-rust-dev libstd-rust-1.85 rust-llvm
)
C=(   # services, firmware, old kernels, debug/misc — ~0.6 GB + deps
  cloud-init rpi-cloud-init-mods rpi-connect-lite bluez bluez-firmware avahi-daemon
  exim4-base exim4-config exim4-daemon-light
  firmware-atheros firmware-mediatek firmware-realtek firmware-libertas
  linux-image-6.12.75+rpt-rpi-2712 linux-image-6.12.75+rpt-rpi-v8
  linux-headers-6.18.29+rpt-rpi-2712 linux-headers-6.18.29+rpt-rpi-v8 linux-headers-6.18.29+rpt-common-rpi
  gdb linux-perf rsync ntfs-3g gpm
)

# 1) simulate each, read the REMOVED list and the "newly installed" line (must be 0):
for P in A B C; do eval "apt-get -s purge \"\${$P[@]}\""; done

# 2) real purge (after reading the simulation output):
for P in A B C; do eval "apt-get purge -y \"\${$P[@]}\""; done
apt-get autoremove --purge -y
```

Notes:
- **Expect `python3-dev` to fall out of B** (apt pulls it in as a leaf of the
  closure); `python3.13-dev`/`libpython3-dev` currently sit in the "will be
  removed" list on reinstall because their version (3.13.5-2) is newer than
  `python3-dev` (3.13.5-1).  It is a dev-header package, harmless to lose; if
  the simulation shows `Inst python3.13-dev` you can leave `python3-dev`
  installed (`apt-mark manual python3-dev` and drop the prompt) or accept the
  reinstall.
- After the purge: `dpkg -l | awk '/^rc/{print $2}' | xargs -r sudo dpkg --purge`.
- `autoremove --purge` takes orphans those apps pulled: fonts (`fonts-lato`,
  `fonts-noto-core` 41M, `fonts-texgyre`, `lmodern`, `fonts-urw-base35`, …),
  `libwxgtk3.2-1t64`, `libfltk1.4-doc`, `libmupdf25.1`, `poppler-data`,
  `libavcodec-dev`/`libavformat-dev` if unused, `vulkan` bits, `python3-typeshed`.
  Check `apt-get -s autoremove` before accepting: it must not name anything in
  the keep list of §1/§6.
- Droppable if you still want mail / cloud-init / rescue kernel / debugger:
  the `exim4-*`, `cloud-init*`, `linux-headers-6.18.29*`, `gdb`/`linux-perf` lines.

## 4. Data, caches and directories to remove

| Path | Size | What |
|---|---:|---|
| `/var/log/journal` | **3.8G** | `sudo journalctl --vacuum-size=100M` (+ add `SystemMaxUse=100M` to `/etc/systemd/journald.conf`) |
| `/var/cache/apt/archives` | **1.3G** | `sudo apt-get clean` |
| `~/.cache/uv` 829M, `~/.cache/pip` 169M, `~/.cache/pnpm` 173M, `~/.local/share/pnpm` 1.2G | 2.4G | Python/Node caches of other projects; `~/.local/share/uv` 89M |
| `~/hanihi/target` | **24G** | Hānihi build output (debug 23G, release 780M); rebuildable |
| `~/120Pedal/*/target` | 1.9G | rebuildable. Rebuild `midi_driver` (`cargo build --release`) and `lv2-sets` before removing if you don't want to rebuild on next start; `lv2-sets` is auto-rebuilt by `examples/qzn3t` when missing |
| `~/.cargo/registry/src` | 1.1G | unpacked crate sources (the 122M `cache/` + 54M `index/` stay so offline builds still work); or `cargo clean` per repo |
| `~/PKD` 4.1G, `~/dirac` 1.4G, `~/stable-audio-3` 909M, `~/qzn3t_src` 581M, `~/qzn3t` 165M, `~/yoshimi` 170M, `~/worik` 138M, `~/novation_lpx` 56M, `~/.chromium-browser-snapshots` 653M, `~/sa3-env`, `~/pd-freeverb`, `~/Guitar_Pedalboard`, `~/Thump`, `~/midi-examples`, `~/Qzn3t_01`, `~/.emacs.d`, `~/.hydrogen`, `~/.lmmsrc.xml`, `~/.yoshimi_history`, `~/.alsaplayer`, `~/.mplayer`, `~/.fltk`, `~/.pdsettings` | ~8.4G | personal/project material not in aid of 120Pedal. **Ask before deleting personal files**; `qzn3t`/`qzn3t_src` are 120Pedal's predecessor — archive rather than delete |
| `~/sas_20260730` 1.3G, `~/Ciggarette.wav` 29M, `~/test*.pd`, `~/1.0`, `~/1`, `~/s`, `~/build`, `~/Hand`, `~/Documents`, `~/screenshots`, `~/.debug` | ~1.4G | experiments |
| `~/.opencode` 251M, `~/.local/share/opencode` 679M | **keep** | OpenCode itself; its `shell/` (586M) and `snapshot/` (40M) are prunable session state, not the binary |

## 5. 120Pedal's own dead bits (optional tidy)

- `examples/qzn3t` still stops `modep-mod-ui`/`modep-mod-host` and
  `examples/mod-ui` restarts `modep-mod-ui.service`.  **Fixed Dec 26 2026:**
  the dead `modep-mod-ui.service` (`/tmp/modui-env`, deleted by the trim) was
  replaced by `tools/pedal-web/mod-ui` — a standard-library Python web
  editor that reads/writes the same `PEDALS/boards/*.json` + `switches.json`
  as the local editor, regenerates with `lv2-sets write`, and applies live
  edits to mod-host with the planner from `gui/src/lv2/plan.rs`
  (`tools/pedal-web/install.sh` installs the unit).  `modep-mod-host.service`
  stays disabled (it uses `LV2_PATH=/usr/lib/lv2`; qzn3t starts mod-host
  itself with `/var/modep/lv2`).
  **Update Dec 27 2026:** the real mod-ui is back as the `mod-ui/` git
  submodule and `modep-mod-ui.service` now runs the bridge
  `tools/mod-ui/start.sh` → `tools/mod-ui/mod-ui-bridge.py` (installed by
  `tools/mod-ui/install.sh`), with its venv + `libmod_utils.so` built by
  `tools/mod-ui/setup.sh` from the offline wheelhouse
  `~/.cache/120pedal/mod-ui-wheels` (venv `~/.local/share/mod-ui-env`, outside
  the repo; the only Debian additions are `python3-dev python3-venv` —
  `debian-packages`).  `tools/pedal-web/mod-ui` stays as the fallback editor
  when the submodule/venv is not ready.  See
  `plans/mod-ui-submodule-plan.md`.
- `~/.config/systemd/user/qzn3t-ui.service` (+`~`) and `~/.local/bin/qzn3t_ui`,
  `qzn3t_ui_bak` are the old UI, not enabled.

## 6. Expected result and do-not-touch

| | Now | After purge | After data cleanup |
|---|---:|---:|---:|
| Debian packages | 2288 (~6.9G) | ~1050 (~3.2G) | — |
| `/var` | 6.4G | ~1.5G | ~0.2G |
| `/home` | 40G | 40G | ~6G |
| Free on `/` | **933M** | ~4G | **~45G** |

**Do not remove:** `jackd2`/`jack-example-tools`, `puredata` + `puredata-core/common/gui`,
`lilv-utils`, `liblilv-0-0`/`liblilv-dev`, `libsdl2-*`, `libasound2-dev`,
`libjack-jackd2-dev`, `libfftw3-dev`, `swh-plugins`, `tap-plugins`, the
`build-essential` chain, `git`, `ssh`, `sudo`, `NetworkManager`, `wpa_supplicant`/
`hostapd`/`dnsmasq`, `python3` + `python3-gpiozero` family, `libgtk-3-0t64` /
`mesa-*` (SDL/GTK dependency chain), `linux-image-6.18.34*` + its headers,
`~/.cargo/bin`, `~/.rustup`, `~/.opencode`, `~/.local/bin/hānihi*`, `~/hanihi`
source, `~/120Pedal`, `~/PEDALS`, `/var/modep/lv2`.

## 7. Order and safety

1. **Snapshot first:** `dpkg-query -W -f='${Package}\n' | sort > ~/pkgs-before.txt`;
   `apt-mark showmanual > ~/manual-before.txt`; back up `~/PEDALS`, `~/.config`,
   `~/.local/share/opencode` (or image the SD card).
2. Simulate `` `apt-get -s purge "${A[@]}"` `` (etc.), confirm `0 newly installed`.
3. Purge A, then B, then C, then `apt-get autoremove --purge -y`.
4. `sudo apt-get clean`, `sudo journalctl --vacuum-size=100M`, `cargo clean`
   (or delete `target/`) in `~/120Pedal/*` and `~/hanihi`, remove caches (§4).
5. Verify: `cd ~/120Pedal/gui && cargo build --release`;
   `systemctl --user restart 120pedal-gui.service`;
   `journalctl --user -u 120pedal-gui.service -n 50 --no-pager`; `jack_lsp -c`;
   `cd ~/120Pedal/lv2-sets && cargo build && ./target/debug/lv2-sets --pedals-dir ../PEDALS check`.
6. Rollback: `sudo apt-get install <pkg>` (sources still in
   `/etc/apt/sources.list.d`), full set in `~/pkgs-before.txt`.
