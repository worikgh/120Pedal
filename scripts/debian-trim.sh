#!/usr/bin/env bash
# debian-trim.sh — implements plans/debian-trim-plan.md ("remove everything that
# is not here for 120Pedal").  Run as root:  sudo scripts/debian-trim.sh
#
# Order follows the plan (§7):
#   1. snapshot package list + manual marks, back up ~/120Pedal/PEDALS, ~/.config, OpenCode sessions
#   2. simulate the purges (A, B, C) and autoremove; abort on "newly installed"
#      packages or if anything in the KEEP set of §1/§6 would be removed
#   3. purge A, B, C, autoremove --purge, dpkg 'rc' leftovers
#   4. apt clean, journal vacuum, caches (§4)
#   5. optional §5 tidy (dead mod-ui units, old qzn3t UI) — asks first
#   6. verify: restart 120pedal-gui.service, check jack connectivity
#
# Options:
#   -n, --dry-run       simulate only; change nothing (safe to run as a user to preview)
#   -y, --yes           no confirmation prompts
#   --user NAME         desktop user whose home is trimmed (default: entry of /home)
#   --keep-kernel       keep the older 6.18.29 rescue kernel + headers
#   --keep-qt           keep Qt5 (SUIL's Qt5 UI path stays, ~150 MB)
#   --keep-debug        keep gdb / linux-perf
#   --keep-optional     keep rsync / ntfs-3g / gpm / exim4 / cloud-init as well
#   --purge-personal    delete the personal/experiment dirs listed in §4
#                       (default: listed only — the plan says "ask before deleting")
#   --remove-targets    delete */target in ~/120Pedal and ~/hanihi (rebuildable)
#   --skip-verify       do not restart the GUI / run checks at the end
#   -h, --help
#
# Re-runnable: each step skips what is already gone.
set -uo pipefail

DRY_RUN=0 ASSUME_YES=0 USER_NAME=""
KEEP_KERNEL=0 KEEP_QT=0 KEEP_DEBUG=0 KEEP_OPTIONAL=0
PURGE_PERSONAL=0 REMOVE_TARGETS=0 SKIP_VERIFY=0

usage() { sed -n '2,32p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }
while [ $# -gt 0 ]; do
  case "$1" in
    -n|--dry-run) DRY_RUN=1 ;;
    -y|--yes) ASSUME_YES=1 ;;
    --user) USER_NAME="${2:?--user needs a name}"; shift ;;
    --keep-kernel) KEEP_KERNEL=1 ;;
    --keep-qt) KEEP_QT=1 ;;
    --keep-debug) KEEP_DEBUG=1 ;;
    --keep-optional) KEEP_OPTIONAL=1 ;;
    --purge-personal) PURGE_PERSONAL=1 ;;
    --remove-targets) REMOVE_TARGETS=1 ;;
    --skip-verify) SKIP_VERIFY=1 ;;
    -h|--help) usage 0 ;;
    *) echo "unknown option: $1" >&2; usage 2 ;;
  esac
  shift
done

AM_ROOT=0; [ "$(id -u)" -eq 0 ] && AM_ROOT=1
if [ "$AM_ROOT" -eq 0 ] && [ "$DRY_RUN" -eq 0 ]; then
  echo "debian-trim: must be run as root (sudo $0); use --dry-run to preview as a user" >&2
  exit 1
fi
# A dry run as a user is only a preview: never prompt, never change anything.
if [ "$AM_ROOT" -eq 0 ]; then ASSUME_YES=1; fi
export DEBIAN_FRONTEND=noninteractive

# Desktop user: --user, else $SUDO_USER, else the first /home entry.
if [ -z "$USER_NAME" ]; then
  for c in "${SUDO_USER:-}" $(ls -1 /home 2>/dev/null); do
    [ -n "$c" ] && id -u "$c" >/dev/null 2>&1 && { USER_NAME="$c"; break; }
  done
fi
if [ -z "$USER_NAME" ] || ! id -u "$USER_NAME" >/dev/null 2>&1; then
  USER_NAME="$(stat -c %U /home/puppy/120Pedal 2>/dev/null || true)"
  [ -n "$USER_NAME" ] && id -u "$USER_NAME" >/dev/null 2>&1 || { echo "debian-trim: cannot find desktop user (use --user NAME)" >&2; exit 1; }
