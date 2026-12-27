#!/usr/bin/env python3
"""120Pedal planner (a port of gui/src/lv2/plan.rs) and PEDALS JSON storage.

Shared by the real mod-ui bridge (tools/mod-ui/mod-ui-bridge.py) and the
fallback web editor (tools/pedal-web/mod-ui):

- PEDALS JSON files: `PEDALS/boards/<name>.json`, `switches.json`, `.state`
  (the same format as pedal_state/src/boards.rs), written atomically; plus
  the board-file writers the local editor uses and `lv2-sets write`.
- mod-host TCP client (one short-lived connection per request, NUL
  terminated, `resp <n> [value]`).
- the pure planner `target_state(...)` / `plan_ops(...)` and the live host
  runner `Host` (instance allocation `(slot-1)*8+1+i`, edit-bus audition on
  mixer input 9 at `EDIT_BUS_KEY`, selected route untouched, rollback is
  "don't commit the planned state when an op fails").
"""
from __future__ import annotations

import json
import os
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent

DEFAULT_PEDALS = Path(os.environ.get("QZN3T_PEDALS_DIR") or (REPO / "PEDALS"))
DEFAULT_HOST = os.environ.get("MOD_HOST_ADDR") or "127.0.0.1:5555"
EDIT_BUS_CHANNEL = 9
SLOT_STRIDE = 8
EDIT_BUS_KEY = 255
# Where the auditioned (open) board's output goes: in LIVE the mixer's
# edit-bus channel; in WEB there is no mixer (examples/mod-ui stops pd) so
# mod-host's monitor input (what mod-ui's `/graph/playback_1` maps to via
# `_fix_host_connection_port`), which the monitor client plays out of
# `system:playback_1`.
AUDITION_TARGET_MIXER = f"qzn3t_mixer:input_{EDIT_BUS_CHANNEL}"
AUDITION_TARGET_WEB = "mod-monitor:in_1"
_mixer_alive: tuple[float, bool] = (0.0, False)


def mixer_running() -> bool:
    """True when the LIVE-mode mixer (`qzn3t_mixer`, pd) is on JACK."""
    global _mixer_alive
    now = time.monotonic()
    if now - _mixer_alive[0] < 1.0:
        return _mixer_alive[1]
    try:
        # NB jack_lsp exits 0 with no output when the port does not exist:
        # look at what it printed, not at the exit code
        r = subprocess.run(["jack_lsp", f"qzn3t_mixer:input_{EDIT_BUS_CHANNEL}"],
                           capture_output=True, text=True, timeout=2)
        alive = f"qzn3t_mixer:input_{EDIT_BUS_CHANNEL}" in r.stdout.split()
    except Exception:
        alive = False
    _mixer_alive = (now, alive)
    return alive


def audition_target() -> str:
    return AUDITION_TARGET_MIXER if mixer_running() else AUDITION_TARGET_WEB


def jack_connections_to(port: str) -> list[str]:
    """The ports connected to JACK port `port` (`jack_lsp -c <port>`)."""
    try:
        r = subprocess.run(["jack_lsp", "-c", port], capture_output=True, text=True, timeout=2)
    except Exception:
        return []
    if r.returncode != 0:
        return []
    out = []
    for line in r.stdout.splitlines()[1:]:
        p = line.strip()
        if p:
            out.append(p)
    return out


# ---------------------------------------------------------------------------
# PEDALS JSON files (same format as pedal_state/src/boards.rs)
# ---------------------------------------------------------------------------

def load_json(path: Path, default):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError:
        return default
    except Exception as e:  # corrupt file: keep serving, report in the log
        print(f"Error pedal-web: {path}: {e}", file=sys.stderr)
        return default


def write_atomic(path: Path, text: str):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=str(path.parent), prefix=".tmp-", suffix=".json")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def boards_dir(pedals_dir: Path | None = None) -> Path:
    return (Path(pedals_dir) if pedals_dir is not None else PEDALS) / "boards"


