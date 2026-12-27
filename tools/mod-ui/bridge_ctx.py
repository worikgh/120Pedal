#!/usr/bin/env python3
"""120Pedal bridge for the real mod-ui (the `mod-ui/` submodule): context.

The real mod-ui edits pedalboard *bundles* (`~/.pedalboards/<title>.pedalboard/`
= `manifest.ttl` + `<title>.ttl` + `addressings.json` + `snapshots.json`, read
through `modtools.utils.get_pedalboard_info`/`get_all_pedalboards` and
`mod/host.py`) and talks to mod-host directly.  120Pedal's source of truth is
`PEDALS/boards/<name>.json` + `PEDALS/switches.json` (+ `.state`).  The bridge
keeps mod-ui's UI code untouched and redirects its storage + host access:

- **PEDALS JSON** (`pedalplan.py` — the planner ported from `plan.rs`):
  120Pedal board dicts <-> mod-ui bundle `.ttl`s and `get_pedalboard_info`
  structures.  `switches.json` is never edited (renaming a board updates the
  references to it, like the local editor does).
- **Storage redirect** (monkey-patched in `mod-ui-bridge.py`):
  `mod.settings.LV2_PEDALBOARDS_DIR` and the copies in `modtools.utils` /
  `mod.host` point at a private *mirror* (`$MOD_DATA_DIR/pedalboards`) where
  every `PEDALS` board is materialised as a mod-ui bundle.  Reads
  (`get_all_pedalboards`, `get_pedalboard_info`) are answered by this module
  from the JSON (the mirror is re-synced first, so a change made in the local
  editor shows in mod-ui), never from the mirror.  Writes come from mod-ui:
  `Host.save_state_mainfile` (Save) and the other `save_state_*` writers of
  the open bundle, and the mirror's `addressings.json`/`snapshots.json`
  written through `mod.Host.save_state_to_ttl`'s helpers."""
from __future__ import annotations

import copy
import json
import os
import shutil
import struct
import sys
import threading
import zlib
from base64 import b64encode
from pathlib import Path

import pedalplan

DEFAULT_PEDALBOARD = "default.pedalboard"
_URI_PREFIX = "pedals://"
MAX_CANVAS_W = 4096
MAX_CANVAS_H = 2048
AUTO_STEP_X = 150.0
AUTO_STEP_Y = 170.0
# mod-ui reserves these instance numbers for itself (pedalboard / tuner / MIDI clock)
_RESERVED_INSTANCES = (9993, 9994, 9995)


def log(*args):
    """Tagged like the GUI's journal lines (`DBG editor:` / `Error editor:`)."""
    print("DBG mod-ui-bridge:", *args, flush=True)


