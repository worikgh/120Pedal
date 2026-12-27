#!/bin/sh
# Start the WEB-mode editor (run by the `modep-mod-ui` systemd unit).
#
# Uses the real mod-ui (the `mod-ui/` submodule) through the bridge wrapper
# and the Python venv tools/mod-ui/setup.sh prepared, when it is ready.
# Otherwise logs why and runs the stdlib-Python fallback editor
# (tools/pedal-web/mod-ui) with the system python (no venv needed).
#
#   MOD_UI_FORCE_FALLBACK=1  always run the fallback editor
#   MOD_UI_VENV              override the venv path (default ~/.local/share/mod-ui-env)
set -u
HERE=$(dirname "$(realpath "$0")")
REPO=$(dirname "$(dirname "$HERE")")
VENV="${MOD_UI_VENV:-${HOME}/.local/share/mod-ui-env}"
BRIDGE="${HERE}/mod-ui-bridge.py"
FALLBACK="${REPO}/tools/pedal-web/mod-ui"
PORT="${MOD_UI_PORT:-80}"
HOST="${MOD_HOST_ADDR:-127.0.0.1:5555}"
PEDALS="${QZN3T_PEDALS_DIR:-${REPO}/PEDALS}"

export QZN3T_PEDALS_DIR="${PEDALS}"
# the 120Pedal LV2 set (gx_* with their modgui assets) — the unit sets it
# too, this keeps a manual `start.sh` in step
[ -n "${LV2_PATH:-}" ] || export LV2_PATH="/var/modep/lv2"
[ -n "${MOD_UI_STATE_FILE:-}" ] || export MOD_UI_STATE_FILE="${HOME}/.cache/120pedal/mod-ui/state.json"
[ -n "${MOD_DATA_DIR:-}" ] || export MOD_DATA_DIR="${HOME}/.cache/120pedal/mod-ui"
export MOD_HOST_ADDR="${HOST}"
export MOD_UI_PORT="${PORT}"

if [ "${MOD_UI_FORCE_FALLBACK:-0}" != "1" ] && "${HERE}/setup.sh" --check >/dev/null 2>&1; then
    echo "DBG mod-ui: starting the bridged mod-ui (${VENV}, port ${PORT})"
    exec "${VENV}/bin/python" "${BRIDGE}" --port "${PORT}" --bind 0.0.0.0 \
        --pedals-dir "${PEDALS}" --host "${HOST}" --data-dir "${MOD_DATA_DIR}"
fi

REASON=$("${HERE}/setup.sh" --check 2>&1 | tr '\n' ' ')
echo "Warning mod-ui: real mod-ui not ready (${REASON:-setup check failed}); using the fallback editor tools/pedal-web/mod-ui" >&2
exec python3 "${BRIDGE}" --fallback --port "${PORT}" --bind 0.0.0.0 \
    --pedals-dir "${PEDALS}" --host "${HOST}" --data-dir "${MOD_DATA_DIR}"
