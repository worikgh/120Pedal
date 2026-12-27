#!/usr/bin/env python3
"""120Pedal mod-ui bridge: runs the real mod-ui (the `mod-ui/` submodule)
over the 120Pedal PEDALS JSON model.

    browser ──► mod-ui (mod/webserver.py, port 80)
                    │  storage writes: Host.save_state_mainfile / the
                    │  mirror bundle's addressings.json, snapshots.json
                    ▼
                bridge (this file + bridge_ctx.py + pedalplan.py)
                    ├─► PEDALS/boards/<name>.json, switches.json (+ lv2-sets write)
                    └─► mod-host 127.0.0.1:5555 (the planner of plan.rs)
                           via qzn3t_mixer OSC (volumes) / jack routes

How it works (see plans/mod-ui-submodule-plan.md, Phase 2):

- The submodule's `mod/webserver.py` URL surface and `html/` UI are kept as
  upstream.  This wrapper sets the mod-ui environment (no `server.py`: it
  hardcodes port 8888), imports `mod.webserver`, and before `webserver.run()`
  monkey-patches the storage/host layer:

  * `modtools.utils.get_all_pedalboards` / `get_all_user_pedalboard_names` /
    `get_pedalboard_info` and the names imported into `mod.webserver` /
    `mod.host` are replaced by the PEDALS JSON versions (`bridge_ctx`).
    The mirror bundles (`$MOD_DATA_DIR/pedalboards`) are re-synced from the
    JSON before every read, so edits made in the local editor or the fallback
    web editor show up in mod-ui.
  * `mod.host.Host.load` = load the board's bundle as upstream, then let the
    planner put mod-host back into 120Pedal's numbering and routes (selected
    switch untouched, unassigned boards auditioned on the edit bus, private
    instances released when another board is loaded).
  * `Host.save_state_mainfile` (mod-ui's Save) writes the board JSON (rename
    keeps the file + switches.json references) and `lv2-sets write`.
  * `Host.add_plugin`/`remove_plugin` assign mod-host instance numbers via the
    planner (free numbers, the selected route is never touched), the JSON is
    updated; mod-ui's cached plugin data is re-keyed to the new numbers.
  * `Host.param_set`/`bypass` update the board JSON (no JSON write per drag:
    it is debounced, and flushed on save/load/exit).
  * `Host.set_position` / `set_pedalboard_size` are stored in the board
    JSON (`layout`, `size`); a new `plugin_pos` websocket command is accepted.

- `--state` writes/removes a small JSON file (`$MOD_UI_STATE_FILE`) the GUI
  Web overlay reads (`mod_ui_running`, `mod_host_running`, `fallback`, ...).
- `--fallback` runs tools/pedal-web/mod-ui instead (when the venv/submodule is
  unavailable; examples/mod-ui decides).
"""
from __future__ import annotations

import argparse
import json
import os
import re
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
MOD_UI = REPO / "mod-ui"
# mod-host instance numbers mod-ui reserves for itself (pedalboard graph,
# tuner, MIDI beat clock)
_RESERVED_INSTANCES = (9993, 9994, 9995)

# ---------------------------------------------------------------------------
# environment (must be set before importing mod.settings)
# ---------------------------------------------------------------------------

ENV_DEFAULTS = {
    "MOD_DEV_ENVIRONMENT": "0",
    "MOD_DEV_HOST": "0",
    "MOD_DEV_HMI": "1",
    "MOD_LOG": "1",
    "MOD_HTML_DIR": str(MOD_UI / "html"),
    "MOD_DEFAULT_PEDALBOARD": str(MOD_UI / "default.pedalboard"),
    "MOD_DEVICE_WEBSERVER_PORT": "80",
}


def setup_environment(pedals: Path, port: int, data_dir: Path) -> None:
    for k, v in ENV_DEFAULTS.items():
        os.environ.setdefault(k, v)
    os.environ["MOD_DEVICE_WEBSERVER_PORT"] = str(port)
    data_dir.mkdir(parents=True, exist_ok=True)
    os.environ["MOD_DATA_DIR"] = str(data_dir)
    env = os.environ
    env["MOD_USER_FILES_DIR"] = str(data_dir / "user-files")
    env["MOD_DOWNLOAD_TMP_DIR"] = str(data_dir / "download-tmp")
    env["MOD_PEDALBOARD_TMP_DIR"] = str(data_dir / "pedalboard-tmp")
    # the mirror: every PEDALS board materialised as a mod-ui bundle
    env["MOD_USER_PEDALBOARDS_DIR"] = str(data_dir / "pedalboards")
    env["MOD_FACTORY_PEDALBOARDS_DIR"] = str(data_dir / "factory-pedalboards")
    env["MOD_HARDWARE_DESC_FILE"] = str(data_dir / "mod-hardware-descriptor.json")
    env["MOD_KEYS_PATH"] = str(data_dir / "keys")
    env["MOD_FACTORY_BANKS_JSON"] = str(data_dir / "factories.json")
    env["MOD_USER_BANKS_JSON"] = str(data_dir / "banks.json")
    env["MOD_FAVORITES_JSON"] = str(data_dir / "favorites.json")
    env["MOD_PREFERENCES_JSON"] = str(data_dir / "prefs.json")
    env["MOD_LAST_STATE_JSON"] = str(data_dir / "last.json")
    env["MOD_USER_ID_JSON"] = str(data_dir / "user-id.json")
    for p in (env["MOD_USER_FILES_DIR"], env["MOD_DOWNLOAD_TMP_DIR"], env["MOD_PEDALBOARD_TMP_DIR"],
              env["MOD_FACTORY_PEDALBOARDS_DIR"], env["MOD_KEYS_PATH"]):
        Path(p).mkdir(parents=True, exist_ok=True)
    hwdesc = data_dir / "mod-hardware-descriptor.json"
    if not hwdesc.exists():
        hwdesc.write_text(json.dumps({
            "name": "120Pedal", "platform": "dwarf", "architecture": "arm64",
            "hmi_set_pb_name": True, "hmi_set_ss_name": True,
            "factory_pedalboards": False, "hmi_eeprom": False,
            "codec_truebypass": False,
        }))
    for name, body in (("factories.json", "[]"), ("banks.json", "[]"),
                       ("favorites.json", "[]"), ("prefs.json", "{}"),
                       ("user-id.json", "{}")):
        f = data_dir / name
        if not f.exists():
            f.write_text(body)
    for f in ("mod_api_key.pub", "rsa", "rsa.pub", "tag", "uid"):
        p = data_dir / f
        if not p.exists():
            p.write_text("120pedal\n" if f in ("tag", "uid") else "")


def log(*a):
    print("DBG mod-ui-bridge:", *a, flush=True)


# ---------------------------------------------------------------------------
# state file for the GUI Web overlay (gui/src/web_mode.rs reads it)
# ---------------------------------------------------------------------------

def state_path() -> Path | None:
    p = os.environ.get("MOD_UI_STATE_FILE")
    return Path(p) if p else None


def write_state(**kw) -> None:
    p = state_path()
    if p is None:
        return
    try:
        data = {"pid": os.getpid(), "updated": time.time()}
        data.update(kw)
        tmp = p.with_name(p.name + ".tmp")
        tmp.write_text(json.dumps(data))
        os.replace(tmp, p)
    except OSError as e:
        print("Error mod-ui-bridge: state file:", e, file=sys.stderr, flush=True)


def remove_state() -> None:
    p = state_path()
    if p is not None:
        try:
            p.unlink()
        except OSError:
            pass


# ---------------------------------------------------------------------------
# mod-host helpers
# ---------------------------------------------------------------------------

def host_pid() -> int | None:
    """PID of the running `mod-host` (comm name), if any."""
    for p in Path("/proc").iterdir():
        if not p.name.isdigit():
            continue
        try:
            if (p / "comm").read_text().strip() == "mod-host":
                return int(p.name)
        except OSError:
            continue
    return None


def host_running(addr: str) -> bool:
    """Is mod-host up?  A `mod-host` process is the real thing (mod-ui keeps a
    persistent connection to it: do NOT open probe connections while it could
    be serving mod-ui — mod-host takes one client at a time).  Without a
    mod-host process, probe the socket (a test fake host)."""
    if host_pid() is not None:
        return True
    host, _, port = addr.rpartition(":")
    try:
        with socket.create_connection((host or "127.0.0.1", int(port or 5555)), timeout=0.5) as s:
            s.settimeout(0.5)
            s.sendall(b"param_get 1 :bypass\0")
            s.recv(64)
            return True
    except OSError:
        return False