def load_boards(pedals_dir: Path | None = None) -> list[dict]:
    out = []
    d = boards_dir(pedals_dir)
    if not d.is_dir():
        return out
    for p in sorted(d.glob("*.json")):
        b = load_json(p, None)
        if not isinstance(b, dict) or "plugins" not in b:
            continue
        b.setdefault("version", 1)
        b.setdefault("name", p.stem)
        b.setdefault("plugins", [])
        b["_file"] = p.name
        out.append(b)
    out.sort(key=lambda b: b["name"].lower())
    return out


def find_board(boards: list[dict], name: str | None):
    if name is None:
        return None
    for b in boards:
        if b.get("name") == name:
            return b
    return None


def load_switches(pedals_dir: Path | None = None) -> dict:
    sw = load_json((Path(pedals_dir) if pedals_dir is not None else PEDALS) / "switches.json", None)
    if not isinstance(sw, dict):
        sw = {"version": 1, "slots": []}
    sw.setdefault("version", 1)
    sw.setdefault("slots", [])
    return sw


def save_switches(sw: dict):
    write_atomic(PEDALS / "switches.json", json.dumps(sw, indent=2) + "\n")


def load_state_file(pedals_dir: Path | None = None) -> dict:
    st = load_json((Path(pedals_dir) if pedals_dir is not None else PEDALS) / ".state", {}) or {}
    return st if isinstance(st, dict) else {}


def selected_slot(pedals_dir: Path | None = None) -> int | None:
    st = load_state_file(pedals_dir)
    sel = st.get("selected")
    try:
        return int(sel) if sel is not None else None
    except (TypeError, ValueError):
        return None


def slot_count(sw: dict) -> int:
    n = 0
    for s in sw.get("slots", []):
        try:
            n = max(n, int(s.get("slot", 0)))
        except (TypeError, ValueError):
            pass
    if n == 0:
        cfg = PEDALS / "pedal.cfg"
        if cfg.exists():
            nums = [int(m.group(1)) for m in re.finditer(r"^j\s+(?:LV2|MONO)\s+(\d+)", cfg.read_text(), re.M)]
            n = max(nums) if nums else 0
    return n or 4


def board_file_for(name: str, pedals_dir: Path | None = None) -> Path | None:
    """The file that already holds the board named `name` (matched by the
    name inside the JSON, so "Overdrive Delay.json" keeps its space)."""
    for p in sorted(boards_dir(pedals_dir).glob("*.json")):
        old = load_json(p, None)
        if isinstance(old, dict) and old.get("name") == name:
            return p
    return None


def save_board_file(board: dict, pedals_dir: Path | None = None) -> Path:
    d = Path(pedals_dir) if pedals_dir is not None else PEDALS
    b = {k: v for k, v in board.items() if not k.startswith("_")}
    text = json.dumps(b, indent=2) + "\n"
    existing = board_file_for(b["name"], d)
    if existing is not None:
        write_atomic(existing, text)
        return existing
    p = boards_dir(d) / (str(b["name"]).replace("/", "_").replace("\\", "_") + ".json")
    write_atomic(p, text)
    return p


def regen_files(pedals_dir: Path | None = None) -> str | None:
    """Regenerate Initialise / pedal_<N> / .names / pedal.cfg (lv2-sets write)."""
    d = Path(pedals_dir) if pedals_dir is not None else PEDALS
    for cand in (REPO / "lv2-sets" / "target" / "release" / "lv2-sets",
                 REPO / "lv2-sets" / "target" / "debug" / "lv2-sets"):
        if cand.exists():
            try:
                r = subprocess.run([str(cand), "write", "--pedals-dir", str(d)],
                                   capture_output=True, text=True, timeout=30)
                if r.returncode != 0:
                    return (r.stderr or r.stdout).strip() or "lv2-sets write failed"
                return None
            except Exception as e:
                return f"lv2-sets write: {e}"
    return "lv2-sets binary not found (cargo build --release in lv2-sets/)"


# ---------------------------------------------------------------------------
# mod-host client: one short-lived connection per request, NUL terminated
# ---------------------------------------------------------------------------