fi
HOME_DIR="$(getent passwd "$USER_NAME" | cut -d: -f6)"
STAMP="$(date +%Y%m%d-%H%M%S)"
LOG="/var/log/debian-trim-$STAMP.log"
[ "$AM_ROOT" -eq 1 ] && [ "$DRY_RUN" -eq 0 ] || LOG="/dev/null"
if [ "$AM_ROOT" -eq 1 ] && [ "$DRY_RUN" -eq 0 ]; then exec > >(tee -a "$LOG") 2>&1; else exec > >(tee -a /dev/null) 2>&1; fi

say()  { printf '\n\033[1m== %s\033[0m\n' "$*"; }
info() { printf '   %s\n' "$*"; }
warn() { printf '   \033[33mWARN:\033[0m %s\n' "$*"; }
die()  { printf '\033[31mERROR:\033[0m %s\n' "$*" >&2; exit 1; }

# Run a command as the desktop user with their login environment (rustup lives
# in ~/.cargo/bin; systemctl --user needs the user's runtime dir + dbus).
as_user() {
  if [ "$(id -u "$USER_NAME")" -eq "$(id -u)" ]; then bash -lc "$*"
  elif command -v runuser >/dev/null 2>&1; then runuser -l "$USER_NAME" -c "$*"
  else su - "$USER_NAME" -c "$*"; fi
}

# Confirm a destructive stage: true in dry-run (it is just reported), --yes
# auto-accepts, no TTY skips it.  The caller checks DRY_RUN before acting.
confirm() {
  if [ "$DRY_RUN" -eq 1 ]; then info "(dry-run) would: $1"; return 0; fi
  if [ "$ASSUME_YES" -eq 1 ]; then info "(yes) $1"; return 0; fi
  if ! [ -t 0 ]; then warn "no TTY to confirm — skipping: $1"; return 1; fi
  local ans=""
  read -r -p "Proceed to $1? [y/N] " ans <>/dev/tty || ans=""
  case "$ans" in y|Y|yes|YES) return 0 ;; *) info "skipped: $1"; return 1 ;; esac
}

