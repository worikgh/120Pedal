#!/bin/sh
# Install the web editor as systemd unit `modep-mod-ui` — the unit the GUI's
# WEB mode starts (gui/qzn3t_mod_ui.sh web -> examples/mod-ui).  Replaces the
# dead unit that pointed at the deleted /tmp/mod-ui-probe venv.
set -eu
HERE=$(dirname "$(realpath "$0")")
REPO=$(dirname "$(dirname "$HERE")")
sed "s#/home/puppy/120Pedal#${REPO}#g" "${HERE}/mod-ui.service" > ${TMPDIR:-/tmp}/modep-mod-ui.$$.service
sudo install -m 0644 ${TMPDIR:-/tmp}/modep-mod-ui.$$.service /etc/systemd/system/modep-mod-ui.service
sudo systemctl daemon-reload
sudo systemctl enable modep-mod-ui.service
sudo systemctl restart modep-mod-ui.service
sleep 1
systemctl --no-pager status modep-mod-ui.service | head -12
rm -f "${TMPDIR:-/tmp}/modep-mod-ui.$$.service"