class ModHost:
    def __init__(self, addr: str):
        self.addr = addr
        host, _, port = addr.rpartition(":")
        self.host = host or "127.0.0.1"
        self.port = int(port or 5555)

    def request(self, cmd: str, timeout: float = 1.5) -> tuple[bool, str]:
        """Run one command.  Returns (ok, text) where text is the reply
        (`resp <code>[ <value>]` or bare `-code`); an error code of mod-host
        (negative `resp -N`) is NOT an exception here: callers inspect it.
        Returns (False, text) only on a transport failure / empty reply."""
        try:
            with socket.create_connection((self.host, self.port), timeout=timeout) as s:
                s.settimeout(timeout)
                s.sendall(cmd.encode() + b"\0")
                chunks = []
                while True:
                    try:
                        d = s.recv(4096)
                    except socket.timeout:
                        break
                    if not d:
                        break
                    if b"\0" in d:
                        chunks.append(d.split(b"\0")[0])
                        break
                    chunks.append(d)
                resp = b"".join(chunks).decode(errors="replace").strip()
        except OSError as e:
            return False, f"transport error: {e}"
        if not resp:
            return False, "no response from mod-host"
        return True, resp

    def running(self, retries: int = 0) -> bool:
        # `param_get` answers `resp 0 <v>` for an existing instance and
        # `resp -3` (instance non exists) when mod-host is up; no answer at
        # all means mod-host is not running.  `retries > 0` waits for a
        # mod-host that is (re)starting (entering WEB restarts it).
        for i in range(retries + 1):
            ok, _ = self.request("param_get 1 :bypass", timeout=0.5)
            if ok:
                return True
            if i < retries:
                time.sleep(0.4)
        return False


def resp_code(text: str) -> int | None:
    """Response code: `resp <n> ...` → n, bare `-<n>` → -n, a bare number
    (add's instance) → positive, anything else (e.g. `not found`) → None."""
    if text.startswith("resp "):
        return parse_int(text.split(None, 2)[1:2])
    if text.startswith("-"):
        return parse_int(text[1:2])
    if text[:1].isdigit():
        return parse_int(text)
    return None


def parse_int(tok) -> int | None:
    try:
        return int(tok[0] if isinstance(tok, list) else tok)
    except (ValueError, TypeError, IndexError):
        return None


def resp_ok(text: str) -> bool:
    c = resp_code(text)
    return c is not None and c >= 0


def resp_value(text: str) -> str:
    """The value part of `resp 0 <value>`."""
    parts = text.split(None, 2)
    return parts[2].strip() if len(parts) > 2 else ""


# ---------------------------------------------------------------------------
# Host state + planner: a port of gui/src/lv2/plan.rs and lv2/mod.rs
# ---------------------------------------------------------------------------

def fmt_f32(v: float) -> float:
    # parameters travel as f32 on the Rust side (serde_json emits the shortest
    # repr that round-trips through f32); compare as f32
    import struct
    return struct.unpack("f", struct.pack("f", float(v)))[0]


def params_equal(a: dict, b: dict) -> bool:
    if set(a) != set(b):
        return False
    return all(fmt_f32(a[k]) == fmt_f32(b[k]) for k in a)


def internal_links(board: dict, inst: list[int]) -> set[tuple[str, str]]:
    """Internal chain links (implicit serial chain; explicit pipes)."""
    out: set[tuple[str, str]] = set()
    plugins = board.get("plugins", [])
    if len(inst) != len(plugins) or not inst:
        return out
    pipes = board.get("pipes") or []
    if not pipes:
        for a, b in zip(inst, inst[1:]):
            out.add((f"effect_{a}:out", f"effect_{b}:in"))
        return out
    for tail, head in ((p[0], p[1]) for p in pipes if len(p) == 2):
        t, h = resolve_endpoint(tail, inst), resolve_endpoint(head, inst)
        if t.startswith("system:") or h.startswith("system:") or "qzn3t_mixer:" in (t, h):
            continue
        out.add((t, h))
    return out


def resolve_endpoint(end: str, inst: list[int]) -> str:
    if "/" in end:
        idx, port = end.split("/", 1)
        if idx.isdigit() and int(idx) < len(inst):
            return f"effect_{inst[int(idx)]}:{port}"
    if end.startswith("qzn3t_mixer:") or end.startswith("system:"):
        return end
    if end.startswith("capture_") or end.startswith("playback_"):
        return f"system:{end}"
    return end