# --- package lists (plan §3) ----------------------------------------------
A=(   # apps, Qt/KDE, ruby — ~800 MB + deps
  audacity audacity-data lmms lmms-common rosegarden qtractor
  hydrogen hydrogen-data hydrogen-doc hydrogen-drumkits
  yoshimi yoshimi-data yoshimi-doc zynaddsubfx zynaddsubfx-data
  alsaplayer-jack alsaplayer-common alsaplayer-text qjackctl guitarix-lv2
  mkvtoolnix mplayer vlc-data vlc-plugin-base vlc-plugin-video-output pocketsphinx-en-us mpv
  okular okular-data okular-doc libokular6core3
  kdeconnect kdeconnect-libs qml6-module-org-kde-kdeconnect
  kio6 'libkf6*' plasma-desktoptheme libplasma6 libplasmaquick6 systemsettings
  kaccounts-providers kactivitymanagerd kded6 keditbookmarks sonnet6-plugins
  qml6-module-org-kde-sonnet qml6-module-org-kde-kirigamiaddons-formcard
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
C_OPT_MISC=( gdb linux-perf rsync ntfs-3g gpm )
C_OPT_SVC=( cloud-init rpi-cloud-init-mods exim4-base exim4-config exim4-daemon-light )
C_OPT_KERNEL=( linux-image-6.18.29+rpt-rpi-2712 linux-image-6.18.29+rpt-rpi-v8
  linux-headers-6.18.29+rpt-rpi-2712 linux-headers-6.18.29+rpt-rpi-v8 linux-headers-6.18.29+rpt-common-rpi )
C=(   # services, firmware, old kernels, debug/misc — ~0.6 GB + deps
  rpi-connect-lite bluez bluez-firmware avahi-daemon
  firmware-atheros firmware-mediatek firmware-realtek firmware-libertas
  linux-image-6.12.75+rpt-rpi-2712 linux-image-6.12.75+rpt-rpi-v8
)
[ "$KEEP_DEBUG" -eq 0 ] && C+=( "${C_OPT_MISC[@]}" )
[ "$KEEP_OPTIONAL" -eq 0 ] && C+=( "${C_OPT_SVC[@]}" )
[ "$KEEP_KERNEL" -eq 0 ] && C+=( "${C_OPT_KERNEL[@]}" )
if [ "$KEEP_QT" -eq 1 ]; then
  A=( $(printf '%s\n' "${A[@]}" | grep -vxE 'libqt5\*|qtbase5-dev|qttools5-dev|qttools5-dev-tools|qttranslations5-l10n|libqt5svg5-dev|libqt5xmlpatterns5-dev') )
fi

# --- §1/§6 DO-NOT-REMOVE: guard checked against every purge simulation ----
KEEP_EXACT=(
  jackd2 jack-example-tools jack-tools puredata puredata-core puredata-common puredata-gui
  lilv-utils liblilv-0-0 liblilv-dev swh-plugins tap-plugins
  build-essential gcc g++ make cmake meson ninja-build pkg-config
  git openssh-server openssh-client ssh sudo systemd network-manager
  wpa_supplicant hostapd dnsmasq tmux vim-tiny nano htop strace 7zip unzip zip
  pciutils usbutils alsa-utils python3 python3-gpiozero tzdata locales man-db libgtk-3-0t64
  libasound2-dev libjack-jackd2-dev libfftw3-dev libsndfile1-dev liblo-dev
  libmxml-dev libportmidi-dev libpulse-dev libcairo2-dev libxft-dev libfltk1.3-dev
  libsdl2-dev libsdl2-image-dev
  linux-image-6.18.34+rpt-rpi-2712 linux-image-6.18.34+rpt-rpi-v8
  linux-headers-6.18.34+rpt-common-rpi linux-headers-6.18.34+rpt-rpi-2712 linux-headers-6.18.34+rpt-rpi-v8
)
KEEP_RE='^(libsdl2|mesa-|linux-image-6\.18\.34|linux-headers-6\.18\.34|python3-(gpiozero|libgpiod|rpi-lgpio|smbus2|spidev)|libgpiod[0-9]?|rpi-lgpio|python3-smbus[0-9]*|python3-spidev)$'
[ "$KEEP_KERNEL" -eq 1 ] && KEEP_EXACT+=( "${C_OPT_KERNEL[@]}" )
[ "$KEEP_QT" -eq 1 ] && KEEP_EXACT+=( libsuil-0-0 'libqt5*' )
# Packages the plan allows removing by default; never a keep violation.
ALLOWED=(
  gdb linux-perf rsync ntfs-3g gpm exim4-base exim4-config exim4-daemon-light
  cloud-init rpi-cloud-init-mods linux-headers-6.18.29+rpt-rpi-2712
  linux-headers-6.18.29+rpt-rpi-v8 linux-headers-6.18.29+rpt-common-rpi
  python3-dev python3.13-dev libpython3-dev
  libqt5* libqt6* qt6-* qml6-* qml-module-* qtbase5-dev qttools5-dev qttools5-dev-tools
  qttranslations5-l10n libqt5svg5-dev libqt5xmlpatterns5-dev libqt6test6 libvulkan-dev
  libsuil-0-0
)
is_match() {  # is_match <pkg> <pattern> — exact or apt-style glob
  local p="$1" pat="$2"
  [ "$p" = "$pat" ] && return 0
  case "$pat" in *'*'*) [[ "$p" == $pat ]] && return 0 ;; esac
  return 1
}
is_kept()     { local p="$1" k; for k in "${KEEP_EXACT[@]}"; do is_match "$p" "$k" && return 0; done; [[ "$p" =~ $KEEP_RE ]]; }
is_allowed()  { local p="$1" k; for k in "${ALLOWED[@]}"; do is_match "$p" "$k" && return 0; done; return 1; }

# Parse `apt-get -s` output into SIM_PURGED / SIM_INSTALLED / SIM_SUMMARY.
simulate_apt() {
  local out rc line p
  SIM_PURGED=(); SIM_INSTALLED=(); SIM_SUMMARY=""
  out="$(apt-get -s "$@" 2>&1)"; rc=$?
  if [ $rc -ne 0 ]; then printf '%s\n' "$out" | tail -15 | sed 's/^/      /'; return $rc; fi
  while IFS= read -r line; do
    case "$line" in
      Purg\ *) p="${line#Purg }";  SIM_PURGED+=( "${p%% *}" ) ;;
      Remv\ *) p="${line#Remv }";  SIM_PURGED+=( "${p%% *}" ) ;;
      Inst\ *) p="${line#Inst }";  SIM_INSTALLED+=( "${p%% *}" ) ;;
    esac
    case "$line" in
      *"upgraded,"*"newly installed"*) SIM_SUMMARY="$line" ;;
    esac
  done <<<"$out"
  [ -n "$SIM_SUMMARY" ] || SIM_SUMMARY="$(printf '%s\n' "$out" | grep -E 'upgraded,.*newly installed' | tail -1)"
  return 0
}