def host_request(addr: str, cmd: str, timeout: float = 2.0) -> tuple[bool, str]:
    host, _, port = addr.rpartition(":")
    try:
        with socket.create_connection((host or "127.0.0.1", int(port or 5555)), timeout=timeout) as s:
            s.settimeout(timeout)
            s.sendall(cmd.encode() + b"\0")
            data = b""
            while b"\0" not in data:
                d = s.recv(4096)
                if not d:
                    break
                data += d
            return True, data.split(b"\0", 1)[0].decode(errors="replace").strip()
    except OSError as e:
        return False, f"transport error: {e}"


# ---------------------------------------------------------------------------
# the bridge
# ---------------------------------------------------------------------------

class Bridge:
    """Wires the PEDALS model into mod-ui's storage + host layer.

    Id mapping: mod-ui keys its cached plugin data by its own instance ids
    (`/graph/<id>`, 0, 1, ... allocated at load/add time).  The bridge keeps
    `self.ids[ui_id] = mod-host instance number` and substitutes the ids (and
    port names `effect_<ui_id>`) in every command string mod-ui sends to
    mod-host (`send_modified`, `send_notmodified`) as well as in the
    broadcasts to the browser (`msg_callback`: reverse directions).  The UI
    therefore never sees the mod-host numbers, while the host, the PEDALS
    files and the local editor use 120Pedal's numbering.
    """

    def __init__(self, pedals: Path, data_dir: Path, port: int, bind: str,
                 host_addr: str, edit_bus: bool = True):
        self.pedals = Path(pedals)
        self.data_dir = Path(data_dir)
        self.mirror = self.data_dir / "pedalboards"
        self.port = port
        self.bind = bind
        self.host_addr = host_addr
        self.edit_bus = edit_bus
        self.host = None
        self.ctx = None
        self.webserver = None
        self.host_mod = None
        self.pedalplan = None
        # plugin index in the open board -> mod-host instance number (the
        # planner's chain / edit-bus numbers)
        self.ids: dict[int, int] = {}
        # mod-ui mapper id -> plugin index (for instance strings of new plugins)
        self._id_to_slot: dict[int, int] = {}
        self.persist_timer = None
        self.state_timer = None
        self.prev_pid: int | None = None

    # -- tokens --------------------------------------------------------------
    def _slot_of(self, instance: str) -> int | None:
        """The plugin index (position in the open board) of a mod-ui plugin
        string (`/graph/effect_<N>` -> N-1; `/graph/<i>` -> mapper id)."""
        if not instance:
            return None
        if instance.startswith("/graph/effect_"):
            tail = instance[len("/graph/effect_"):].split(":", 1)[0]
            if tail.isdigit():
                return int(tail) - 1
        if instance.startswith("effect_"):
            tail = instance[7:].split(":", 1)[0]
            if tail.isdigit():
                return int(tail) - 1
        if instance.startswith("/graph/"):
            tail = instance[7:]
            if tail.isdigit():
                return self._id_to_slot.get(int(tail))
        if instance.isdigit():
            return self._id_to_slot.get(int(instance))
        return None

    def host_of_slot(self, slot: int | None) -> int | None:
        if slot is None:
            return None
        return self.ids.get(slot)

    def next_host_instance(self) -> int:
        """A free mod-host instance number for a new plugin: above the
        planner's slot strides, the edit bus and the reserved numbers, so a
        later edit in the local editor (which hands out `(slot-1)*8+1+i`) does
        not collide with it."""
        used = set(_RESERVED_INSTANCES)
        if self.host is not None and self.host.ready:
            st = self.host.state
            used |= set(st.instances.values()) | set(st.edit_bus_private)
        used |= set(self.ids.values())
        for s in self.pedalplan.load_switches(self.pedals).get("slots", []):
            if s.get("board"):
                try:
                    base = (int(s.get("slot", 0)) - 1) * self.pedalplan.SLOT_STRIDE + 1
                except (TypeError, ValueError):
                    continue
                used |= set(range(base, base + self.pedalplan.SLOT_STRIDE))
        n = 1
        while n in used:
            n += 1
        return n

    _EFF = re.compile(r"effect_(\d+)")
    _GRAPH = re.compile(r"/graph/(\d+)(?=$|/|\s)")
    # mod-host commands whose first argument is a raw instance number
    _NUM_CMDS = frozenset(("add", "remove", "bypass", "param_set", "param_get", "patch_get",
                           "patch_set", "preset_load", "monitor_output", "midi_map",
                           "midi_unmap", "cv_map", "hmi_map", "hmi_unmap", "midi_learn"))

    def remap_cmd(self, msg: str) -> str:
        """mod-ui's instance ids -> mod-host instance numbers in a command
        string queued for mod-host: `param_set <id> <sym> <v>` and
        `add <uri> <id>` / `remove <id>` / `bypass <id>` use the mapper id,
        `connect effect_<id>:out ...` the `effect_<id>` name."""
        if not self.ids or not msg:
            return msg
        ids = self.ids
        id_to_slot = self._id_to_slot

        def host_for_id(i: int) -> int:
            slot = id_to_slot.get(i, i if i in ids else None) if id_to_slot else i
            if slot is None:
                return i
            return ids.get(slot, i)

        cmd, _, rest = msg.partition(" ")
        if cmd == "add" and rest:
            uri, _, tail = rest.partition(" ")
            tail = tail.strip()
            if tail.isdigit():
                return "%s %s %d" % (cmd, uri, host_for_id(int(tail)))
        elif cmd in self._NUM_CMDS and rest:
            num, _, tail = rest.partition(" ")
            if num.isdigit():
                return "%s %d %s" % (cmd, host_for_id(int(num)), tail)
        elif cmd in ("connect", "disconnect"):
            def eff(m):
                i = int(m.group(1))
                slot = id_to_slot.get(i)
                if slot is None:
                    # `effect_<N>` in a connection string is the TTL name
                    # (effect_1 = slot 0), not a mapper id
                    slot = (i - 1) if (i - 1) in ids or i > 0 else None
                return "effect_%d" % (ids.get(slot, i) if slot is not None else i)
            return "%s %s" % (cmd, self._EFF.sub(eff, rest))
        return msg

    # -- storage -----------------------------------------------------------
    def install(self) -> None:
        # mod-ui's Host talks to (localhost, MOD_DEVICE_HOST_PORT): point it
        # at --host's port (the bridge's planner uses the full host:port)
        _, _, hport = self.host_addr.rpartition(":")
        if hport.isdigit():
            os.environ["MOD_DEVICE_HOST_PORT"] = hport
        sys.path.insert(0, str(HERE))
        sys.path.insert(0, str(MOD_UI))
        import pedalplan
        import bridge_ctx
        self.pedalplan = pedalplan
        self.ctx = bridge_ctx
        bridge_ctx.STATE.pedals = self.pedals
        bridge_ctx.STATE.mirror = self.mirror
        bridge_ctx.STATE.default_bundle = self.mirror / bridge_ctx.DEFAULT_PEDALBOARD
        self.host = pedalplan.Host(self.host_addr, self.pedals)
        bridge_ctx.STATE.host = self.host
        if self.edit_bus:
            try:
                self.host.init_from_disk(fast=True)
            except Exception as e:
                print("Error mod-ui-bridge: host state:", e, file=sys.stderr, flush=True)
        bridge_ctx.mirror_sync(self.pedals, self.mirror)

        # import mod.ui AFTER the environment is set.  Order matters: import
        # `mod.host` / `modtools.utils` first, patch them, and only then
        # `mod.session` (which creates SESSION.host and schedules its
        # `init_host` bound method) and `mod.webserver`.
        from mod import host as host_mod
        import modtools.utils as utils_mod
        self.host_mod = host_mod

        ctx = bridge_ctx

        def _get_all(ptype=None):
            ctx.mirror_sync(self.pedals, self.mirror)
            return ctx.records_from_boards(self.pedals)

        def _get_all_names():
            return [r["title"] for r in ctx.records_from_boards(self.pedals)]

        def _get_info(bundle):
            return ctx.info_for_bundle(bundle)

        def _broken():
            return []

        def _has_cache():
            return True

        def _reset_cache(ptype=None):
            return None

        def _update_cached_version(bundlepath):
            return None

        patches = {
            "get_all_pedalboards": _get_all,
            "get_all_user_pedalboard_names": _get_all_names,
            "get_pedalboard_info": _get_info,
            "get_broken_pedalboards": _broken,
            "has_pedalboard_cache": _has_cache,
            "reset_get_all_pedalboards_cache": _reset_cache,
            "update_cached_pedalboard_version": _update_cached_version,
        }
        for name in patches:
            setattr(utils_mod, name, patches[name])
            if hasattr(host_mod, name):
                setattr(host_mod, name, patches[name])

        self._patch_host()
        from mod import webserver, session as session_mod
        self.webserver = webserver
        self.session_mod = session_mod
        for name, fn in patches.items():
            if hasattr(webserver, name):
                setattr(webserver, name, fn)
        self._patch_session()

    # -- host ---------------------------------------------------------------
    def _patch_host(self) -> None:
        bridge = self
        ctx = self.ctx
        host_mod = self.host_mod
        H = host_mod.Host
        pb = self.pedalplan
        orig = {n: getattr(H, n) for n in ("load", "init_host", "save", "reset", "add_plugin",
                                           "remove_plugin", "send_modified", "send_notmodified",
                                           "param_set", "bypass", "set_position", "set_pedalboard_size")}
        self._orig_save = orig["save"]
        self._orig_reset = orig["reset"]

        # --- instance id mapping -------------------------------------------
        # mod-ui's own ids (0, 1, ...) are the keys of its plugin cache and
        # the ids in its addressings/snapshots; mod-host holds the planner's
        # numbers (slot stride, edit bus).  `bridge.ids` is the bijection
        # ui_id -> host_id for the open board's plugins; every command string
        # queued for mod-host is rewritten (`bridge.remap_cmd`) right before
        # it is sent, and `bridge.rebase` sets the ids after a load.
        I = host_mod.InstanceIdMapper
        orig_get_id = I.get_id

        def get_id(self, instance):
            # mod-ui allocates its own numeric ids here: during `load` for the
            # TTL's plugins (`/graph/effect_<N>` -> slot N-1, whose mod-host
            # instance `prepare_load_ids` put in `bridge.ids`), and from
            # `Host.add_plugin` for a new plugin (a fresh mod-host number,
            # appended to the open board's chain)
            named_slot = None
            if instance.startswith("/graph/effect_"):
                tail = instance[len("/graph/effect_"):]
                if tail.isdigit():
                    named_slot = int(tail) - 1
            if instance in self.instance_map:
                ui = self.instance_map[instance]
                # a reload of a board whose TTL names are already in the
                # mapper (the open board changes between loads): re-point the
                # ui id at the new board's slot
                if named_slot is not None and named_slot < len(bridge.ids):
                    bridge._id_to_slot[ui] = named_slot
                return ui
            ui = orig_get_id(self, instance)
            slot = named_slot
            if slot is None or slot >= len(bridge.ids):
                slot = len(bridge.ids)
                bridge.ids[slot] = bridge.next_host_instance()
                if ctx.STATE.open_board and ctx.STATE.loading:
                    ctx.STATE.instances[bridge.ids[slot]] = {"board": ctx.STATE.open_board,
                                                              "index": slot, "uri": ""}
            bridge._id_to_slot[ui] = slot
            return ui

        I.get_id = get_id

        def send_modified(self, msg, callback=None, datatype='int'):
            return orig["send_modified"](self, bridge.remap_cmd(msg), callback, datatype)

        def send_notmodified(self, msg, callback=None, datatype='int'):
            return orig["send_notmodified"](self, bridge.remap_cmd(msg), callback, datatype)

        H.send_modified = send_modified
        H.send_notmodified = send_notmodified

        # upstream's process_write_queue can be re-entered while a response
        # read is already pending (mod-host answered a part of the queue and
        # another send_modified runs in the same tick, or the connect callback
        # fires while a command is in flight): tornado's IOStream then raises
        # "Already reading" and the popped command is lost.  A read in flight
        # means its `check_response` calls process_write_queue again when the
        # reply arrives, so just wait for it.
        orig_pwq = H.process_write_queue

        def process_write_queue(self):
            ws = getattr(self, "writesock", None)
            if getattr(self, "crashed", False):
                return orig_pwq(self)
            if ws is not None and getattr(ws, "_read_callback", None) is not None:
                return None
            if ws is None and not self._idle:
                # not connected yet: writer_check_response drains the queue
                return None
            return orig_pwq(self)

        H.process_write_queue = process_write_queue

        # mod-ui broadcasts to the browser through `self.msg_callback`: the
        # host numbers it carries are the mod-ui ids there (same numbers as
        # its cache), so nothing to substitute.  (The `param_set` broadcast
        # carries the UI instance string.)

        # --- Host.init_host: keep mod-host as the generator left it ---------
        def init_host(self):
            # Upstream's init_host removes ALL plugins (`remove -1`) and loads
            # the Default pedalboard: on 120Pedal that would wipe the
            # generator's (cfgEffects --generated) instances and the live
            # switch route.  Keep what mod-host holds (the bridge's planner
            # works from PEDALS + re-syncs after a mod-host restart); the
            # browser loads the board it wants to edit via `/pedalboard/
            # load_bundle/` (or sees the selected board).
            self.init_jack()
            self.open_connection_if_needed(None)
            self.alluserpedalboards = ctx.records_from_boards(bridge.pedals)
            self.allfactorypedalboards = []
            self.userbanks = []
            self.factorybanks = []
            try:
                host_mod.init_bypass()
            except Exception:
                pass
            return

        H.init_host = init_host

        # --- Host.load ------------------------------------------------------
        def load(self, bundlepath, isDefault=False, abort_catcher=None):
            ctx.mirror_sync(bridge.pedals, bridge.mirror)
            is_default = isDefault or ctx.is_default_bundle(bundlepath)
            board_name = None if is_default else ctx.board_name_from_bundle(bundlepath)
            if board_name is not None:
                board = pb.find_board(pb.load_boards(bridge.pedals), board_name)
                if board is None:
                    is_default, board_name = True, None
            if board_name is not None:
                title = ctx.board_title(board_name)
                bundlepath = str(ctx.bundle_dir(bridge.mirror, title))
                ctx.write_bundle(board, title, bridge.mirror)
            else:
                bundlepath = str(ctx.ensure_default_bundle(bridge.mirror))
            first = self.first_pedalboard
            # clear mod-ui's view of the previous board (the UI does this via
            # /reset/ before load_bundle; a direct load_bundle call must not
            # keep the old plugins in the cache)
            if not is_default:
                self.connections = []
                self.addressings.clear()
                self.mapper.clear()
                self.init_plugins_data()
                self.snapshot_clear()
                self.hmi_snapshots = [None, None, None]
            # the mod-host instance numbers this board's chain will hold
            # (the planner's: assigned -> its switch slot's numbers, unassigned
            # -> edit-bus private numbers); map mod-ui's plugin ids to them
            # BEFORE its load sends `add`/`param_set`/`connect` so every
            # command lands on the planner's instances (and on the edit bus
            # for an unassigned board)
            bridge.prepare_load_ids(board_name)
            try:
                orig["load"](self, bundlepath, is_default, abort_catcher)
            finally:
                pass
            self.first_pedalboard = first
            ctx.STATE.open_board = board_name
            ctx.STATE.open_slot = None
            if board_name is not None:
                self.pedalboard_name = board_name
                self.pedalboard_path = str(ctx.bundle_dir(bridge.mirror, ctx.board_title(board_name)))
            else:
                self.pedalboard_name = ""
                bridge.ids = {}
                bridge._id_to_slot = {}
            bridge.rebase(self, board_name)
            return self.pedalboard_name

        H.load = load

        # --- after structure changes from the UI (add/remove) --------------
        def wrap_finish(cb):
            def inner(result=None, *a):
                try:
                    if cb is not None:
                        cb(result, *a) if result is not None else cb(*a)
                finally:
                    try:
                        bridge.after_structure_change()
                    except Exception as e:
                        print("Error mod-ui-bridge: structure:", e, file=sys.stderr, flush=True)
            return inner

        def add_plugin(self, instance, uri, x, y, callback):
            # `Host.add_plugin` calls `Mapper.get_id(instance)` (patched above:
            # a fresh host instance number for the new ui id) and queues
            # `add <uri> <ui_id>` (remapped to the host number).  After the
            # host answered, mod-ui broadcasts `add /graph/<ui_id> <uri> ...`
            # to the browser: the UI uses that id in its commands, which are
            # remapped back to the host number by `remap_cmd`.
            def cb(ok):
                if callback is not None:
                    callback(ok)
                bridge.after_structure_change()
            return orig["add_plugin"](self, instance, uri, x, y, cb)

        def remove_plugin(self, instance, callback):
            def cb(ok):
                if callback is not None:
                    callback(ok)
                bridge.forget_instance(instance)
                bridge.after_structure_change()
            return orig["remove_plugin"](self, instance, cb)

        H.add_plugin = add_plugin
        H.remove_plugin = remove_plugin

        # --- parameter / bypass / layout: persist in the PEDALS JSON ------
        def _info_for(self, instance):
            slot = bridge._slot_of(instance)
            host_id = bridge.host_of_slot(slot)
            if host_id is None:
                return None
            return ctx.STATE.instances.get(host_id)

        def param_set(self, port, value, callback):
            orig["param_set"](self, port, value, callback)
            instance, symbol = port.rsplit("/", 1)
            info = _info_for(self, instance)
            if info and info.get("board"):
                bridge.persist_param(info["board"], info["index"], symbol, value)

        def bypass(self, instance, bypassed, callback):
            orig["bypass"](self, instance, bypassed, callback)
            info = _info_for(self, instance)
            if info and info.get("board"):
                bridge.persist_param(info["board"], info["index"], ":bypass", 1.0 if bypassed else 0.0)

        def set_position(self, instance, x, y):
            orig["set_position"](self, instance, x, y)
            info = _info_for(self, instance)
            if info and info.get("board"):
                bridge.persist_position(info["board"], info["index"], x, y)

        def set_pedalboard_size(self, width, height):
            orig["set_pedalboard_size"](self, width, height)
            if ctx.STATE.open_board:
                bridge.persist_size(ctx.STATE.open_board, width, height)

        H.param_set = param_set
        H.bypass = bypass
        H.set_position = set_position
        H.set_pedalboard_size = set_pedalboard_size

        # --- Host.save ------------------------------------------------------
        def save(self, title, asNew, callback):
            return bridge.save_pedalboard(self, title, asNew, callback)

        H.save = save

        # --- Host.reset (dashboard reset / opening another board) ----------
        def reset(self, bank_id, callback):
            # mod-ui's reset wipes mod-host (`remove -1`) and empties the
            # board; that would kill the selected switch's live route.  Only
            # reset mod-ui's own view (a subsequent load_bundle re-creates the
            # plugins through the planner).
            self.connections = []
            self.addressings.clear()
            self.mapper.clear()
            self.init_plugins_data()
            self.snapshot_clear()
            self.hmi_snapshots = [None, None, None]
            self.pedalboard_empty = True
            self.pedalboard_modified = False
            self.pedalboard_name = ""
            self.pedalboard_path = ""
            self.pedalboard_size = [0, 0]
            self.pedalboard_version = 0
            ctx.STATE.open_board = None
            ctx.STATE.open_slot = None
            bridge.ids = {}
            if callback is not None:
                callback(True)

        H.reset = reset

    def _patch_session(self) -> None:
        bridge = self
        ctx = self.ctx
        S = self.session_mod.Session
        pb = self.pedalplan
        orig_lp = S.load_pedalboard

        def load_pedalboard(self, bundlepath, isDefault):
            ctx.mirror_sync(bridge.pedals, bridge.mirror)
            self.screenshot_needed = False
            self.host.send_notmodified("feature_enable processing 0")
            title = self.host.load(bundlepath, isDefault)
            self.host.send_notmodified("feature_enable processing 1")
            if isDefault:
                bundlepath, title = "", ""
            self.pedalboard_changed_callback(True, bundlepath, title or "")
            return title

        S.load_pedalboard = load_pedalboard

        # the websocket's on_message belongs to mod.webserver.ServerWebSocket,
        # which calls SESSION methods; SESSION is created at import of mod.session
        pass

    # -- load / rebase ----------------------------------------------------------
    def prepare_load_ids(self, board_name: str | None) -> None:
        """Before mod-ui's `Host.load`: plan the board onto the host via the
        planner and map mod-ui's plugin ids (``/graph/effect_<N>`` -> slot
        N-1) to the planner's instance numbers, so the load's `add`/
        `param_set`/`connect` commands (remapped by `remap_cmd`) land on them:
        an assigned board shares its switch slot's chain; an unassigned board
        is auditioned on the edit bus (private instances)."""
        ctx = self.ctx
        pb = self.pedalplan
        self._id_to_slot = {}
        self.ids = {}
        ctx.STATE.loading = True
        if self.host is None or not self.edit_bus:
            return
        if not board_name:
            # the Default (empty) board: release the edit bus (nothing audible)
            with ctx.STATE.lock, self.host.lock:
                err = self.host.transact(pb.load_boards(self.pedals), pb.load_switches(self.pedals), None)
                if err:
                    print("Error mod-ui-bridge: release bus:", err, file=sys.stderr, flush=True)
                if not pb.mixer_running():
                    self.host.web_audition_sweep(set())
            return
        with ctx.STATE.lock, self.host.lock:
            if not self.host.ready or (self.host.pids and pb.host_pid() != self.host.pids):
                self.host.init_from_disk(fast=True)
            boards = pb.load_boards(self.pedals)
            asg = pb.load_switches(self.pedals)
            sel = pb.selected_slot(self.pedals)
            if sel != self.host.state.selected_slot:
                self.host.sync_selected()
            slots = ctx.slots_for_board(board_name, self.pedals)
            # opening a board = auditioning it: on the edit bus (shared with
            # its switch slot's chain when it is assigned, private instances
            # when not)
            err = self.host.transact(boards, asg, board_name)
            if err:
                print("Error mod-ui-bridge: audition:", err, file=sys.stderr, flush=True)
            b = pb.find_board(boards, board_name)
            n = len(b.get("plugins", [])) if b else 0
            new_ids: list[int] = []
            slot = None
            if slots:
                for s in asg.get("slots", []):
                    if s.get("board") == board_name:
                        slot = int(s.get("slot", 0))
                        break
                new_ids = ctx.chain_instances(self.host.state, slot, n)
            elif self.host.state.edit_bus_board == board_name:
                new_ids = list(self.host.state.edit_bus_private[:n])
            self.ids = {i: hh for i, hh in enumerate(new_ids)}
            # WEB mode (no mixer): the board being opened is the only one
            # that may feed mod-monitor:in_1 / take system:capture_1 —
            # sweep away a previous open board's leftover connections
            if not pb.mixer_running():
                swept = self.host.web_audition_sweep(set(new_ids))
                if swept:
                    print("DBG mod-ui-bridge: web audition sweep disconnected:",
                          ", ".join(swept), file=sys.stderr, flush=True)

    def rebase(self, h, board_name: str | None) -> None:
        """After mod-ui's load: mod-host holds the planner's numbering and
        routes (`prepare_load_ids` already planned it; this re-syncs in case
        the load changed the host), record the open board's instances."""
        ctx = self.ctx
        pb = self.pedalplan
        ctx.STATE.loading = False
        if not board_name or self.host is None or not self.edit_bus:
            self.ids = {}
            self._id_to_slot = {}
            if board_name is None:
                ctx.STATE.open_board = None
                ctx.STATE.open_slot = None
            return
        with ctx.STATE.lock, self.host.lock:
            if not self.host.ready or (self.host.pids and pb.host_pid() != self.host.pids):
                self.host.init_from_disk(fast=True)
            boards = pb.load_boards(self.pedals)
            asg = pb.load_switches(self.pedals)
            slots = ctx.slots_for_board(board_name, self.pedals)
            err = self.host.transact(boards, asg, board_name)
            if err:
                print("Error mod-ui-bridge: rebase:", err, file=sys.stderr, flush=True)
            b = pb.find_board(boards, board_name)
            n = len(b.get("plugins", [])) if b else 0
            new_ids: list[int] = []
            slot = None
            if slots:
                for s in asg.get("slots", []):
                    if s.get("board") == board_name:
                        slot = int(s.get("slot", 0))
                        break
                new_ids = ctx.chain_instances(self.host.state, slot, n)
            elif self.host.state.edit_bus_board == board_name:
                new_ids = list(self.host.state.edit_bus_private[:n])
            ctx.STATE.open_board = board_name
            ctx.STATE.open_slot = slot if (slot is not None and new_ids) else None
            ctx.STATE.instances = {}
            for i, inst in enumerate(new_ids):
                ctx.STATE.instances[int(inst)] = {
                    "board": board_name, "index": i,
                    "uri": b["plugins"][i].get("uri", "") if b and i < n else ""}
            # keep the slot for every plugin mod-ui has loaded
            pid = self.pedalboard_id()
            for iid, data in h.plugins.items():
                if iid == pid or not isinstance(data, dict) or not data.get("uri"):
                    continue
                inst = data.get("instance", "")
                if inst.startswith("/graph/effect_"):
                    tail = inst[len("/graph/effect_"):]
                    if tail.isdigit():
                        self._id_to_slot[iid] = int(tail) - 1
            self.ids = {i: hh for i, hh in enumerate(new_ids)}
            self._write_open_addressings(h, board_name)

    def _ui_plugin_ids(self, h) -> list[int]:
        pid = self.pedalboard_id()
        ids = [k for k, v in h.plugins.items() if k != pid and isinstance(v, dict) and v.get("uri")]
        ids.sort()
        return ids

    @staticmethod
    def pedalboard_id() -> int:
        try:
            from mod.settings import PEDALBOARD_INSTANCE_ID
            return PEDALBOARD_INSTANCE_ID
        except Exception:
            return 9995

    def forget_instance(self, instance: str) -> None:
        """A plugin was removed from the open board: drop its mapping and
        drop it from ctx.STATE.instances."""
        slot = self._slot_of(instance)
        if slot is None:
            return
        host_id = self.ids.pop(slot, None)
        if host_id is not None:
            self.ctx.STATE.instances.pop(host_id, None)
            # the plugins after it shift down one slot
            self.ids = {i: self.ids[j] for i, j in enumerate(sorted(self.ids))}
            for k, v in list(self.ctx.STATE.instances.items()):
                if v.get("board") == self.ctx.STATE.open_board and v.get("index", 0) > slot:
                    v["index"] -= 1

    def _write_open_addressings(self, h, board_name: str) -> None:
        """The mirror bundle's addressings.json: mod-ui's own ids
        (`/graph/<ui_id>`, its own format, loaded on an upstream load); a fresh
        board gets the empty addressings template."""
        ctx = self.ctx
        title = ctx.board_title(board_name)
        bdir = ctx.bundle_dir(self.mirror, title)
        datafile = bdir / "addressings.json"
        if not datafile.exists():
            datafile.write_text(ctx._ADDRESSINGS_TEMPLATE)
        # snapshots: mod-ui resets them (`snapshot_clear`) on a load when none
        snap = bdir / "snapshots.json"
        if not snap.exists():
            snap.write_text('{"current": -1, "snapshots": []}')

    # -- structure changes from the UI ---------------------------------------
    def after_structure_change(self) -> None:
        """After a plugin add/remove in mod-host (mod-ui's callback): the
        board JSON is rewritten from mod-ui's models; the planner state is
        kept in step with the instances mod-host really holds."""
        self.write_board_json_now()

    def models_from_host(self, h) -> list[dict]:
        """The open board as mod-ui has it: each plugin's uri, bypassed, x/y
        and the current ports (from `h.plugins`, keyed by mod-ui id)."""
        pid = self.pedalboard_id()
        out = []
        for iid in self._ui_plugin_ids(h):
            d = h.plugins.get(iid) or {}
            out.append({
                "uri": d.get("uri", ""),
                "bypassed": bool(d.get("bypassed", False)),
                "x": d.get("x", 0.0),
                "y": d.get("y", 0.0),
                "current_ports": dict(d.get("ports", {})),
            })
        return out

    # -- JSON writes ---------------------------------------------------------
    def persist_param(self, board_name: str, index: int, symbol: str, value) -> None:
        pb = self.pedalplan
        try:
            v = float(value)
            if symbol == ":bypass":
                v = 1.0 if v >= 0.5 else 0.0
            else:
                v = pb.fmt_f32(v)
        except (TypeError, ValueError):
            return
        board = pb.find_board(pb.load_boards(self.pedals), board_name)
        if board is None or not (0 <= index < len(board.get("plugins", []))):
            return
        p = board["plugins"][index]
        params = p.setdefault("params", {})
        if params.get(symbol) == v:
            return
        params[symbol] = v
        pb.save_board_file(board, self.pedals)
        self.touch_mirror_board(board_name)

    def persist_position(self, board_name: str, index: int, x, y) -> None:
        """mod-ui's dragged plugin position goes straight into the board
        JSON's `layout` (one small atomic write per drag stop)."""
        pb = self.pedalplan
        board = pb.find_board(pb.load_boards(self.pedals), board_name)
        if board is None or not (0 <= index < len(board.get("plugins", []))):
            return
        n = len(board["plugins"])
        lay = pb_layout = None
        import bridge_ctx as _ctx
        lay = _ctx._layout_values(board.get("layout"), n)
        for i in range(n):
            if lay[i] is None:
                lay[i] = _ctx.auto_layout(i)
        try:
            lay[index] = [float(x), float(y)]
        except (TypeError, ValueError):
            return
        board["layout"] = lay
        pb.save_board_file(board, self.pedals)

    def flush_persist(self) -> None:
        self.write_board_json_now()

    def persist_size(self, board_name: str, width, height) -> None:
        pb = self.pedalplan
        board = pb.find_board(pb.load_boards(self.pedals), board_name)
        if board is None:
            return
        board["size"] = {"w": int(width), "h": int(height)}
        pb.save_board_file(board, self.pedals)

    def touch_mirror_board(self, board_name: str) -> None:
        """Keep the mirror bundle's `.ttl` in step after a JSON write (the
        modtools/lilv read it): cheap patch of the `ingen:value` lines."""
        ctx = self.ctx
        pb = self.pedalplan
        board = pb.find_board(pb.load_boards(self.pedals), board_name)
        if board is None or ctx.STATE.mirror is None:
            return
        title = ctx.board_title(board_name)
        bdir = ctx.bundle_dir(ctx.STATE.mirror, title)
        ttl_path = bdir / ("%s.ttl" % title)
        if not ttl_path.exists():
            ctx.write_bundle(board, title, ctx.STATE.mirror)
            return
        try:
            ttl = ttl_path.read_text()
        except OSError:
            return
        for i, p in enumerate(board.get("plugins", [])):
            sym = "effect_%d" % (i + 1)
            byp = float((p.get("params") or {}).get(":bypass", 0.0)) >= 0.5
            pat = re.compile(r"(<" + re.escape(sym) + r">\n    ingen:canvasX [^\n]+ ;\n    ingen:canvasY [^\n]+ ;\n    ingen:enabled )(true|false)( ;)")
            ttl = pat.sub(lambda m: m.group(1) + ("false" if byp else "true") + m.group(3), ttl)
            for k, v in (p.get("params") or {}).items():
                block = "<%s/%s>" % (sym, k)
                pat = re.compile(r"(" + re.escape(block) + r"\n    ingen:value )[-+0-9.eE]+( ;)")
                val = 1.0 if (k == ":bypass" and float(v) >= 0.5) else float(v)
                ttl = pat.sub(lambda m, val=val: m.group(1) + ("%f" % val) + m.group(2), ttl)
        try:
            ttl_path.write_text(ttl)
        except OSError:
            pass

    def _session_host(self):
        try:
            from mod.session import SESSION
            return SESSION.host
        except Exception:
            return None

    def write_board_json_now(self) -> None:
        self.persist_timer = None
        ctx = self.ctx
        pb = self.pedalplan
        h = self._session_host()
        if h is None:
            return
        name = ctx.STATE.open_board
        if not name:
            return
        old = pb.find_board(pb.load_boards(self.pedals), name)
        if old is None:
            return
        models = self.models_from_host(h)
        board = ctx.board_from_plugins(name, models, old)
        board["name"] = name
        try:
            pb.save_board_file(board, self.pedals)
        except Exception as e:
            print("Error mod-ui-bridge: write board:", e, file=sys.stderr, flush=True)
            return
        self.touch_mirror_board(name)

    # -- Host.save -----------------------------------------------------------
    def save_pedalboard(self, h, title, asNew, callback):
        """mod-ui's Save: build the board from mod-ui's in-memory model, write
        PEDALS/boards/<name>.json (rename handled), `lv2-sets write`, rewrite
        the mirror bundle; then continue with mod-ui's own `save()` (which
        calls `save_state_mainfile` on the mirror bundle, so snapshots /
        addressings stay in the bundle, and reports the callback to the UI)."""
        import mod.host as host_mod
        import mod.settings as settings_mod
        ctx = self.ctx
        pb = self.pedalplan
        title = (title or "").strip() or "Untitled"
        old_name = ctx.STATE.open_board
        old = pb.find_board(pb.load_boards(self.pedals), old_name) if old_name else None
        if asNew or old_name is None:
            new_title = host_mod.get_unique_name(title, self.user_board_names()) or title
        else:
            new_title = title
        # "as new": a new board (the open board stays as it was); otherwise
        # the open board is saved under the new title (a rename if changed)
        rename_from = None if (asNew or old_name is None) else old_name
        board = ctx.board_from_plugins(new_title, self.models_from_host(h),
                                       old if rename_from is not None or asNew else None)
        board["name"] = new_title
        try:
            path, warn = ctx.save_board_to_pedals(board, rename_from, self.pedals)
            if warn:
                print("Error mod-ui-bridge: save:", warn, file=sys.stderr, flush=True)
        except Exception as e:
            print("Error mod-ui-bridge: save:", e, file=sys.stderr, flush=True)
            if callback is not None:
                callback(False)
            return None, None
        # after a save mod-ui edits the new board (it becomes pedalboard_path)
        ctx.STATE.open_board = new_title
        # rename the mirror bundle (old title -> new title) and re-materialise
        if rename_from is not None and rename_from != new_title:
            old_dir = ctx.bundle_dir(self.mirror, ctx.board_title(old_name))
            new_dir = ctx.bundle_dir(self.mirror, ctx.board_title(new_title))
            if old_dir != new_dir and old_dir.is_dir():
                import shutil
                if new_dir.is_dir():
                    shutil.rmtree(new_dir)
                os.rename(str(old_dir), str(new_dir))
        ctx.write_bundle(board, ctx.board_title(new_title), self.mirror)
        self.touch_mirror_board(new_title)
        # switches/list references in mod-ui's caches
        h.pedalboard_name = new_title
        h.pedalboard_path = str(ctx.bundle_dir(self.mirror, ctx.board_title(new_title)))
        h.pedalboard_empty = False
        h.pedalboard_modified = False
        # now let mod-ui write the bundle (StateData callback order: our
        # board json is already on disk; the callback runs from state_save)
        orig_save = self._orig_save
        old_dir_attr = settings_mod.LV2_PEDALBOARDS_DIR
        old_host_dir = host_mod.LV2_PEDALBOARDS_DIR
        settings_mod.LV2_PEDALBOARDS_DIR = str(self.mirror)
        host_mod.LV2_PEDALBOARDS_DIR = str(self.mirror)
        try:
            bundlepath, new_title2 = orig_save(h, new_title, False, callback)
        finally:
            settings_mod.LV2_PEDALBOARDS_DIR = old_dir_attr
            host_mod.LV2_PEDALBOARDS_DIR = old_host_dir
        # mod-ui's save() creates the bundle under symbolify(title)[:16] when
        # its `pedalboard_path` is not in LV2_PEDALBOARDS_DIR: ours is, so it
        # reuses it; if it created another dir anyway, drop it.
        new_dir = ctx.bundle_dir(self.mirror, ctx.board_title(new_title))
        if bundlepath and os.path.isdir(bundlepath) and os.path.abspath(bundlepath) != str(new_dir):
            import shutil
            shutil.rmtree(bundlepath, ignore_errors=True)
        return str(new_dir), (new_title2 if asNew or old_name is None else None)

    def user_board_names(self) -> list[str]:
        return [r["title"] for r in self.ctx.records_from_boards(self.pedals)]

    # -- websocket ----------------------------------------------------------
    # (mod.webserver.ServerWebSocket forwards to SESSION; SESSION.host methods
    # are patched via the class, so the websocket needs no extra patch.  The
    # `param_set` broadcast from SESSION.msg_callback_broadcast goes through
    # the patched h.msg_callback (substituted to browser ids).

    # -- state ----------------------------------------------------------------
    def persist_state(self) -> None:
        running = host_running(self.host_addr)
        pid = host_pid()
        if self.prev_pid is not None and pid != self.prev_pid and running:
            self.on_host_restart()
        self.prev_pid = pid
        pb = self.pedalplan
        boards = pb.load_boards(self.pedals)
        write_state(
            mod_ui_running=True,
            mod_host_running=running,
            fallback=False,
            port=self.port,
            pedals=str(self.pedals),
            open_board=self.ctx.STATE.open_board,
            selected_board=ctx_selected_board(self.pedals),
            boards=[b["name"] for b in boards],
        )

    def on_host_restart(self) -> None:
        """mod-host was killed/restarted while WEB is active: re-sync the
        planner from the generated files (no duplicate adds)."""
        log("mod-host restarted; re-syncing the planner from PEDALS")
        if self.host is None or not self.edit_bus:
            return
        try:
            self.host.init_from_disk(fast=True)
            # a bare mod-host restart is empty: re-apply the generator's
            # Initialise (`cfgEffects --generated`), which is idempotent
            if (self.pedals / "Initialise").exists():
                subprocess.Popen([str(REPO / "cfgEffects"), "--generated"], cwd=str(REPO),
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 stdin=subprocess.DEVNULL, close_fds=True)
        except Exception as e:
            print("Error mod-ui-bridge: host restart:", e, file=sys.stderr, flush=True)

    def start_timers(self) -> None:
        from tornado.ioloop import PeriodicCallback
        self.state_timer = PeriodicCallback(self.persist_state, 1000)
        self.state_timer.start()
        self.persist_state()

    def stop_timers(self) -> None:
        if self.state_timer is not None:
            self.state_timer.stop()