def activation_links(board: dict, inst: list[int], dst: str) -> list[tuple[str, str]]:
    links: list[tuple[str, str]] = []
    plugins = board.get("plugins", [])
    if len(inst) != len(plugins) or not inst:
        return links
    first, last = inst[0], inst[-1]
    pipes = board.get("pipes") or []
    if not pipes:
        return [("system:capture_1", f"effect_{first}:in"),
                (f"effect_{last}:out", dst)]
    for tail, head in ((p[0], p[1]) for p in pipes if len(p) == 2):
        t, h = resolve_endpoint(tail, inst), resolve_endpoint(head, inst)
        t_sys = t.startswith("system:")
        h_sys = h.startswith("system:") or h.startswith("qzn3t_mixer:")
        if t_sys or h_sys:
            if h.startswith("system:playback_"):
                links.append((t, dst))
            else:
                links.append((t, h))
    if not any(a.startswith("system:capture_") for a, _ in links):
        links.append(("system:capture_1", f"effect_{first}:in"))
    if not any(b == dst for _, b in links):
        links.append((f"effect_{last}:out", dst))
    return sorted(set(links))


class HostState:
    """What mod-host holds: instances per (slot, index) / edit-bus key,
    internal links, the selected route and the edit bus (plan::HostState)."""

    def __init__(self):
        self.instances: dict[tuple[int, int], int] = {}
        self.internal_links: set[tuple[str, str]] = set()
        self.selected_slot: int | None = None
        self.selected_route: list[tuple[str, str]] = []
        self.edit_bus_board: str | None = None
        self.edit_bus_private: list[int] = []
        self.edit_bus_route: list[tuple[str, str]] = []
        self.slots: list[tuple[int, str | None]] = []  # assignment snapshot


class Target:
    def __init__(self):
        self.instances: dict[tuple[int, int], int] = {}
        self.internal_links: set[tuple[str, str]] = set()
        self.selected_slot: int | None = None
        self.selected_route: list[tuple[str, str]] = []
        self.edit_bus_board: str | None = None
        self.edit_bus_private: list[int] = []
        self.edit_bus_route: list[tuple[str, str]] = []


