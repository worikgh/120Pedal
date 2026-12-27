#!/bin/sh
# Install the mod-ui bridge as systemd unit `modep-mod-ui` (the unit the GUI's
# WEB mode restarts: gui/qzn3t_mod_ui.sh web -> examples/mod-ui ->
# `systemctl restart modep-mod-ui`).  Replaces the unit that pointed at the
# stdlib fallback `tools/pedal-web/mod-ui`; tools/pedal-web stays as the
# fallback editor (examples/mod-ui picks it when the venv/submodule is not
# ready).
set -eu
HERE=$(dirname "$(realpath "$0")")
REPO=$(dirname "$(dirname "$HERE")")
sed "s#/home/puppy/120Pedal#${REPO}#g; s#/home/puppy#$(getent passwd "$(id -un)" | cut -d: -f6 || echo /home/puppy)#g" \
    "${HERE}/mod-ui.service" > "${TMPDIR:-/tmp}/modep-mod-ui.$$.service"
sudo install -m 0644 "${TMPDIR:-/tmp}/modep-mod-ui.$$.service" /etc/systemd/system/modep-mod-ui.service
sudo systemctl daemon-reload
sudo systemctl enable modep-mod-ui.service
sudo systemctl restart modep-mod-ui.service
sleep 1
systemctl --no-pager status modep-mod-ui.service | head -12
rm -f "${TMPDIR:-/tmp}/modep-mod-ui.$$.service"