def log_err(*args):
    print("Error mod-ui-bridge:", *args, file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------
# bridge state
# ---------------------------------------------------------------------------

class BridgeState:
    def __init__(self):
        self.pedals: Path = pedalplan.DEFAULT_PEDALS
        self.mirror: Path | None = None
        self.default_bundle: Path | None = None
        self.lock = threading.RLock()
        self.host: "pedalplan.Host | None" = None
        # mod-ui instance id (= mod-host instance number) -> {"board", "index", "uri"}
        self.instances: dict[int, dict] = {}
        # absolute mirror bundle path -> PEDALS board name (for the open boards)
        self.board_for_bundle: dict[str, str] = {}
        # PEDALS board name of the bundle mod-ui has open (its `pedalboard_path`)
        self.open_board: str | None = None
        # last value the bridge pushed to mod-host for (instance, symbol):
        # mod-ui echoes it back via param_set (host.param_set -> save) and
        # that echo must not be treated as a user change
        self.last_sent: dict[tuple[int, str], float] = {}
        # True while the bridge itself edits host state (mod-ui is updating
        # its own cached plugin data from the rebased numbers)
        self.syncing = False
        # True while mod-ui's `Host.load` runs (its add/connect/param_set
        # commands carry the mod-ui ids, which are not remapped then)
        self.loading = False
        self.first_load = True
        # the slot whose chain the open board's instances are (a slot of the
        # board; None = edit-bus private instances)
        self.open_slot: int | None = None

    def host_obj(self) -> "pedalplan.Host":
        if self.host is None:
            self.host = pedalplan.Host(os.environ.get("MOD_HOST_ADDR") or "127.0.0.1:5555", self.pedals)
        return self.host


STATE = BridgeState()


# ---------------------------------------------------------------------------
# board <-> mod-ui title / bundle / info
# ---------------------------------------------------------------------------

def board_title(name: str) -> str:
    """The mod-ui title of a PEDALS board (the board name).  "Default" is
    reserved for mod-ui's empty pedalboard."""
    t = (name or "").strip()
    if not t:
        t = "Untitled"
    if t.lower() == "default":
        t = "Default (board)"
    return t


def board_name_for_title(title: str) -> str | None:
    """PEDALS board name matching a mod-ui title, if a board has it."""
    if not title or title == "Default":
        return None
    for b in pedalplan.load_boards(STATE.pedals):
        if b["name"] == title or board_title(b["name"]) == title:
            return b["name"]
    return None


def bundle_dir(mirror: Path, title: str) -> Path:
    return Path(mirror) / f"{title}.pedalboard"


def bundle_uri(title: str) -> str:
    return _URI_PREFIX + title


def board_name_from_bundle(bundle) -> str | None:
    """`pedals://<title>` or a mirror bundle path -> PEDALS board name."""
    if not bundle:
        return None
    s = str(bundle)
    if "%" in s:
        try:
            from urllib.parse import unquote
            s = unquote(s)
        except Exception:
            pass
    if s.startswith(_URI_PREFIX):
        t = s[len(_URI_PREFIX):]
        if t.endswith(".pedalboard"):
            t = t[:-len(".pedalboard")]
        if t == DEFAULT_PEDALBOARD:
            return None
        return board_name_for_title(t)
    key = os.path.abspath(s)
    if key in STATE.board_for_bundle:
        return STATE.board_for_bundle[key]
    if key.endswith(".pedalboard"):
        t = os.path.basename(key)[:-len(".pedalboard")]
        if t == DEFAULT_PEDALBOARD:
            return None
        return board_name_for_title(t)
    return None


def is_default_bundle(bundle) -> bool:
    if not bundle:
        return False
    t = str(bundle)
    if t == DEFAULT_PEDALBOARD or t.rstrip("/").endswith("/" + DEFAULT_PEDALBOARD):
        return True
    if t == _URI_PREFIX + DEFAULT_PEDALBOARD:
        return True
    return False


def _clean_params(params) -> dict:
    out = {}
    for k, v in (params or {}).items():
        try:
            f = float(v)
        except (TypeError, ValueError):
            continue
        if str(k) == ":bypass":
            out[str(k)] = 1.0 if f >= 0.5 else 0.0
        else:
            out[str(k)] = pedalplan.fmt_f32(f)
    return out


def _layout_values(spec, count: int) -> list:
    """Stored `layout` (list of [x, y]) -> list of [x, y] / None per plugin."""
    out = [None] * count
    if isinstance(spec, list):
        for i in range(min(count, len(spec))):
            v = spec[i]
            if isinstance(v, (list, tuple)) and len(v) >= 2:
                try:
                    out[i] = [float(v[0]), float(v[1])]
                except (TypeError, ValueError):
                    pass
    return out


def board_layout(board: dict) -> list:
    """[x, y] for every plugin (stored `layout`, auto grid for missing ones)."""
    n = len(board.get("plugins", []))
    lay = _layout_values(board.get("layout"), n)
    if any(v is not None for v in lay):
        for i in range(n):
            if lay[i] is None:
                lay[i] = [40.0 + (i % 4) * AUTO_STEP_X, 20.0 + (i // 4) * AUTO_STEP_Y]
    return lay


def auto_layout(i: int) -> list:
    return [40.0 + (i % 4) * AUTO_STEP_X, 20.0 + (i // 4) * AUTO_STEP_Y]


def _board_size(board: dict) -> tuple[int, int]:
    sz = board.get("size")
    w = h = 0
    if isinstance(sz, dict):
        try:
            w, h = int(sz.get("w", 0) or 0), int(sz.get("h", 0) or 0)
        except (TypeError, ValueError):
            w = h = 0
    if w <= 0 or h <= 0:
        lay = [p for p in board_layout(board) if p]
        if lay:
            w = int(max(x for x, _ in lay) + 240)
            h = int(max(y for _, y in lay) + 280)
        else:
            w, h = 800, 360
    return max(120, min(MAX_CANVAS_W, w)), max(80, min(MAX_CANVAS_H, h))


def _png_1x1(colour: str | None = None) -> bytes:
    """A tiny solid-colour PNG (stdlib only) for boards without a screenshot."""
    try:
        c = (colour or "#2c3440").lstrip("#")
        r, g, b = int(c[0:2], 16), int(c[2:4], 16), int(c[4:6], 16)
    except Exception:
        r, g, b = 0x2C, 0x34, 0x40
    raw = b"\x00" + bytes([r, g, b, 255])

    def chunk(tag, data):
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw))
            + chunk(b"IEND", b""))


_render_lock = threading.Lock()
_render_warned = False


def render_screenshot(bdir: Path, colour: str | None = None) -> bool:
    """Render a board bundle's `screenshot.png` / `thumbnail.png` with
    mod-ui's own renderer (`modtools.pedalboard.take_screenshot`: the
    plugin modgui pictures laid out on the canvas, the jack cables and the
    hardware connectors — what the MOD pedalboard list shows).

    Returns False (and leaves the solid-colour `_png_1x1` images in place)
    when the venv/mod-ui renderer is not available.  The renderer calls
    `lv2_init()` again, which breaks the plugin port cache of the already
    initialised lilv world (`get_plugin_info` then returns empty port lists
    and every cable is skipped with "broken plugin port"), so `lv2_init` is
    stubbed out for the render: the bridge's world is already loaded.
    """
    global _render_warned
    try:
        from modtools import utils as mod_utils  # type: ignore
        from modtools import pedalboard as mod_pb  # type: ignore
        import mod.settings as mod_settings  # type: ignore
    except Exception as e:  # no venv / mod-ui not on sys.path (unit tests)
        if not _render_warned:
            _render_warned = True
            log_err(f"screenshot renderer unavailable ({e}); using colour tiles")
        return False
    with _render_lock:
        orig_init = mod_pb.lv2_init
        # `modtools.pedalboard` binds `get_pedalboard_info` at import time
        # (before the bridge patched it, if it was imported earlier): make it
        # use the bridge's PEDALS-JSON version explicitly (bundle paths with
        # spaces would otherwise go to lilv, which rejects the %20 IRI)
        mod_pb.get_pedalboard_info = mod_utils.get_pedalboard_info
        mod_pb.get_plugin_info = mod_utils.get_plugin_info
        mod_pb.get_plugin_gui = mod_utils.get_plugin_gui
        try:
            mod_pb.lv2_init = lambda: None
            cache = str(Path(mod_settings.CACHE_DIR))
            mod_pb.take_screenshot(str(bdir), mod_settings.HTML_DIR, cache, None)
        except Exception as e:
            import traceback
            log_err(f"screenshot render for {bdir.name} failed: {e}")
            log_err(traceback.format_exc())
            try:
                mod_pb.lv2_init = orig_init
            except Exception:
                pass
            return False
        else:
            mod_pb.lv2_init = orig_init
    shot = bdir / "screenshot.png"
    thumb = bdir / "thumbnail.png"
    if shot.is_file() and thumb.is_file() and shot.stat().st_size > 200 and thumb.stat().st_size > 200:
        return True
    # the renderer gave up (or wrote a tiny image): fall back to the tile
    for name in ("screenshot.png", "thumbnail.png"):
        (bdir / name).write_bytes(_png_1x1(colour))
    return False


def _is_tile_png(path: Path) -> bool:
    """True for the placeholder 1x1 solid-colour PNG (`_png_1x1`), i.e. a
    bundle whose screenshot has not been rendered yet."""
    try:
        data = path.read_bytes()[:24]
    except OSError:
        return True
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        return True
    w, h = struct.unpack(">II", data[16:24])
    return w <= 1 or h <= 1


def _ttl_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace('"', '\\"')


_MANIFEST = """@prefix ingen: <http://drobilla.net/ns/ingen#> .
@prefix lv2:   <http://lv2plug.in/ns/lv2core#> .
@prefix pedal: <http://moddevices.com/ns/modpedal#> .
@prefix rdfs:  <http://www.w3.org/2000/01/rdf-schema#> .

<%s.ttl>
    lv2:prototype ingen:GraphPrototype ;
    a lv2:Plugin ,
        ingen:Graph ,
        pedal:Pedalboard ;
    rdfs:seeAlso <%s.ttl> .
"""

_PREFIX = """@prefix atom:  <http://lv2plug.in/ns/ext/atom#> .
@prefix doap:  <http://usefulinc.com/ns/doap#> .
@prefix ingen: <http://drobilla.net/ns/ingen#> .
@prefix lv2:   <http://lv2plug.in/ns/lv2core#> .
@prefix midi:  <http://lv2plug.in/ns/ext/midi#> .
@prefix mod:   <http://moddevices.com/ns/mod#> .
@prefix pedal: <http://moddevices.com/ns/modpedal#> .
@prefix rdfs:  <http://www.w3.org/2000/01/rdf-schema#> .

"""

_TTL_PORTS = """<capture_1>
    lv2:index 0 ;
    lv2:name "Capture 1" ;
    lv2:portProperty lv2:connectionOptional ;
    lv2:symbol "capture_1" ;
    a lv2:AudioPort ,
        lv2:InputPort .

<capture_2>
    lv2:index 1 ;
    lv2:name "Capture 2" ;
    lv2:portProperty lv2:connectionOptional ;
    lv2:symbol "capture_2" ;
    a lv2:AudioPort ,
        lv2:InputPort .

<playback_1>
    lv2:index 2 ;
    lv2:name "Playback 1" ;
    lv2:portProperty lv2:connectionOptional ;
    lv2:symbol "playback_1" ;
    a lv2:AudioPort ,
        lv2:OutputPort .

<playback_2>
    lv2:index 3 ;
    lv2:name "Playback 2" ;
    lv2:portProperty lv2:connectionOptional ;
    lv2:symbol "playback_2" ;
    a lv2:AudioPort ,
        lv2:OutputPort .

<midi_separated_mode>
    ingen:value 0 ;
    lv2:index 4 ;
    a atom:AtomPort ,
        lv2:InputPort .

"""

def build_board_ttl(board: dict, title: str) -> str:
    """The mod-ui `.ttl` of a PEDALS board (the mirror only; the modtools /
    lilv read it): the upstream `Host.save_state_mainfile` format —
    `<>` graph with `ingen:arc` / `ingen:block` / `lv2:port`,
    `<effect_N>` blocks (instanceNumber = plugin index + 1), the fixed
    hardware ports and the `_:bN` arcs capture_1 -> ... -> playback_1."""
    plugins = board.get("plugins", [])
    lay = board_layout(board)
    w, h = _board_size(board)
    out = [_PREFIX]
    for i, p in enumerate(plugins):
        inst = i + 1
        sym = "effect_%d" % inst
        uri = str(p.get("uri", "")).replace(">", "\\>")
        x, y = lay[i] if i < len(lay) and lay[i] else auto_layout(i)
        params = p.get("params") or {}
        bypassed = float(params.get(":bypass", 0.0)) >= 0.5
        out.append("<%s>\n" % sym)
        out.append("    ingen:canvasX %.1f ;\n" % x)
        out.append("    ingen:canvasY %.1f ;\n" % y)
        out.append("    ingen:enabled %s ;\n" % ("false" if bypassed else "true"))
        out.append("    ingen:polyphonic false ;\n")
        out.append("    lv2:microVersion 0 ;\n")
        out.append("    lv2:minorVersion 0 ;\n")
        out.append("    mod:builderVersion 0 ;\n")
        out.append("    mod:releaseNumber 0 ;\n")
        out.append("    lv2:port <effect_%d/in> ,\n             <effect_%d/out>" % (inst, inst))
        for ps in params:
            out.append(" ,\n             <%s/%s>" % (sym, ps))
        out.append(" ,\n             <%s/:bypass> ;\n" % sym)
        out.append("    lv2:prototype <%s> ;\n" % uri)
        out.append("    pedal:instanceNumber %d ;\n" % inst)
        out.append("    pedal:preset <> ;\n")
        out.append("    a ingen:Block .\n\n")
    for i, p in enumerate(plugins):
        inst = i + 1
        sym = "effect_%d" % inst
        params = p.get("params") or {}
        bypassed = float(params.get(":bypass", 0.0)) >= 0.5
        out.append("<%s/in>\n    a lv2:AudioPort ,\n        lv2:InputPort .\n\n" % sym)
        out.append("<%s/out>\n    a lv2:AudioPort ,\n        lv2:OutputPort .\n\n" % sym)
        for k, v in sorted(params.items()):
            if k == ":bypass":
                continue
            out.append("<%s/%s>\n    ingen:value %f ;\n    a lv2:ControlPort ,\n        lv2:InputPort .\n\n"
                       % (sym, k, float(v)))
        out.append("<%s/:bypass>\n    ingen:value %d ;\n    a lv2:ControlPort ,\n        lv2:InputPort .\n\n"
                   % (sym, 1 if bypassed else 0))
    # arcs: the board's own chain (capture_1 -> effect_1 -> ... -> playback_1)
    arcs = [("capture_1", "effect_1/in")] if plugins else [("capture_1", "playback_1")]
    for i in range(len(plugins) - 1):
        arcs.append(("effect_%d/out" % (i + 1), "effect_%d/in" % (i + 2)))
    if plugins:
        arcs.append(("effect_%d/out" % len(plugins), "playback_1"))
    arc_names = []
    for n, (tail, head) in enumerate(arcs):
        arc_names.append("_:b%d" % (n + 1))
        out.append("_:b%d\n    ingen:tail <%s> ;\n    ingen:head <%s> .\n\n" % (n + 1, tail, head))
    # the graph block (upstream format: subject <>)
    out.append(_TTL_PORTS)
    out.append("<>\n")
    out.append('    doap:name "%s" ;\n' % _ttl_escape(title))
    out.append('    pedal:unitName "120Pedal" ;\n')
    out.append('    pedal:unitModel "120Pedal" ;\n')
    out.append("    pedal:width %d ;\n" % w)
    out.append("    pedal:height %d ;\n" % h)
    out.append("    pedal:addressings <addressings.json> ;\n")
    out.append("    pedal:screenshot <screenshot.png> ;\n")
    out.append("    pedal:thumbnail <thumbnail.png> ;\n")
    out.append("    pedal:version %d ;\n" % (int(board.get("version", 1))))
    out.append("    ingen:polyphony 1 ;\n")
    out.append("    ingen:arc %s ;\n" % " ,\n              ".join(arc_names))
    if plugins:
        out.append("    ingen:block %s ;\n" % " ,\n                ".join("<effect_%d>" % (i + 1) for i in range(len(plugins))))
    out.append("    lv2:port <capture_1> ,\n             <capture_2> ,\n             <playback_1> ,\n"
               "             <playback_2> ,\n             <midi_separated_mode>")
    for i in range(len(plugins)):
        out.append(" ,\n             <effect_%d>" % (i + 1))
    out.append(" ;\n")
    out.append("    lv2:extensionData <http://lv2plug.in/ns/ext/state#interface> ;\n")
    out.append("    a lv2:Plugin ,\n        ingen:Graph ,\n        pedal:Pedalboard .\n")
    return "".join(out)


_TTL_SMALL = _PREFIX + """<capture_1>
    lv2:index 0 ;
    lv2:name "Capture 1" ;
    lv2:portProperty lv2:connectionOptional ;
    lv2:symbol "capture_1" ;
    a lv2:AudioPort ,
        lv2:InputPort .

<playback_1>
    lv2:index 1 ;
    lv2:name "Playback 1" ;
    lv2:portProperty lv2:connectionOptional ;
    lv2:symbol "playback_1" ;
    a lv2:AudioPort ,
        lv2:OutputPort .

<midi_separated_mode>
    ingen:value 0 ;
    lv2:index 2 ;
    a atom:AtomPort ,
        lv2:InputPort .

_:b1
    ingen:tail <capture_1> ;
    ingen:head <playback_1> .

<>
    doap:name "Default" ;
    pedal:width 800 ;
    pedal:height 360 ;
    pedal:addressings <addressings.json> ;
    pedal:screenshot <screenshot.png> ;
    pedal:thumbnail <thumbnail.png> ;
    pedal:version 0 ;
    ingen:polyphony 1 ;
    ingen:arc _:b1 ;
    lv2:port <capture_1> ,
             <playback_1> ,
             <midi_separated_mode> ;
    lv2:extensionData <http://lv2plug.in/ns/ext/state#interface> ;
    a lv2:Plugin ,
        ingen:Graph ,
        pedal:Pedalboard .
"""

_ADDRESSINGS_TEMPLATE = """{
    "/bpm": []
}
"""


def write_bundle(board: dict, title: str | None = None, mirror: Path | None = None) -> Path:
    """(Re)materialise one PEDALS board as its mod-ui bundle in the mirror
    (keeps `snapshots.json`/`addressings.json` if the bundle exists)."""
    mirror = Path(mirror or STATE.mirror)
    title = title or board_title(board.get("name", ""))
    bdir = bundle_dir(mirror, title)
    bdir.mkdir(parents=True, exist_ok=True)
    keep = {}
    for name in ("snapshots.json", "addressings.json"):
        p = bdir / name
        if p.exists():
            try:
                keep[name] = p.read_bytes()
            except OSError:
                pass
    # drop stale files (e.g. a previous .ttl of another title)
    for p in bdir.iterdir():
        if p.is_file():
            try:
                p.unlink()
            except OSError:
                pass
    files = {
        "manifest.ttl": (_MANIFEST % (title, title)).encode(),
        "%s.ttl" % title: build_board_ttl(board, title).encode(),
        "snapshots.json": keep.get("snapshots.json", b'{"current": -1, "snapshots": []}'),
        "addressings.json": keep.get("addressings.json", _ADDRESSINGS_TEMPLATE.encode()),
        "thumbnail.png": _png_1x1(board.get("colour")),
        "screenshot.png": _png_1x1(board.get("colour")),
    }
    for name, data in files.items():
        (bdir / name).write_bytes(data)
    # real pedal picture (modtools renderer); leaves the colour tile when it
    # is not available (tests without the venv)
    render_screenshot(bdir, board.get("colour"))
    STATE.board_for_bundle[str(bdir)] = board.get("name") or title
    return bdir


def ensure_default_bundle(mirror: Path | None = None) -> Path:
    mirror = Path(mirror or STATE.mirror)
    if STATE.default_bundle is None:
        STATE.default_bundle = mirror / DEFAULT_PEDALBOARD
    bdir = STATE.default_bundle
    bdir.mkdir(parents=True, exist_ok=True)
    if not (bdir / "manifest.ttl").exists():
        (bdir / "manifest.ttl").write_text(_MANIFEST % ("default", "default"))
    if not (bdir / "default.ttl").exists():
        (bdir / "default.ttl").write_text(_TTL_SMALL)
    for name in ("snapshots.json", "addressings.json"):
        if not (bdir / name).exists():
            (bdir / name).write_text('{"current": -1, "snapshots": []}' if name.startswith("snap")
                                     else _ADDRESSINGS_TEMPLATE)
    for img in ("thumbnail.png", "screenshot.png"):
        if not (bdir / img).exists():
            (bdir / img).write_bytes(_png_1x1("#3a4552"))
    if _is_tile_png(bdir / "thumbnail.png"):
        render_screenshot(bdir, "#3a4552")
    return bdir


def mirror_sync(pedals: Path | None = None, mirror: Path | None = None) -> None:
    """Make the mirror bundles match `PEDALS/boards/*.json` (source of truth).

    Called before any mod-ui read, so the mirror never holds stale TTLs after
    the local editor (or the fallback web editor) changed the JSON.  Bundles
    are rewritten only when the `.ttl` differs; deleted boards' bundles are
    removed (so the modtools' bundle cache is reset by the caller)."""
    pedals = Path(pedals or STATE.pedals)
    mirror = Path(mirror or STATE.mirror)
    mirror.mkdir(parents=True, exist_ok=True)
    ensure_default_bundle(mirror)
    boards = pedalplan.load_boards(pedals)
    wanted = {str(ensure_default_bundle(mirror))}
    for b in boards:
        title = board_title(b["name"])
        bdir = bundle_dir(mirror, title)
        wanted.add(str(bdir))
        ttl = build_board_ttl(b, title)
        ttl_path = bdir / ("%s.ttl" % title)
        try:
            current = ttl_path.read_text() if ttl_path.exists() else None
        except OSError:
            current = None
        if current != ttl or not (bdir / "manifest.ttl").exists():
            write_bundle(b, title, mirror)
        else:
            # a mirror from before the screenshot renderer holds the 1x1
            # solid-colour tile: render the real picture once
            if _is_tile_png(bdir / "thumbnail.png"):
                render_screenshot(bdir, b.get("colour"))
            STATE.board_for_bundle[str(bdir)] = b["name"]
    for p in list(mirror.iterdir()):
        if p.is_dir() and str(p) not in wanted and p.name != DEFAULT_PEDALBOARD:
            shutil.rmtree(p, ignore_errors=True)
    STATE.board_for_bundle = {str(bundle_dir(mirror, board_title(b["name"]))): b["name"] for b in boards}


def info_from_board(board: dict, title: str | None = None) -> dict:
    """mod-ui's `get_pedalboard_info` structure for a PEDALS board."""
    title = title or board_title(board.get("name", ""))
    w, h = _board_size(board)
    lay = board_layout(board)
    plugins = []
    for i, p in enumerate(board.get("plugins", [])):
        params = p.get("params") or {}
        bypassed = float(params.get(":bypass", 0.0)) >= 0.5
        x, y = (lay[i] if i < len(lay) and lay[i] else auto_layout(i))
        # only the real (non-bypass) parameters: mod-ui adds :bypass itself
        # from `bypassed` (host.load_pb_plugins sends `bypass N 1`).
        ports = [{"valid": True, "symbol": str(k), "value": float(v),
                  "midiCC": {"channel": -1, "control": -1, "hasRanges": False, "minimum": 0.0, "maximum": 1.0}}
                 for k, v in sorted(params.items()) if str(k) != ":bypass"]
        plugins.append({
            "valid": True,
            "bypassed": bypassed,
            "instanceNumber": -1,  # keep mod-ui's own ids (0, 1, ...)
            "instance": "effect_%d" % (i + 1),
            "uri": p.get("uri", ""),
            "bypassCC": {"channel": -1, "control": -1, "hasRanges": False, "minimum": 0.0, "maximum": 1.0},
            "x": float(x),
            "y": float(y),
            "ports": ports,
            "preset": "",
        })
    connections = []
    n = len(board.get("plugins", []))
    if n:
        connections.append({"valid": True, "source": "capture_1", "target": "effect_1/in"})
        for i in range(n - 1):
            connections.append({"valid": True, "source": "effect_%d/out" % (i + 1),
                                "target": "effect_%d/in" % (i + 2)})
        connections.append({"valid": True, "source": "effect_%d/out" % n, "target": "playback_1"})
    else:
        connections.append({"valid": True, "source": "capture_1", "target": "playback_1"})
    return {
        "title": title,
        "width": w,
        "height": h,
        "factory": False,
        "midi_separated_mode": False,
        "midi_loopback": False,
        "plugins": plugins,
        "connections": connections,
        "hardware": {
            "audio_ins": 2, "audio_outs": 2, "cv_ins": 0, "cv_outs": 0,
            "midi_ins": [], "midi_outs": [],
            "serial_midi_in": False, "serial_midi_out": False,
            "midi_merger_out": False, "midi_broadcaster_in": False,
        },
        "timeInfo": {
            "available": 0, "bpb": 4.0,
            "bpbCC": {"channel": -1, "control": -1, "hasRanges": False, "minimum": 0.0, "maximum": 1.0},
            "bpm": 120.0,
            "bpmCC": {"channel": -1, "control": -1, "hasRanges": False, "minimum": 0.0, "maximum": 1.0},
            "rolling": False,
            "rollingCC": {"channel": -1, "control": -1, "hasRanges": False, "minimum": 0.0, "maximum": 1.0},
        },
        "version": int(board.get("version", 1)),
    }


def default_info() -> dict:
    """`get_pedalboard_info` for the empty Default pedalboard."""
    d = info_from_board({"name": "Default", "plugins": []}, "Default")
    d["factory"] = False
    return d


def records_from_boards(pedals: Path | None = None) -> list[dict]:
    """`get_all_pedalboards` records for the PEDALS boards (+ Default)."""
    pedals = Path(pedals or STATE.pedals)
    mirror = Path(STATE.mirror) if STATE.mirror else Path(".")
    records = [{
        "broken": False,
        "factory": False,
        "hasTrialPlugins": False,
        "uri": _URI_PREFIX + DEFAULT_PEDALBOARD,
        "bundle": str(ensure_default_bundle(mirror)),
        "title": "Default",
        "version": 0,
    }]
    for b in pedalplan.load_boards(pedals):
        title = board_title(b["name"])
        path = bundle_dir(mirror, title)
        records.append({
            "broken": False,
            "factory": False,
            "hasTrialPlugins": False,
            "uri": _URI_PREFIX + title,
            "bundle": str(path),
            "title": title,
            "version": int(b.get("version", 1)),
        })
    return records


def info_for_bundle(bundle) -> dict:
    """mod-ui `get_pedalboard_info` for any bundle argument (mirror path,
    `pedals://<title>` or the default bundle)."""
    if not bundle:
        raise ValueError("empty bundlepath")
    if is_default_bundle(bundle):
        return default_info()
    name = board_name_from_bundle(bundle)
    if name is None:
        raise ValueError("no such pedalboard: %r" % (bundle,))
    board = pedalplan.find_board(pedalplan.load_boards(STATE.pedals), name)
    if board is None:
        raise ValueError("no such pedalboard: %r" % (bundle,))
    return info_from_board(board, board_title(name))


def board_from_plugins(title: str, plugins, old: dict | None) -> dict:
    """A PEDALS board dict from mod-ui's plugin list (positions kept as
    `layout`, bypass as `:bypass`, other values from mod-ui's current `ports`)."""
    old = old or {}
    old_layout = board_layout(old) if old.get("plugins") else []
    out = {"version": 1, "name": title, "plugins": []}
    if old.get("colour") is not None:
        out["colour"] = old["colour"]
    if old.get("volume") is not None:
        out["volume"] = old["volume"]
    if old.get("pipes"):
        out["pipes"] = copy.deepcopy(old["pipes"])
    if old.get("size") is not None:
        out["size"] = copy.deepcopy(old["size"])
    layout = []
    for i, p in enumerate(plugins or []):
        uri = p.get("uri", "")
        params = {}
        # carry over the stored params of the same plugin (unchanged terms
        # such as the guitarix `BYPASS` ring control stay in the file), then
        # overlay what mod-ui currently has.
        if i < len(old.get("plugins", [])) and old["plugins"][i].get("uri") == uri:
            params.update(_clean_params(old["plugins"][i].get("params", {})))
        current = p.get("current_ports")
        if isinstance(current, dict):
            params.update(_clean_params(current))
        else:
            params.update(_clean_params(p.get("params") if isinstance(p.get("params"), dict) else {}))
        if "bypassed" in p:
            params[":bypass"] = 1.0 if p.get("bypassed") else 0.0
        out["plugins"].append({"uri": uri, "params": params})
        x, y = p.get("x"), p.get("y")
        if x is not None and y is not None:
            try:
                layout.append([float(x), float(y)])
            except (TypeError, ValueError):
                layout.append(old_layout[i] if i < len(old_layout) else auto_layout(i))
        elif i < len(old_layout):
            layout.append([float(old_layout[i][0]), float(old_layout[i][1])])
        else:
            layout.append(auto_layout(i))
    if layout:
        out["layout"] = layout
    return out


def save_board_to_pedals(board: dict, old_name: str | None = None, pedals: Path | None = None) -> tuple[Path, str | None]:
    """Write a board JSON; a rename also renames the file and updates
    `switches.json`; then `lv2-sets write`.  Returns (path, warning|None)."""
    pedals = Path(pedals or STATE.pedals)
    old_name = old_name if old_name is not None else board["name"]
    old = pedalplan.find_board(pedalplan.load_boards(pedals), old_name)
    if old_name != board["name"]:
        old_file = old.get("_file") if old else None
        if old_file:
            try:
                (pedalplan.boards_dir(pedals) / old_file).unlink()
            except OSError:
                pass
        sw = pedalplan.load_switches(pedals)
        changed = False
        for s in sw.get("slots", []):
            if s.get("board") == old_name:
                s["board"] = board["name"]
                changed = True
        if changed:
            pedalplan.write_atomic(pedals / "switches.json", json.dumps(sw, indent=2) + "\n")
    path = pedalplan.save_board_file(board, pedals)
    warn = pedalplan.regen_files(pedals)
    return path, warn


# ---------------------------------------------------------------------------
# host instance bookkeeping (mod-ui instance id -> PEDALS board + plugin)
# ---------------------------------------------------------------------------

def slots_for_board(name: str, pedals: Path | None = None) -> list[int]:
    pedals = Path(pedals or STATE.pedals)
    names = {b["name"] for b in pedalplan.load_boards(pedals)}
    out = []
    for s in pedalplan.load_switches(pedals).get("slots", []):
        if s.get("board") == name and name in names:
            try:
                out.append(int(s.get("slot", 0)))
            except (TypeError, ValueError):
                pass
    return out


def chain_instances(host_state, slot: int, n: int) -> list[int]:
    return [host_state.instances[(slot, i)] for i in range(n) if (slot, i) in host_state.instances]


def board_instances(name: str) -> list[int]:
    """The mod-host instances holding `name` right now: its edit-bus private
    instances, an assigned slot's instances (the open board's slot), or []."""
    host = STATE.host_obj()
    if not host.ready:
        return []
    st = host.state
    b = pedalplan.find_board(pedalplan.load_boards(STATE.pedals), name)
    if b is None:
        return []
    n = len(b.get("plugins", []))
    if st.edit_bus_board == name:
        if st.edit_bus_private and len(st.edit_bus_private) == n:
            return list(st.edit_bus_private)
    slots = slots_for_board(name)
    if slots and STATE.open_board == name and STATE.open_slot in slots:
        insts = chain_instances(st, STATE.open_slot, n)
        if len(insts) == n:
            return insts
    return []


def next_instance() -> int:
    """A free mod-host instance number for a new plugin: not used by any
    assigned board's chain (planner numbers), the edit bus, the current
    board, nor reserved."""
    host = STATE.host_obj()
    used = set(_RESERVED_INSTANCES)
    if host.ready:
        st = host.state
        used |= set(st.instances.values())
        used |= set(st.edit_bus_private)
    used |= set(STATE.instances.keys())
    for b in pedalplan.load_boards(STATE.pedals):
        for slot in slots_for_board(b["name"]):
            base = (slot - 1) * pedalplan.SLOT_STRIDE + 1
            for i in range(len(b.get("plugins", []))):
                used.add(base + i)
    n = 1
    while n in used:
        n += 1
    return n


def state_for_json() -> dict:
    return {
        "pedals": str(STATE.pedals),
        "mirror": str(STATE.mirror) if STATE.mirror else "",
        "open_board": STATE.open_board,
        "instances": {str(k): v for k, v in STATE.instances.items()},
    }