def target_state(assignment: dict, boards: list[dict], selected: int | None,
                 edit_bus_board: str | None, old: HostState,
                 audition: str = AUDITION_TARGET_MIXER) -> tuple[Target, list[tuple]]:
    by_name = {b["name"]: b for b in boards}
    old_numbers = set(old.instances.values())
    next_free = max(old_numbers, default=0) + 1
    instances: dict[tuple[int, int], int] = {}
    used: set[int] = set()
    prev: dict[tuple[int, int], tuple[str, dict, int]] = {}
    for slot, name in old.slots:
        board = by_name.get(name) if name else None
        if not board:
            continue
        for i, p in enumerate(board.get("plugins", [])):
            n = old.instances.get((slot, i))
            if n is not None:
                prev[(slot, i)] = (p.get("uri", ""), p.get("params", {}), n)
    pending_fresh: list[tuple[int, int]] = []
    for s in assignment.get("slots", []):
        slot = int(s.get("slot", 0))
        name = s.get("board")
        board = by_name.get(name) if name else None
        if not board:
            continue
        base = (slot - 1) * SLOT_STRIDE + 1 if slot > 0 else 1
        for i, p in enumerate(board.get("plugins", [])):
            key = (slot, i)
            pr = prev.get(key)
            if pr and pr[0] == p.get("uri", "") and params_equal(pr[1], p.get("params", {})) and pr[2] not in used:
                used.add(pr[2])
                instances[key] = pr[2]
                continue
            want = base + i
            if want not in used and want not in old_numbers:
                used.add(want)
                instances[key] = want
                continue
            pending_fresh.append(key)
    free_below = sorted(n for n in range(1, next_free) if n not in old_numbers)
    for key in pending_fresh:
        if free_below:
            n = free_below.pop(0)
        else:
            n = next_free
            next_free += 1
        used.add(n)
        instances[key] = n
    if instances:
        next_free = max(next_free, max(instances.values()) + 1)
    bus_private: list[int] = []
    bus_board = by_name.get(edit_bus_board) if edit_bus_board else None
    assigned_names = {s.get("board") for s in assignment.get("slots", [])}
    if bus_board and edit_bus_board not in assigned_names:
        reuse = None
        if old.edit_bus_board == edit_bus_board and len(old.edit_bus_private) == len(bus_board.get("plugins", [])):
            reuse = old.edit_bus_private
        if reuse is not None:
            for i, n in enumerate(reuse):
                instances[(EDIT_BUS_KEY, i)] = n
            bus_private = list(reuse)
        else:
            for i in range(len(bus_board.get("plugins", []))):
                instances[(EDIT_BUS_KEY, i)] = next_free
                bus_private.append(next_free)
                next_free += 1
    internal: set[tuple[str, str]] = set()
    for s in assignment.get("slots", []):
        slot = int(s.get("slot", 0))
        board = by_name.get(s.get("board")) if s.get("board") else None
        if not board:
            continue
        chain = [instances[(slot, i)] for i in range(len(board.get("plugins", []))) if (slot, i) in instances]
        internal |= internal_links(board, chain)
    if bus_board and bus_private:
        internal |= internal_links(bus_board, bus_private)
    selected_route: list[tuple[str, str]] = []
    sel_board = None
    if selected is not None:
        for s in assignment.get("slots", []):
            if int(s.get("slot", 0)) == selected and s.get("board"):
                sel_board = by_name.get(s.get("board"))
                break
        if sel_board:
            chain = [instances[(selected, i)] for i in range(len(sel_board.get("plugins", [])))
                     if (selected, i) in instances]
            selected_route = activation_links(sel_board, chain, f"qzn3t_mixer:input_{selected}")
    edit_bus_route: list[tuple[str, str]] = []
    if bus_board:
        if not bus_private:
            slot = None
            for s in assignment.get("slots", []):
                if s.get("board") == edit_bus_board:
                    slot = int(s.get("slot", 0))
                    break
            chain = [instances[(slot, i)] for i in range(len(bus_board.get("plugins", [])))
                     if slot is not None and (slot, i) in instances]
        else:
            chain = list(bus_private)
        edit_bus_route = activation_links(bus_board, chain, audition)
    t = Target()
    t.instances = instances
    t.internal_links = internal
    t.selected_slot = selected
    t.selected_route = selected_route
    t.edit_bus_board = edit_bus_board
    t.edit_bus_private = bus_private
    t.edit_bus_route = edit_bus_route
    return t, plan_ops(old, t, boards, assignment)


def plan_ops(old: HostState, new: Target, boards: list[dict], assignment: dict) -> list[tuple]:
    """Ordered ops: ("add", instance, uri, params) / ("remove", instance) /
    ("connect", from, to) / ("disconnect", from, to) — as plan::plan_ops."""
    ops: list[tuple] = []
    by_name = {b["name"]: b for b in boards}
    bus_board = new.edit_bus_board

    def plugin_for(key: tuple[int, int]):
        if key[0] == EDIT_BUS_KEY:
            b = by_name.get(bus_board) if bus_board else None
        else:
            nm = None
            for s in assignment.get("slots", []):
                if int(s.get("slot", 0)) == key[0]:
                    nm = s.get("board")
                    break
            b = by_name.get(nm) if nm else None
        if not b:
            return None
        pl = b.get("plugins", [])
        return pl[key[1]] if 0 <= key[1] < len(pl) else None

    to_add = []
    for key, inst in new.instances.items():
        if old.instances.get(key) == inst:
            continue
        p = plugin_for(key)
        if p:
            to_add.append((inst, p))
    to_add.sort(key=lambda x: x[0])
    for inst, p in to_add:
        ops.append(("add", inst, p.get("uri", ""), dict(p.get("params", {}))))
    for link in sorted(new.internal_links):
        if link not in old.internal_links:
            ops.append(("connect", link[0], link[1]))
    old_links = list(old.selected_route) + list(old.edit_bus_route)
    new_links = list(new.selected_route) + list(new.edit_bus_route)
    seen = set()
    for link in old_links:
        if link in new_links:
            continue
        if link not in seen:
            seen.add(link)
            ops.append(("disconnect", link[0], link[1]))
    seen = set()
    for link in new_links:
        if link in old_links:
            continue
        if link not in seen:
            seen.add(link)
            ops.append(("connect", link[0], link[1]))
    for link in sorted(old.internal_links):
        if link not in new.internal_links:
            ops.append(("disconnect", link[0], link[1]))
    to_remove = sorted(inst for key, inst in old.instances.items() if new.instances.get(key) != inst)
    for inst in to_remove:
        ops.append(("remove", inst))
    return ops