def ctx_selected_board(pedals: Path) -> str | None:
    """The board assigned to the selected switch (.state `selected`)."""
    import pedalplan
    sel = pedalplan.selected_slot(pedals)
    if sel is None:
        return None
    for s in pedalplan.load_switches(pedals).get("slots", []):
        try:
            if int(s.get("slot", 0)) == sel:
                return s.get("board")
        except (TypeError, ValueError):
            continue
    return None


def _replace_routes(bridge: Bridge, pattern: str, handler) -> None:
    """Swap the handler class of a regex route in mod-ui's application."""
    app = bridge.webserver.application
    for rules in _rule_lists(app):
        for rule in rules:
            rx = getattr(rule, "regex", None)
            if rx is not None and rx.pattern == pattern:
                rule.target = handler


def _rule_lists(app):
    """The UrlSpec lists of a tornado 4.x Application."""
    out = []
    wr = getattr(app, "wildcard_router", None)
    if wr is not None and hasattr(wr, "rules"):
        out.append(wr.rules)
    if hasattr(app, "handlers") and isinstance(app.handlers, list):
        out.append(app.handlers)
    return out


def _add_routes(bridge: Bridge, routes) -> None:
    from tornado.web import URLSpec
    for pattern, handler in routes:
        spec = URLSpec(pattern, handler)
        for rules in _rule_lists(bridge.webserver.application):
            rules.insert(0, spec)