# Returns 1 if the simulation is not safe (installs something or removes a keep package).
check_sim() {
  local label="$1" p bad=0
  if [ -n "$SIM_SUMMARY" ]; then info "[$label] $SIM_SUMMARY"; fi
  for p in "${SIM_INSTALLED[@]}"; do
    warn "[$label] would INSTALL: $p"; bad=1
  done
  for p in "${SIM_PURGED[@]}"; do
    if is_kept "$p" && ! is_allowed "$p"; then warn "[$label] KEEP package would be removed: $p"; bad=1; fi
  done
  [ "$bad" -eq 0 ]
}

# Packages of a list that apt actually knows (installed or available); unknown
# names would make apt-get fail the whole invocation.
known_pkgs() {
  local p out=""
  for p in "$@"; do
    if apt-cache policy "$p" 2>/dev/null | grep -qE '(Candidate|Installed): [^ (]' \
       || dpkg-query -W -f='${Status}\n' "$p" 2>/dev/null | grep -q 'ok installed'; then
      out+="$p "
    fi
  done
  printf '%s' "$out"
}

# §4 / remove helpers --------------------------------------------------------
rm_path() {  # root-owned path (only removes inside /usr/local or /etc)
  local p="$1"
  [ -e "$p" ] || [ -L "$p" ] || return 0
  local sz; sz="$(du -sh "$p" 2>/dev/null | cut -f1)"
  [ "$DRY_RUN" -eq 1 ] && { info "(dry-run) rm -rf $p ($sz)"; return 0; }
  info "removing $p ($sz)"
  rm -rf --one-file-system "$p"
}

user_rm_path() {  # path under $HOME_DIR, removed as the user; asks unless --yes
  local p="$1"
  [ -e "$p" ] || [ -L "$p" ] || return 0
  local sz; sz="$(du -sh "$p" 2>/dev/null | cut -f1)"
  if [ "$DRY_RUN" -eq 1 ] || [ "$AM_ROOT" -eq 0 ]; then info "(dry-run) rm -rf $p ($sz)"; return 0; fi
  confirm "remove $p ($sz)" || return 0
  as_user "rm -rf --one-file-system -- '$p'"
}

# ==========================================================================
say "debian-trim — $(date) — user $USER_NAME ($HOME_DIR)"
info "mode: $([ "$DRY_RUN" -eq 1 ] && echo 'dry-run (nothing changed)' || echo 'LIVE')$([ "$ASSUME_YES" -eq 1 ] && echo ', auto-confirm')"
[ -d "$HOME_DIR/120Pedal" ] || warn "repo not found at $HOME_DIR/120Pedal"
[ -d "$HOME_DIR/120Pedal/PEDALS" ]   || warn "$HOME_DIR/120Pedal/PEDALS not found"

# --- §7.1 snapshot + backup ------------------------------------------------
say "1. Snapshot and backup"
if [ "$DRY_RUN" -eq 1 ] || [ "$AM_ROOT" -eq 0 ]; then
  info "(dry-run) would write $HOME_DIR/pkgs-before.txt, $HOME_DIR/manual-before.txt"
  info "(dry-run) would back up ~/120Pedal/PEDALS, ~/.config, ~/.local/share/opencode to ~/.debian-trim-backup/"
else
  dpkg-query -W -f='${Package}\n' | sort > "$HOME_DIR/pkgs-before.txt"
  apt-mark showmanual | sort > "$HOME_DIR/manual-before.txt"
  info "wrote $HOME_DIR/pkgs-before.txt ($(wc -l < "$HOME_DIR/pkgs-before.txt") packages) and manual-before.txt"
  BK="$HOME_DIR/.debian-trim-backup"; mkdir -p "$BK"
  for rel in 120Pedal/PEDALS .config .local/share/opencode; do
    [ -e "$HOME_DIR/$rel" ] || continue
    name="${rel//\//_}"; dst="$BK/$name-$STAMP.tar.gz"; tmp="$dst.part"
    if tar -C "$(dirname "$HOME_DIR/$rel")" -czf "$tmp" "$(basename "$rel")" 2>>"$LOG"; then
      mv "$tmp" "$dst"; info "backed up ~/$rel → $dst ($(du -h "$dst" | cut -f1))"
    else
      warn "backup of ~/$rel failed (disk full?) — partial archive removed"; rm -f "$tmp"
    fi
  done
  chown -R "$USER_NAME": "$BK" "$HOME_DIR/pkgs-before.txt" "$HOME_DIR/manual-before.txt" 2>/dev/null || true
fi

