#!/bin/sh
# Prepare the mod-ui Python venv + `libmod_utils.so` for the WEB mode server.
#
# Idempotent: safe to run from examples/mod-ui on every WEB tap and by hand.
#
#   tools/mod-ui/setup.sh           install / repair everything
#   tools/mod-ui/setup.sh --check   only check; exit 0 when everything is ready,
#                                   exit 1 and print what is missing
#
# What it does (see plans/mod-ui-submodule-plan.md, Phase 1):
#   1. venv in ${MOD_UI_VENV:-~/.local/share/mod-ui-env} (outside the repo)
#   2. pip installs the mod-ui requirements OFFLINE from the wheelhouse in
#      ${MOD_UI_WHEELHOUSE:-~/.cache/120pedal/mod-ui-wheels}.  The wheelhouse is
#      populated once with network (`tools/mod-ui/setup.sh --download` or
#      `python3 -m pip download -d <wheelhouse> ...`); after that this is
#      offline.  tornado is pinned to 4.5.3 (4.3 needs a collections.abc patch
#      for Python >= 3.10; 6.x removed gen.Task/web.asynchronous).
#   3. `make -C mod-ui/utils` -> mod-ui/utils/libmod_utils.so (needs the
#      compiler headers from liblilv-dev, libjack-jackd2-dev, libasound2-dev)
#
# Nothing inside mod-ui/ is edited: a `.pth` + `modui_compat.py` in the venv
# patches old-tornado-incompatible stdlib names (collections.MutableMapping)
# at interpreter start-up.

set -u

SCRIPT_PATH=$(realpath "$0")
HERE=$(dirname "$SCRIPT_PATH")
REPO=$(dirname "$(dirname "$HERE")")
MOD_UI="${REPO}/mod-ui"
VENV="${MOD_UI_VENV:-${HOME}/.local/share/mod-ui-env}"
WHEELHOUSE="${MOD_UI_WHEELHOUSE:-${HOME}/.cache/120pedal/mod-ui-wheels}"
LIB="${MOD_UI}/utils/libmod_utils.so"

MODE=install
case "${1:-}" in
    --check)    MODE=check ;;
    --download) MODE=download ;;
    "")         ;;
    -h|--help)
        sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'
        exit 0 ;;
    *) echo "setup.sh: unknown argument '$1' (try --help)" >&2; exit 2 ;;
esac

MISSING=""
add_missing() {
    MISSING="${MISSING}
  missing: $1"
}
hint_debian() {
    echo "  hint: sudo apt-get install \$(cat ${REPO}/debian-packages) liblilv-dev libjack-jackd2-dev libasound2-dev" >&2
}

if [ "$MODE" = download ]; then
    mkdir -p "${WHEELHOUSE}" || exit 1
    python3 -m pip download --dest "${WHEELHOUSE}" \
        "Pillow>=8.2.0" "pyserial>=3.0" "pycryptodomex>=3.18.0" "aggdraw>=1.3.11" \
        "backports.ssl_match_hostname" "tornado==4.5.3" setuptools wheel packaging || exit 1
    echo "setup.sh: wheelhouse populated: ${WHEELHOUSE}"
    exit 0
fi

check_ready() {
    [ -x "${VENV}/bin/python" ] || add_missing "venv ${VENV}/bin/python"
    if [ -x "${VENV}/bin/python" ]; then
        "${VENV}/bin/python" -c "
import sys
import tornado, tornado.gen, tornado.web, PIL, serial, Cryptodome, aggdraw
assert hasattr(tornado.gen, 'Task') and hasattr(tornado.web, 'asynchronous')
assert not (tornado.version_info >= (6, 0)), 'tornado 6 removed gen.Task/web.asynchronous'
" >/dev/null 2>&1 || add_missing "python packages in ${VENV} (tornado 4.x, Pillow, pyserial, pycryptodomex, aggdraw)"
    fi
    [ -f "${LIB}" ] || add_missing "${LIB}"
    if [ ! -f "${MOD_UI}/mod/webserver.py" ]; then
        add_missing "mod-ui submodule (git submodule update --init mod-ui)"
    fi
}

if [ "$MODE" = check ]; then
    check_ready
    if [ -z "${MISSING}" ]; then
        echo "setup.sh: mod-ui is ready (${VENV}, ${LIB})"
        exit 0
    fi
    echo "setup.sh: mod-ui is NOT ready:${MISSING}" >&2
    exit 1
fi

# ---------------------------------------------------------------------------
# install / repair
# ---------------------------------------------------------------------------

if [ ! -f "${MOD_UI}/mod/webserver.py" ]; then
    echo "Error tools/mod-ui/setup.sh: mod-ui submodule is not checked out (${MOD_UI})" >&2
    echo "  run: git submodule update --init mod-ui" >&2
    exit 1
fi