def patch_webserver(bridge: Bridge) -> None:
    """Handler patches on mod-ui's application where the upstream handler
    would read/write the old pedalboard directory or the bank files:
    - /pedalboard/list   (PEDALS boards; the selected switch's board flagged)
    - /pedalboard/remove/ (delete the PEDALS board JSON)
    - /pedalboard/factorycopy/ (copy a PEDALS board as a new JSON board)
    - /pedalboard/image/  (mirror bundle image; the mirror is re-synced)
    - /api/state, /api/live (small JSON API like the fallback editor:
      the Web overlay's state and a LIVE pill in the header)
    """
    ws = bridge.webserver
    ctx = bridge.ctx
    pb = bridge.pedalplan

    def pedalboard_list_get(self):
        ctx.mirror_sync(bridge.pedals, bridge.mirror)
        records = ctx.records_from_boards(bridge.pedals)
        sel = ctx_selected_board(bridge.pedals)
        for r in records:
            name = None if r["title"] == "Default" else (ctx.board_name_for_title(r["title"]) or r["title"])
            if sel is not None and name == sel:
                r["selected"] = True
        self.write(records)

    ws.PedalboardList.get = pedalboard_list_get

    def pedalboard_remove_get(self):
        bundlepath = self.get_argument("bundlepath")
        name = ctx.board_name_from_bundle(os.path.abspath(bundlepath)) or ctx.board_name_from_bundle(bundlepath)
        if name is None:
            self.write(False)
            return
        b = pb.find_board(pb.load_boards(bridge.pedals), name)
        if b is None:
            self.write(False)
            return
        f = b.get("_file")
        if f:
            try:
                (pb.boards_dir(bridge.pedals) / f).unlink()
            except OSError:
                pass
        sw = pb.load_switches(bridge.pedals)
        changed = False
        for s in sw.get("slots", []):
            if s.get("board") == name:
                s["board"] = None
                changed = True
        if changed:
            pb.write_atomic(bridge.pedals / "switches.json", json.dumps(sw, indent=2) + "\n")
        warn = pb.regen_files(bridge.pedals)
        if warn:
            print("Error mod-ui-bridge: remove:", warn, file=sys.stderr, flush=True)
        was_open = ctx.STATE.open_board == name
        if was_open:
            ctx.STATE.open_board = None
            ctx.STATE.open_slot = None
            bridge.ids = {}
        if bridge.host is not None and bridge.edit_bus:
            try:
                bridge.host.transact(pb.load_boards(bridge.pedals), pb.load_switches(bridge.pedals), None)
            except Exception as e:
                print("Error mod-ui-bridge: remove transact:", e, file=sys.stderr, flush=True)
        try:
            import shutil
            p = ctx.bundle_dir(bridge.mirror, ctx.board_title(name))
            if p.is_dir():
                shutil.rmtree(p)
        except OSError:
            pass
        self.write(True)

    ws.PedalboardRemove.get = pedalboard_remove_get

    def factorycopy_get(self):
        bundlepath = self.get_argument("bundlepath")
        title = self.get_argument("title")
        ctx.mirror_sync(bridge.pedals, bridge.mirror)
        name = ctx.board_name_from_bundle(os.path.abspath(bundlepath))
        newtitle = ws.get_unique_name(title, ws.get_all_user_pedalboard_names()) or title
        old = pb.find_board(pb.load_boards(bridge.pedals), name) if name else None
        if old is not None:
            board = ctx.board_from_plugins(newtitle, models_from_board(pb, old), None)
        else:
            board = {"version": 1, "name": newtitle, "plugins": []}
        board["name"] = newtitle
        try:
            ctx.save_board_to_pedals(board, None, bridge.pedals)
        except Exception as e:
            print("Error mod-ui-bridge: factorycopy:", e, file=sys.stderr, flush=True)
            self.write(False)
            return
        newbundle = ctx.write_bundle(board, newtitle, bridge.mirror)
        pedalboard = ctx.info_from_board(board, newtitle)
        pedalboard["bundlepath"] = str(newbundle)
        pedalboard["title"] = newtitle
        self.write(pedalboard)

    ws.PedalboardFactoryCopy.get = factorycopy_get

    # images: always from the (freshly synced) mirror bundle / default icon
    class _PedalboardImage(ws.TimelessStaticFileHandler):
        def initialize(self):
            bundlepath = self.get_argument("bundlepath")
            ctx.mirror_sync(bridge.pedals, bridge.mirror)
            name = ctx.board_name_from_bundle(os.path.abspath(bundlepath))
            bdir = ctx.bundle_dir(bridge.mirror, ctx.board_title(name)) if name else ctx.ensure_default_bundle(bridge.mirror)
            if not bdir.is_dir():
                bdir = ctx.ensure_default_bundle(bridge.mirror)
            self._bridge_dir = str(bdir)
            return ws.TimelessStaticFileHandler.initialize(self, self._bridge_dir)

        def parse_url_path(self, image):
            p = os.path.join(self._bridge_dir, "%s.png" % image)
            if os.path.exists(p):
                return p
            return ws.DEFAULT_ICON_IMAGE.get(image, os.path.join(self._bridge_dir, "thumbnail.png"))

    _replace_routes(bridge, r"/pedalboard/image/(screenshot|thumbnail).png", _PedalboardImage)

    # PedalboardLoadWeb (upload of a mod-ui .tar.gz bundle) is not the PEDALS
    # format
    def load_web_post(self, sessionid=None):
        self.write({"ok": False, "error": "120Pedal: boards are files in PEDALS/boards"})

    ws.PedalboardLoadWeb.post = load_web_post

    # the snapshot save handlers write the mirror bundle's snapshots.json
    # (works upstream via SESSION.host.save_snapshots_to_disk, since the open
    # board's `pedalboard_path` is the mirror bundle)

    # small "LIVE" pill in the page header (mod-ui's own UI has no LIVE):
    # POSTs /api/live -> examples/qzn3t restarts the pedals with the saved
    # files (the same as the Pi overlay's LIVE button)
    if not getattr(ws, "_bridge_pill_installed", False):
        ws._bridge_pill_installed = True
        _live_pill = (
            b'<style>#bridge-live-pill{position:fixed;left:10px;bottom:10px;z-index:99999;'
            b'background:#27c07a;color:#07130c;border:0;border-radius:16px;padding:6px 14px;'
            b'font:600 13px sans-serif;cursor:pointer;box-shadow:0 1px 4px #0008}'
            b'#bridge-live-pill:active{background:#1e9a60}</style>'
            b'<button id="bridge-live-pill" title="Stop mod-ui and return to the pedals '
            b'(examples/qzn3t)">LIVE</button>'
            b'<script>(function(){var b=document.getElementById("bridge-live-pill");'
            b'b.addEventListener("click",function(){b.textContent="LIVE...";'
            b'fetch("/api/live",{method:"POST"}).then(function(r){return r.json()})'
            b'.then(function(j){b.textContent=j.ok?"LIVE: starting":"LIVE failed";'
            b'setTimeout(function(){b.textContent="LIVE"},3000)})'
            b'.catch(function(){b.textContent="LIVE failed";setTimeout(function(){b.textContent="LIVE"},3000)})'
            b'})})();</script>'
        )
        orig_loader = ws.Loader

        class _PillTemplate:
            def __init__(self, tmpl):
                self._tmpl = tmpl

            def generate(self, **kw):
                out = self._tmpl.generate(**kw)
                if isinstance(out, bytes) and b"</body>" in out and b"bridge-live-pill" not in out:
                    out = out.replace(b"</body>", _live_pill + b"</body>", 1)
                return out

        class _PillLoader(orig_loader):
            def load(self, name, *a, **kw):
                tmpl = orig_loader.load(self, name, *a, **kw)
                if name in ("index.html",) or str(name).endswith("/index.html"):
                    return _PillTemplate(tmpl)
                return tmpl

        ws.Loader = _PillLoader

    class _ApiState(ws.JsonRequestHandler):
        def get(self):
            self.write(bridge_api_state(bridge))

    class _ApiLive(ws.JsonRequestHandler):
        def post(self):
            self.write(live_action(bridge))

    _add_routes(bridge, [(r"/api/state/?", _ApiState), (r"/api/live/?", _ApiLive)])