# --- keep the Guitarix LV2 plugins when guitarix-lv2 is purged ------------
# The 56 gx_*.lv2 in /var/modep/lv2 are symlinks into /usr/lib/lv2 (or copies
# placed there); purging guitarix-lv2 deletes /usr/lib/lv2/gx_* and with it
# the plugins.  Replace them with real directories (copies) that survive the
# purge; the originals are kept in /var/modep/lv2/gx_plugins.
# Every gxt* bundle guitarix-lv2 owns, not only gx_*.lv2: the package also
# ships gxts9, gxautowah, gxbooster, gxmetal_amp, gxmetal_head, gxtape,
# gxtape_st, gxtuner, gxechocat, gxtilttone, gxtubedelay, gxtubetremelo,
# gxtubevibrato (no underscore after "gx").  In the first run only gx_*.lv2
# were copied, gxts9.lv2 was left a symlink into /usr/lib/lv2, and purging
# guitarix-lv2 broke slot 1 ("add ...gxts9#ts9sim resp -101").
GXDIR=/var/modep/lv2; GXBAK="$GXDIR/gx_plugins"
protect_guitarix_lv2() {
  [ -d "$GXDIR" ] || { info "no $GXDIR — skipping Guitarix LV2 protection"; return 0; }
  # All files owned by guitarix-lv2 that are LV2 bundles in /usr/lib/lv2.
  local owned p name t
  owned="$(dpkg -L guitarix-lv2 2>/dev/null | grep -E '^/usr/lib/lv2/[^/]+\.lv2/manifest\.ttl$' | sed 's|/manifest.ttl$||' | sort -u)"
  if [ -z "$owned" ]; then
    # package metadata gone: fall back to the filesystem (gx*, gxt*)
    owned="$(shopt -s nullglob; for p in /usr/lib/lv2/gx_*.lv2 /usr/lib/lv2/gxt*.lv2; do [ -d "$p" ] && echo "$p"; done)"
  fi
  if [ -z "$owned" ]; then info "guitarix-lv2 owns no LV2 bundles — nothing to protect"; return 0; fi
  local copied=0 already=0 made=0 bad=0
  local link
  for t in $owned; do
    if [ ! -d "$t" ]; then warn "guitarix-lv2 lists $t but it is missing"; bad=$((bad+1)); continue; fi
    # Entries under /var/modep/lv2 that stand for this bundle: same basename,
    # plus any other symlink pointing at it (e.g. gxautowah.lv2 → /usr/lib/lv2/gxautowah.lv2).
    local entries=( "$GXDIR/$(basename "$t")" )
    for link in "$GXDIR"/*.lv2; do
      [ -L "$link" ] && [ ! -e "$link" ] && [ "$(readlink "$link")" = "$t" ] && entries+=( "$link" )
    done
    local p pn
    for p in "${entries[@]}"; do
      [ -e "$p" ] || [ -L "$p" ] || continue
      pn="$(basename "$p")"
      # already independent: a real dir with its own .so directly inside
      if [ ! -L "$p" ] && [ -f "$p/$pn.so" ]; then already=$((already+1)); continue; fi
      copied=$((copied+1))
      if [ "$DRY_RUN" -eq 1 ] || [ "$AM_ROOT" -eq 0 ]; then continue; fi
      mkdir -p "$GXBAK"
      [ -d "$GXBAK/$pn" ] || cp -a "$t" "$GXBAK/$pn"
      # Replace the entry with a clean copy of the bundle.
      rm -rf -- "$p"
      cp -a "$GXBAK/$pn" "$p"
      chown -R "$USER_NAME": "$p" 2>/dev/null || true
      chmod -R a+rX "$p"
      made=$((made+1))
    done
  done
  if [ "$DRY_RUN" -eq 1 ]; then
    info "(dry-run) would copy ${copied} GX LV2 bundle(s) out of /usr/lib/lv2 ($already already independent)"
  else
    info "GX LV2: ${made} bundle(s) copied to independent dirs, $already already independent; backups in $GXBAK"
  fi
  [ "$bad" -eq 0 ]
}
# Report any /var/modep/lv2/gx* entry whose target is gone (happens if
# guitarix-lv2 was purged before this script copied the bundles out).
check_gx_dangling() {
  local e d=0
  shopt -s nullglob
  for e in "$GXDIR"/gx*.lv2; do
    if [ -L "$e" ] && [ ! -e "$e" ]; then
      warn "dangling LV2 bundle: $e → $(readlink "$e")"; d=$((d+1))
    fi
  done
  shopt -u nullglob
  [ "$d" -eq 0 ] && return 0
  warn "$d GX LV2 bundle(s) broken — reinstall guitarix-lv2 (sudo apt-get install --reinstall guitarix-lv2),"
  warn "then re-run this script to copy them into independent dirs before purging it again"
  return 1
}
if dpkg-query -W -f='${Status}\n' guitarix-lv2 2>/dev/null | grep -q 'ok installed'; then
  # Doing this without a prompt: it is non-destructive (copies out) and
  # without it the purge would destroy the GX LV2 set the runtime needs.
  if ! protect_guitarix_lv2; then
    warn "Guitarix LV2 protection incomplete — not purging guitarix-lv2"
    A=( $(printf '%s\n' "${A[@]}" | grep -vx guitarix-lv2) )
  fi
else
  check_gx_dangling || true
fi

# --- §7.2/§7.3 simulate and purge -----------------------------------------
say "2. Simulate the purge (A, B, C)"
declare -A KNOWN
for g in A B C; do
  kp="$(eval "known_pkgs \"\${$g[@]}\"")"
  KNOWN[$g]="$kp"
  # shellcheck disable=SC2086
  simulate_apt purge -y $kp || { die "apt-get -s purge for group $g failed"; }
  info "group $g: ${#SIM_PURGED[@]} packages would be purged, ${#SIM_INSTALLED[@]} would be installed"
  check_sim "$g" || true
done

# Refuse to purge guitarix-lv2 while any gx*.lv2 entry under /var/modep/lv2
# is a symlink into /usr/lib/lv2 (the purge deletes the target and the runtime
# then fails with "add ...gxts9#ts9sim resp -101").  protect_guitarix_lv2 above
# removes that state; this is the last line of defence.
if dpkg-query -W -f='${Status}\n' guitarix-lv2 2>/dev/null | grep -q 'ok installed'; then
  left=0
  shopt -s nullglob
  for e in "$GXDIR"/gx*.lv2; do
    [ -L "$e" ] && case "$(readlink "$e")" in /usr/lib/lv2/*) left=$((left+1)) ;; esac
  done
  shopt -u nullglob
  if [ "$left" -gt 0 ]; then
    warn "$left GX LV2 bundles still point into /usr/lib/lv2 — not purging guitarix-lv2"
    A=( $(printf '%s\n' "${A[@]}" | grep -vx guitarix-lv2) )
    # re-simulate group A without it
    kp="$(known_pkgs "${A[@]}")"; KNOWN[A]="$kp"
    simulate_apt purge -y $kp || true
    info "group A without guitarix-lv2: ${#SIM_PURGED[@]} packages would be purged"
  fi
fi

say "3. Purge A → B → C, then autoremove"
if [ "$DRY_RUN" -eq 0 ] && [ "$ASSUME_YES" -eq 0 ] && [ -t 0 ]; then
  read -r -p "Start the real purge? [y/N] " ans <>/dev/tty || ans=""
  case "$ans" in y|Y|yes|YES) ;; *) say "Aborted before changing anything."; exit 0 ;; esac
fi
for g in A B C; do
  kp="${KNOWN[$g]}"
  [ -n "$kp" ] || { info "[$g] nothing applicable installed — skip"; continue; }
  # shellcheck disable=SC2086
  if ! simulate_apt purge -y $kp; then warn "[$g] simulation failed — skip"; continue; fi
  if [ "${#SIM_PURGED[@]}" -eq 0 ]; then info "[$g] already purged — skip"; continue; fi
  if ! check_sim "$g"; then warn "[$g] simulation not clean — NOT purging this group"; continue; fi
  confirm "purge group $g (${#SIM_PURGED[@]} packages)" || continue
  if [ "$DRY_RUN" -eq 1 ]; then
    # show a sample of the removal list in the dry run
    info "[$g] first removals: ${SIM_PURGED[*]:0:12} …"
    continue
  fi
  apt-get purge -y -o Dpkg::Options::="--force-confdef" -o Dpkg::Options::="--force-confold" $kp \
    || warn "[$g] apt-get purge returned an error (continuing with next group)"
done

simulate_apt autoremove --purge -y
info "autoremove: ${#SIM_PURGED[@]} packages would be removed, ${#SIM_INSTALLED[@]} installed"
if [ "${#SIM_PURGED[@]}" -eq 0 ]; then info "nothing to autoremove"
elif check_sim "autoremove"; then
  confirm "apt-get autoremove --purge (${#SIM_PURGED[@]} packages)" && [ "$DRY_RUN" -eq 0 ] \
    && apt-get autoremove --purge -y -o Dpkg::Options::="--force-confdef" -o Dpkg::Options::="--force-confold"
else
  warn "autoremove not clean — skipping it"
fi

say "dpkg 'rc' leftovers"
rc_list="$(dpkg -l 2>/dev/null | awk '/^rc/{print $2}')"
if [ -z "$rc_list" ]; then info "none"
elif [ "$DRY_RUN" -eq 1 ]; then info "(dry-run) would dpkg --purge: $(echo $rc_list | wc -w) packages"
else
  confirm "dpkg --purge rc-state packages ($(echo $rc_list | wc -w))" && dpkg --purge $rc_list
fi

# --- §4 apt cache / journal -------------------------------------------------
say "4. apt cache, journal, package-manager caches"
if [ "$DRY_RUN" -eq 1 ]; then info "(dry-run) apt-get clean; journalctl --vacuum-size=100M"
else
  apt-get clean; info "apt-get clean done"
  journalctl --vacuum-size=100M 2>&1 | tail -1
  if ! grep -qE '^[[:space:]]*SystemMaxUse=' /etc/systemd/journald.conf 2>/dev/null; then
    printf '\n[Journal]\nSystemMaxUse=100M\n' >> /etc/systemd/journald.conf
    systemctl restart systemd-journald 2>/dev/null || true
    info "added SystemMaxUse=100M to /etc/systemd/journald.conf"
  else info "SystemMaxUse already set in /etc/systemd/journald.conf"; fi
fi

say "5. Caches and build outputs of $USER_NAME"
for p in "$HOME_DIR/.cache/uv" "$HOME_DIR/.cache/pip" "$HOME_DIR/.cache/pnpm" \
         "$HOME_DIR/.local/share/pnpm" "$HOME_DIR/.local/share/uv" "$HOME_DIR/.npm" \
         "$HOME_DIR/.cargo/registry/src" \
         "$HOME_DIR/.emacs" "$HOME_DIR/.emacs.d"; do
  user_rm_path "$p"
done
# OpenCode's prunable session state, not the binary/sessions themselves (plan §4)
for p in "$HOME_DIR/.opencode/shell" "$HOME_DIR/.opencode/snapshot"; do user_rm_path "$p"; done
rm_path /usr/local/lib/node_modules/pnpm
rm_path /usr/local/bin/pnpm
rm_path /usr/local/bin/pnpx

if [ "$REMOVE_TARGETS" -eq 1 ]; then
  shopt -s nullglob
  targets=( "$HOME_DIR"/120Pedal/*/target "$HOME_DIR/hanihi/target" )
  shopt -u nullglob
  [ "${#targets[@]}" -gt 0 ] || { info "no target/ dirs to remove"; targets=(); }
  # one confirmation for the whole set instead of one per directory
  if [ "${#targets[@]}" -gt 0 ]; then
    total="$(du -sch "${targets[@]}" 2>/dev/null | tail -1 | cut -f1)"
    if [ "$DRY_RUN" -eq 1 ] || [ "$AM_ROOT" -eq 0 ]; then info "(dry-run) rm -rf ${targets[*]} ($total)"
    elif confirm "remove ${#targets[@]} build target dirs ($total)"; then
      as_user "rm -rf --one-file-system -- $(printf '%q ' "${targets[@]}")"
    fi
  fi