# 1. venv -------------------------------------------------------------------
if [ ! -x "${VENV}/bin/python" ]; then
    if ! python3 -m venv "${VENV}"; then
        echo "Error tools/mod-ui/setup.sh: could not create venv ${VENV}" >&2
        hint_debian
        exit 1
    fi
fi

# tornado 4.5.3 uses collections.MutableMapping, which Python >= 3.10 removed.
# A `.pth` in the venv (not sitecustomize.py: Debian's /usr/lib/python3.13/
# sitecustomize.py shadows a venv one) patches it at interpreter start-up, so
# no submodule file is edited.
SITE=$("${VENV}/bin/python" -c "import sysconfig; print(sysconfig.get_paths()['purelib'])")
rm -f "${SITE}/sitecustomize.py"
cat > "${SITE}/modui_compat.py" <<'EOF'
# Written by tools/mod-ui/setup.sh: compatibility shims for mod-ui's pinned
# tornado 4.x on Python >= 3.10 (no submodule file is edited).
import collections
import collections.abc
for _name in ('MutableMapping', 'MutableSequence', 'MutableSet', 'Mapping', 'Sequence', 'Set',
              'Iterable', 'Iterator', 'Callable', 'Hashable', 'Sized', 'Container'):
    if not hasattr(collections, _name):
        setattr(collections, _name, getattr(collections.abc, _name))
EOF
echo 'import modui_compat' > "${SITE}/modui_compat.pth"

# 2. python packages, offline from the wheelhouse ---------------------------
if ! "${VENV}/bin/python" -c "
import tornado, PIL, serial, Cryptodome, aggdraw
assert not (tornado.version_info >= (6, 0))
import tornado.gen, tornado.web
assert hasattr(tornado.gen, 'Task') and hasattr(tornado.web, 'asynchronous')
" >/dev/null 2>&1; then
    if [ ! -d "${WHEELHOUSE}" ] || [ -z "$(ls -A "${WHEELHOUSE}" 2>/dev/null)" ]; then
        echo "Error tools/mod-ui/setup.sh: wheelhouse ${WHEELHOUSE} is empty" >&2
        echo "  populate it once with network: tools/mod-ui/setup.sh --download" >&2
        exit 1
    fi
    echo "setup.sh: installing mod-ui python packages from ${WHEELHOUSE} (offline)"
    if ! "${VENV}/bin/python" -m pip install --no-index --find-links "${WHEELHOUSE}" \
            --disable-pip-version-check --no-input \
            "Pillow>=8.2.0" "pyserial>=3.0" "pycryptodomex>=3.18.0" "aggdraw>=1.3.11" \
            "backports.ssl_match_hostname" "tornado==4.5.3"; then
        echo "Error tools/mod-ui/setup.sh: pip install failed (wheelhouse ${WHEELHOUSE})" >&2
        hint_debian
        exit 1
    fi
fi

# 3. libmod_utils.so ---------------------------------------------------------
if [ ! -f "${LIB}" ] || [ "${MOD_UI}/utils/utils_lilv.cpp" -nt "${LIB}" ] || [ "${MOD_UI}/utils/utils_jack.cpp" -nt "${LIB}" ]; then
    if ! make -C "${MOD_UI}/utils" 2>"${TMPDIR:-/tmp}/mod-ui-utils-build.$$.log"; then
        echo "Error tools/mod-ui/setup.sh: make -C mod-ui/utils failed:" >&2
        grep -E 'fatal error|No such file|not found' "${TMPDIR:-/tmp}/mod-ui-utils-build.$$.log" >&2 || tail -20 "${TMPDIR:-/tmp}/mod-ui-utils-build.$$.log" >&2
        rm -f "${TMPDIR:-/tmp}/mod-ui-utils-build.$$.log"
        hint_debian
        exit 1
    fi
    rm -f "${TMPDIR:-/tmp}/mod-ui-utils-build.$$.log"
fi

if [ ! -f "${LIB}" ]; then
    echo "Error tools/mod-ui/setup.sh: ${LIB} was not built" >&2
    hint_debian
    exit 1
fi

# 4. modgui assets (pedal pictures, knobs, stylesheets) for the installed
#    Guitarix LV2 plugins: mod-ui only finds a plugin's modgui through the
#    plugin's own bundle (manifest rdfs:seeAlso <modgui.ttl>), so the asset
#    bundles in tools/mod-ui/modgui/ are copied into $LV2_PATH/<bundle>.
#    Best effort: a read-only LV2 dir only means the default pedal picture.
"${HERE}/install-modgui.py" || echo "Warning tools/mod-ui/setup.sh: install-modgui.py reported problems" >&2

MISSING=""
check_ready
if [ -n "${MISSING}" ]; then
    echo "Error tools/mod-ui/setup.sh: setup incomplete:${MISSING}" >&2
    exit 1
fi
echo "setup.sh: mod-ui ready (${VENV}, ${LIB})"
exit 0