def live_action(bridge: Bridge) -> dict:
    """The LIVE button: save everything, then run examples/qzn3t (true) as
    the GUI's mode toggle would."""
    bridge.flush_persist()
    bridge.ctx.mirror_sync(bridge.pedals, bridge.mirror)
    err = bridge.pedalplan.regen_files(bridge.pedals)
    try:
        subprocess.Popen([str(REPO / "examples" / "qzn3t")],
                         cwd=str(REPO),
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                         stdin=subprocess.DEVNULL, close_fds=True, start_new_session=True)
        return {"ok": True, "warning": err}
    except Exception as e:
        return {"ok": False, "error": str(e)}


def bridge_api_state(bridge: Bridge) -> dict:
    ctx = bridge.ctx
    pb = bridge.pedalplan
    ctx.mirror_sync(bridge.pedals, bridge.mirror)
    sw = pb.load_switches(bridge.pedals)
    st = pb.load_state_file(bridge.pedals)
    sel = pb.selected_slot(bridge.pedals)
    sel_board = None
    for s in sw.get("slots", []):
        if sel is not None and int(s.get("slot", 0)) == sel:
            sel_board = s.get("board")
            break
    return {
        "pedals": str(bridge.pedals),
        "host": bridge.host_addr,
        "host_running": host_running(bridge.host_addr),
        "mod_host_running": host_running(bridge.host_addr),
        "mod_ui_running": True,
        "fallback": False,
        "selected_slot": sel,
        "selected_board": sel_board,
        "open_board": ctx.STATE.open_board,
        "switches": sw.get("slots", []),
        "slot_count": pb.slot_count(sw),
        "boards": [{k: v for k, v in b.items() if not k.startswith("_")} for b in pb.load_boards(bridge.pedals)],
        "master": st.get("master"),
    }