else
  info "build outputs kept (rebuildable; --remove-targets deletes them):"
  shopt -s nullglob
  for t in "$HOME_DIR"/120Pedal/*/target "$HOME_DIR/hanihi/target"; do
    [ -d "$t" ] && info "  $t ($(du -sh "$t" 2>/dev/null | cut -f1))"
  done
  shopt -u nullglob
fi

PERSONAL_DIRS=( PKD dirac stable-audio-3 qzn3t_src qzn3t yoshimi worik novation_lpx
  .chromium-browser-snapshots sa3-env pd-freeverb Guitar_Pedalboard Thump midi-examples
  Qzn3t_01 .hydrogen .lmmsrc.xml .yoshimi_history .alsaplayer .mplayer .fltk .pdsettings
  sas_20260730 Ciggarette.wav 1.0 1 s build Hand Documents screenshots .debug )
say "6. Personal / experiment dirs (§4) — $([ "$PURGE_PERSONAL" -eq 1 ] && echo 'DELETE' || echo 'kept')"
if [ "$PURGE_PERSONAL" -eq 1 ]; then
  warn "qzn3t / qzn3t_src are 120Pedal's predecessor: archive rather than delete"
  shopt -s nullglob
  personal=( "${PERSONAL_DIRS[@]/#/$HOME_DIR/}" "$HOME_DIR"/test*.pd )
  shopt -u nullglob
  present=(); for p in "${personal[@]}"; do { [ -e "$p" ] || [ -L "$p" ]; } && present+=( "$p" ); done
  if [ "${#present[@]}" -eq 0 ]; then info "none present"
  elif [ "$DRY_RUN" -eq 1 ] || [ "$AM_ROOT" -eq 0 ]; then
    for p in "${present[@]}"; do user_rm_path "$p"; done
  elif confirm "delete ${#present[@]} personal/experiment paths ($(du -sch "${present[@]}" 2>/dev/null | tail -1 | cut -f1))"; then
    as_user "rm -rf --one-file-system -- $(printf '%q ' "${present[@]}")"
  fi
else
  for d in "${PERSONAL_DIRS[@]}"; do [ -e "$HOME_DIR/$d" ] && info "  kept ~/$d ($(du -sh "$HOME_DIR/$d" 2>/dev/null | cut -f1))"; done
  info "use --purge-personal to delete them (the plan says ask before deleting)"
fi

# --- §5 optional tidy -------------------------------------------------------
say "7. Dead 120Pedal bits (§5)"
UNITS=()
for u in /etc/systemd/system/modep-mod-ui.service /etc/systemd/system/modep-mod-host.service; do
  [ -e "$u" ] && UNITS+=( "$u" )
done
if [ "${#UNITS[@]}" -gt 0 ]; then
  if [ "$DRY_RUN" -eq 1 ] || [ "$AM_ROOT" -eq 0 ]; then
    info "(dry-run) would disable & remove: ${UNITS[*]}"
  elif confirm "disable & remove stale units ${UNITS[*]##*/}"; then
    for u in "${UNITS[@]}"; do systemctl disable --now "$(basename "$u")" 2>/dev/null; rm -f "$u"; done
    systemctl daemon-reload
  fi