def _op_cmd(op: tuple) -> str:
    if op[0] == "add":
        return f"add {op[2]} {op[1]}"
    if op[0] == "remove":
        return f"remove {op[1]}"
    if op[0] in ("connect", "disconnect"):
        return f"{op[0]} {op[1]} {op[2]}"
    raise ValueError(f"unknown op {op!r}")


class Host:
    """The live state and transaction runner (one transaction at a time)."""

    def __init__(self, addr: str, pedals_dir=None):
        self.host = ModHost(addr)
        self.state = HostState()
        self.lock = threading.RLock()
        self.ready = False
        self.pids: frozenset = frozenset()  # mod-host we measured `state` against
        # the PEDALS directory this host plans against (None = pedalplan.PEDALS)
        self.pedals_dir = Path(pedals_dir) if pedals_dir else None

    def pedals(self) -> Path:
        return self.pedals_dir if self.pedals_dir is not None else PEDALS

    def wait_host(self, tries: int = 15) -> bool:
        """Wait (up to ~6 s) for mod-host to answer — it is restarted when
        the GUI enters WEB mode, so the first poll after a WEB tap can hit
        the gap between old and new mod-host."""
        for _ in range(tries):
            if self.host.running():
                return True
            time.sleep(0.4)
        return False

    def init_from_disk(self, fast: bool = False, bootstrap: bool = True):
        """Start from what examples/qzn3t put into mod-host: every assigned
        board loaded, the selected switch's route connected, no edit bus.

        With `bootstrap`, a running mod-host that does not have the assigned
        boards' plugins yet (a test fake host, or a mod-host restarted while
        WEB is active) gets them added/connected through the planner
        (adds/connects only for missing instances — the planner's ops).
        `fast=True` does not wait for a starting mod-host."""
        with self.lock:
            if not fast:
                self.wait_host()
            d = self.pedals()
            boards = load_boards(d)
            assignment = load_switches(d)
            sel = selected_slot(d)
            old = HostState()
            t, _ = target_state(assignment, boards, sel, None, old)
            st = HostState()
            st.instances = t.instances
            st.internal_links = t.internal_links
            st.selected_slot = sel
            st.selected_route = t.selected_route
            st.slots = [(int(s.get("slot", 0)), s.get("board")) for s in assignment.get("slots", [])]
            self.state = st
            self.ready = True
            self.pids = host_pid()
            if bootstrap and self.host.running():
                self._bootstrap(boards, assignment, sel, t)

    def _bootstrap(self, boards, assignment, sel, target) -> None:
        """Add to a running mod-host what the planner's initial state needs
        and the host does not have yet (never an error for existing things)."""
        h = self.host
        if target.instances:
            insts = sorted(set(target.instances.values()))
            # which instances are really there?  `param_get` on an existing
            # instance answers resp 0, on a missing one resp -3
            missing = set()
            for n in insts:
                ok, text = h.request(f"param_get {n} :bypass", timeout=0.5)
                if not ok:
                    return
                c = resp_code(text)
                if c is not None and c < 0:
                    missing.add(n)
            ops = []
            for (slot, i), n in sorted(target.instances.items()):
                if n not in missing:
                    continue
                name = None
                for s in assignment.get("slots", []):
                    if int(s.get("slot", 0)) == slot:
                        name = s.get("board")
                        break
                b = next((x for x in boards if x["name"] == name), None)
                if b is None or i >= len(b.get("plugins", [])):
                    continue
                p = b["plugins"][i]
                ops.append(("add", n, p.get("uri", ""), dict(p.get("params", {}))))
            # read the host's real connections is not possible over text
            # mod-host; connect everything the target needs (already
            # connected answers -205 "already connected" = harmless)
            links = set(target.internal_links) | set(target.selected_route)
            # only needed for the passed state: connect (idempotent)
            added = {op[1] for op in ops}
            if ops:
                self.run_ops_soft(ops)
            if added:
                for (a, b) in sorted(links):
                    if any(a.endswith(f"effect_{n}:in") or a.endswith(f"effect_{n}:out") or
                           b.endswith(f"effect_{n}:in") or b.endswith(f"effect_{n}:out") for n in added):
                        h.request(f"connect {a} {b}", timeout=0.5)

    def run_ops_soft(self, ops: list[tuple]) -> str | None:
        """run_ops without failing on `instance already exists`."""
        return self.run_ops(ops)

    def sync_selected(self):
        """Follow a foot-switch change (.state `selected`): jack_midi has
        rewired the route, the instances are the same."""
        d = self.pedals()
        sel = selected_slot(d)
        if sel == self.state.selected_slot:
            return False
        boards = load_boards(d)
        assignment = load_switches(d)
        by_name = {b["name"]: b for b in boards}
        self.state.selected_slot = sel
        for s in assignment.get("slots", []):
            if int(s.get("slot", 0)) == sel and s.get("board") in by_name:
                b = by_name[s["board"]]
                chain = [self.state.instances[(sel, i)] for i in range(len(b.get("plugins", [])))
                         if (sel, i) in self.state.instances]
                self.state.selected_route = activation_links(b, chain, f"qzn3t_mixer:input_{sel}")
            elif int(s.get("slot", 0)) == sel:
                self.state.selected_route = []
        return True

    def transact(self, boards: list[dict], assignment: dict, edit_bus_board: str | None) -> str | None:
        """Plan and run one transaction; returns an error string or None."""
        with self.lock:
            if not self.ready or (self.pids and host_pid() != self.pids):
                # mod-host was (re)started since we last synced (e.g. LIVE
                # or a RESTART): its instance numbers are the generator's
                self.init_from_disk(fast=True)
            sel = selected_slot(self.pedals())
            if sel != self.state.selected_slot:
                self.sync_selected()
            old = self.state
            target, ops = target_state(assignment, boards, sel, edit_bus_board, old,
                                       audition=audition_target())
            err = None
            if ops and self.host.running():
                err = self.run_ops(ops)
            if err is None:
                ns = HostState()
                ns.instances = target.instances
                ns.internal_links = target.internal_links
                ns.selected_slot = target.selected_slot
                ns.selected_route = target.selected_route
                ns.edit_bus_board = target.edit_bus_board
                ns.edit_bus_private = target.edit_bus_private
                ns.edit_bus_route = target.edit_bus_route
                ns.slots = [(int(s.get("slot", 0)), s.get("board")) for s in assignment.get("slots", [])]
                self.state = ns
            return err

    def run_ops(self, ops: list[tuple]) -> str | None:
        h = self.host
        for op in ops:
            ok, text = h.request(_op_cmd(op))
            if not ok:
                return f"{op[0]}: {text}"
            c = resp_code(text)
            if c is None:
                # `not found` / `ok` style answers: only fine for remove
                if op[0] == "remove" and "not found" in text:
                    continue
                return f"{op[0]} {op[1:]}: {text}"
            if c < 0:
                # mod-host error codes that are harmless here:
                # -2 instance already exists (replaced), -3 instance non
                # exists (remove), -205 already connected, -206 not connected
                harmless = {"add": (-2,), "remove": (-3,), "connect": (-205,),
                            "disconnect": (-206,)}.get(op[0], ())
                if c in harmless:
                    continue
                return f"{op[0]} {op[1:]}: {text}"
            if op[0] == "add":
                _, inst, _uri, params = op
                for sym, val in params.items():
                    ok2, text2 = h.request(f"param_set {inst} {sym} {float(val)}")
                    if not ok2 or not resp_ok(text2):
                        # a non-control symbol is not fatal: keep going
                        continue
        return None

    def live_param(self, instance: int, symbol: str):
        ok, text = self.host.request(f"param_get {instance} {symbol}")
        if not ok or not resp_ok(text):
            return None
        try:
            tok = resp_value(text).split()
            return float(tok[-1]) if tok else None
        except ValueError:
            return None

    def connect(self, port_from: str, port_to: str, timeout: float = 1.5) -> tuple[bool, str]:
        """connect <from> <to> directly (rollback of a failed transaction)."""
        return self.host.request(f"connect {port_from} {port_to}", timeout=timeout)

    def disconnect(self, port_from: str, port_to: str, timeout: float = 1.5) -> tuple[bool, str]:
        return self.host.request(f"disconnect {port_from} {port_to}", timeout=timeout)

    def web_audition_sweep(self, keep: set[int]) -> list[str]:
        """WEB mode: make `mod-monitor:in_1` (the monitor that plays out of
        system:playback_1) and `system:capture_1` connect only to the chain
        `keep` — disconnect any other `effect_N:out`/`effect_N:in` left over
        from a previously open board (the planner's state can drift: a
        mod-host restart, a foot-switch connection left by jack_midi, the
        old target `qzn3t_mixer:input_9`).  Returns the ports disconnected."""
        done: list[str] = []
        for conn in jack_connections_to(AUDITION_TARGET_WEB):
            if conn == "system:capture_1" and not keep:
                # the Default (empty) board's dry pass-through: fine while
                # it is open, not when a real board is playing
                continue
            m = re.match(r"^effect_(\d+):out$", conn)
            if (m and int(m.group(1)) not in keep) or (conn == "system:capture_1" and keep):
                ok, _ = self.disconnect(conn, AUDITION_TARGET_WEB)
                if ok:
                    done.append(f"{conn} -> {AUDITION_TARGET_WEB}")
        for conn in jack_connections_to("system:capture_1"):
            m = re.match(r"^effect_(\d+):in$", conn)
            if m and int(m.group(1)) not in keep:
                ok, _ = self.disconnect("system:capture_1", conn)
                if ok:
                    done.append(f"system:capture_1 -> {conn}")
        return done

    def param_set(self, instance: int, symbol: str, value: float) -> tuple[bool, str]:
        """Send one parameter to a running instance (throttling is the
        caller's business)."""
        return self.host.request(f"param_set {instance} {symbol} {float(value)}")

    def audible_instances(self, board_name: str) -> list[int]:
        """The instances holding `board_name` on the edit bus or the selected
        switch (for param_set / live reads)."""
        with self.lock:
            st = self.state
            if not self.ready:
                return []
            if st.edit_bus_board == board_name:
                if st.edit_bus_private:
                    return list(st.edit_bus_private)
                for s in load_switches(self.pedals()).get("slots", []):
                    if s.get("board") == board_name:
                        slot = int(s.get("slot", 0))
                        return [st.instances[(slot, i)] for i in sorted(
                            k[1] for k in st.instances if k[0] == slot)]
            sel = selected_slot(self.pedals())
            if sel is not None and sel == st.selected_slot:
                for s in load_switches(self.pedals()).get("slots", []):
                    if int(s.get("slot", 0)) == sel and s.get("board") == board_name:
                        return [st.instances[(sel, i)] for i in sorted(
                            k[1] for k in st.instances if k[0] == sel)]
            return []


def host_pid() -> frozenset:
    """The PIDs of the running `mod-host` processes (comm name)."""
    pids = set()
    for p in Path("/proc").iterdir():
        if not p.name.isdigit():
            continue
        try:
            if (p / "comm").read_text().strip() == "mod-host":
                pids.add(int(p.name))
        except OSError:
            continue
    return frozenset(pids)


# Active PEDALS directory and host (set by the server/bridge at start-up)
PEDALS: Path = DEFAULT_PEDALS
HOST: "Host" = None  # type: ignore[assignment]


def init(pedals_dir=None, host_addr=None) -> "Host":
    """Point the module helpers at a PEDALS dir; returns a Host for it."""
    global PEDALS, HOST
    PEDALS = Path(pedals_dir) if pedals_dir else DEFAULT_PEDALS
    HOST = Host(host_addr or DEFAULT_HOST, PEDALS)
    return HOST