def models_from_board(pb, board: dict) -> list[dict]:
    """mod-ui-style plugin models from a PEDALS board dict (copy source)."""
    lay = []
    from bridge_ctx import board_layout
    lay = board_layout(board) if board.get("plugins") else []
    out = []
    for i, p in enumerate(board.get("plugins", [])):
        params = p.get("params") or {}
        cur = {k: float(v) for k, v in params.items() if k != ":bypass"}
        x, y = (lay[i] if i < len(lay) and lay[i] else
                (40.0 + (i % 4) * 150.0, 20.0 + (i // 4) * 170.0))
        out.append({
            "uri": p.get("uri", ""),
            "bypassed": float(params.get(":bypass", 0.0)) >= 0.5,
            "x": x, "y": y, "current_ports": cur,
        })
    return out


# ---------------------------------------------------------------------------
# server
# ---------------------------------------------------------------------------

def run_bridge(args) -> int:
    # Always dump the Python stack on a fatal signal (SIGSEGV etc. — e.g.
    # a lilv/libmod_utils crash in a handler) and on `kill -USR1 <pid>`:
    # the traceback goes to stderr (journalctl -u modep-mod-ui).  Cheap and
    # the only clue when the C stack segfaults inside a request handler.
    import faulthandler
    faulthandler.enable()
    faulthandler.register(signal.SIGUSR1, all_threads=True)
    pedals = Path(args.pedals_dir)
    data_dir = Path(args.data_dir)
    setup_environment(pedals, args.port, data_dir)
    bridge = Bridge(pedals=pedals, data_dir=data_dir, port=args.port, bind=args.bind,
                    host_addr=args.host, edit_bus=not args.no_edit_bus)
    bridge.install()
    patch_webserver(bridge)
    ws = bridge.webserver
    # mod-ui's prepare() without `application.listen` (we bind ourselves so
    # that port 80 works as user `puppy` after the sysctl in ensure_port)
    ws.check_environment()
    ws.lv2_init()
    ws.gState.favorites = []
    if args.no_listen:
        bridge.persist_state()
        return 0
    import signal as _sig
    from modtools.utils import set_process_name

    def _term(signum, frame):
        try:
            bridge.flush_persist()
            bridge.stop_timers()
            remove_state()
        finally:
            os._exit(0)

    _sig.signal(_sig.SIGTERM, _term)
    _sig.signal(_sig.SIGINT, _term)
    try:
        set_process_name("mod-ui")
    except Exception:
        pass
    sock = _bind_socket(args.bind, args.port)
    from tornado.httpserver import HTTPServer
    from tornado.ioloop import IOLoop
    server = HTTPServer(ws.application)
    server.add_sockets([sock])
    ioloop = IOLoop.instance()

    def checkhost():
        h = ws.SESSION.host
        if h.readsock is None or h.writesock is None:
            if h.readsock is None:
                print("Readsock none")
            if h.writesock is None:
                print("Writesock none")
        elif not h.connected:
            ioloop.call_later(0.2, checkhost)

    ioloop.add_callback(checkhost)
    bridge.start_timers()
    log(f"serving {pedals} on http://{args.bind}:{args.port}/ (mod-host {args.host}, mirror {bridge.mirror})")
    ioloop.start()
    return 0


def _bind_socket(bind: str, port: int):
    import socket as _s
    s = _s.socket(_s.AF_INET, _s.SOCK_STREAM)
    s.setsockopt(_s.SOL_SOCKET, _s.SO_REUSEADDR, 1)
    try:
        s.bind((bind or "0.0.0.0", port))
    except PermissionError:
        if port >= 1024:
            raise
        subprocess.run(["sudo", "-n", "sysctl", "-qw", f"net.ipv4.ip_unprivileged_port_start={min(port, 80)}"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
        s.bind((bind or "0.0.0.0", port))
    s.listen(128)
    s.setblocking(False)
    return s


def ensure_port(port: int, bind: str) -> None:
    """Make sure we may bind `port` (port 80 as user): probe once, and set
    `net.ipv4.ip_unprivileged_port_start` via sudo -n sysctl when needed."""
    if port >= 1024:
        return
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            s.bind((bind or "0.0.0.0", port))
        finally:
            s.close()
    except PermissionError:
        subprocess.run(["sudo", "-n", "sysctl", "-qw", f"net.ipv4.ip_unprivileged_port_start={min(port, 80)}"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)


def main(argv=None) -> int:
    if os.environ.get("MOD_UI_FORCE_FALLBACK") == "1" and "--fallback" not in (argv or sys.argv[1:]):
        a = argparse.Namespace(port=int(os.environ.get("MOD_UI_PORT") or 80), bind="0.0.0.0",
                               pedals_dir=os.environ.get("QZN3T_PEDALS_DIR") or str(REPO / "PEDALS"),
                               host=os.environ.get("MOD_HOST_ADDR") or "127.0.0.1:5555",
                               no_edit_bus=False)
        return run_fallback(a)
    ap = argparse.ArgumentParser(description="120Pedal mod-ui bridge")
    ap.add_argument("--port", type=int, default=int(os.environ.get("MOD_UI_PORT") or 80))
    ap.add_argument("--bind", default="0.0.0.0")
    ap.add_argument("--pedals-dir", default=os.environ.get("QZN3T_PEDALS_DIR") or str(REPO / "PEDALS"))
    ap.add_argument("--data-dir", default=os.environ.get("MOD_DATA_DIR") or str(Path.home() / ".cache" / "120pedal" / "mod-ui"))
    ap.add_argument("--host", default=os.environ.get("MOD_HOST_ADDR") or "127.0.0.1:5555")
    ap.add_argument("--no-edit-bus", action="store_true", help="do not touch mod-host at all")
    ap.add_argument("--no-listen", action="store_true", help="self-check: patch and exit")
    ap.add_argument("--state-file", default=os.environ.get("MOD_UI_STATE_FILE") or "")
    ap.add_argument("--fallback", action="store_true", help="run tools/pedal-web/mod-ui instead")
    a = ap.parse_args(argv)
    if a.state_file:
        os.environ["MOD_UI_STATE_FILE"] = a.state_file
    if a.fallback:
        return run_fallback(a)
    ensure_port(a.port, a.bind)
    return run_bridge(a)


def run_fallback(a) -> int:
    """The stdlib-Python fallback editor (tools/pedal-web/mod-ui) — used when
    the submodule/venv is unavailable (see examples/mod-ui)."""
    script = REPO / "tools" / "pedal-web" / "mod-ui"
    cmd = [sys.executable, str(script), "--port", str(a.port), "--bind", a.bind,
           "--pedals-dir", str(a.pedals_dir), "--host", a.host]
    if a.no_edit_bus:
        cmd.append("--no-edit-bus")
    write_state(mod_ui_running=True, mod_host_running=host_running(a.host), fallback=True,
                port=a.port, pedals=str(a.pedals_dir))
    proc = subprocess.Popen(cmd)

    def _term(signum, frame):
        try:
            proc.terminate()
            proc.wait(timeout=3)
        except Exception:
            try:
                proc.kill()
            except Exception:
                pass
        finally:
            remove_state()
            os._exit(0)

    signal.signal(signal.SIGTERM, _term)
    signal.signal(signal.SIGINT, _term)
    try:
        rc = proc.wait()
    finally:
        remove_state()
    return rc


if __name__ == "__main__":
    sys.exit(main())