fi
TIDY=()
for f in "$HOME_DIR/.config/systemd/user/qzn3t-ui.service" "$HOME_DIR/.config/systemd/user/qzn3t-ui.service~" \
         "$HOME_DIR/.local/bin/qzn3t_ui" "$HOME_DIR/.local/bin/qzn3t_ui_bak"; do
  [ -e "$f" ] && TIDY+=( "$f" )
done
if [ "${#TIDY[@]}" -gt 0 ]; then
  if [ "$DRY_RUN" -eq 1 ] || [ "$AM_ROOT" -eq 0 ]; then
    info "(dry-run) would remove old UI files: ${TIDY[*]}"
  elif confirm "remove old UI files ${TIDY[*]##*/}"; then
    as_user "rm -f -- $(printf '%q ' "${TIDY[@]}")"
  fi
fi

# --- §7.5 verify -------------------------------------------------------------
say "8. Verify"
if [ "$DRY_RUN" -eq 1 ]; then say "Dry run finished — nothing was changed."; exit 0; fi
if [ "$SKIP_VERIFY" -eq 1 ]; then info "verification skipped (--skip-verify)"; else
  # The plan's verify is: cargo build --release in gui, restart the service
  # (examples/qzn3t rebuilds lv2-sets if missing and restarts the audio stack),
  # journal + jack_lsp, and the lv2-sets check.  As the desktop user:
  if [ -d "$HOME_DIR/120Pedal" ]; then
    as_user "cd '$HOME_DIR/120Pedal/gui' && cargo build --release" || warn "gui build failed — see above"
    as_user "systemctl --user restart 120pedal-gui.service" || warn "could not restart 120pedal-gui.service"
    sleep 3
    as_user "journalctl --user -u 120pedal-gui.service -n 30 --no-pager" 2>&1 | tail -30
    as_user "command -v jack_lsp >/dev/null 2>&1 && jack_lsp -c | head -30" 2>&1
    [ -x "$HOME_DIR/120Pedal/lv2-sets/target/debug/lv2-sets" ] && \
      as_user "cd '$HOME_DIR/120Pedal/lv2-sets' && cargo build && ./target/debug/lv2-sets --pedals-dir ../PEDALS check" \
      || info "lv2-sets binary not present yet — examples/qzn3t rebuilds it on start-up"
  fi
fi
say "Done — $(date)"
info "log: $LOG"
info "rollback: sudo apt-get install \$(cat $HOME_DIR/pkgs-before.txt)   (sources in /etc/apt/sources.list.d)"
info "backups: $HOME_DIR/.debian-trim-backup/"
df -h / | tail -1
