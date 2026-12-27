#!/usr/bin/env python3
"""Unit tests for the mod-ui bridge (tools/mod-ui): PEDALS JSON <-> mod-ui
records/bundles, the planner, and the live bridge over a fake mod-host.

Run with the mod-ui venv (tornado + libmod_utils are needed for the bridge):

    tools/mod-ui/setup.sh
    ~/.local/share/mod-ui-env/bin/python -m unittest discover -s tools/mod-ui/tests -v

The bridge part starts the real `tools/mod-ui/mod-ui-bridge.py` on an
ephemeral port against a copy of PEDALS in a temp dir, with a fake mod-host
(`fake_host.py`) so nothing touches the running system.
"""
from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOOLS = HERE.parent
REPO = TOOLS.parent.parent
sys.path.insert(0, str(TOOLS))
sys.path.insert(0, str(HERE))

import pedalplan  # noqa: E402
import bridge_ctx  # noqa: E402
from fake_host import FakeHost  # noqa: E402

VENV_PY = Path(os.environ.get("MOD_UI_VENV") or (Path.home() / ".local/share/mod-ui-env")) / "bin" / "python"
HAVE_TORNADO = False
if VENV_PY.exists():
    try:
        HAVE_TORNADO = subprocess.run([str(VENV_PY), "-c", "import tornado, PIL, Cryptodome"],
                                      capture_output=True).returncode == 0
    except OSError:
        HAVE_TORNADO = False


# real LV2 plugins of this box: mod-ui scans a plugin's URI with lilv when
# a board is loaded/added (a fake URI is skipped or blocks the scan)
URI_TS9 = "http://guitarix.sourceforge.net/plugins/gxts9#ts9sim"
URI_COMP = "http://guitarix.sourceforge.net/plugins/gx_compressor#_compressor"
URI_BOSS = "http://guitarix.sourceforge.net/plugins/gx_bossds1_#_bossds1_"
URI_ROOM = "http://guitarix.sourceforge.net/plugins/gx_room_simulator_#_room_simulator_"
URI_FUZZ = "http://guitarix.sourceforge.net/plugins/gx_fuzzface_#_fuzzface_"

SAMPLE_BOARDS = {
    "Amp": {
        "version": 1, "name": "Amp", "colour": "#e55353",
        "plugins": [
            {"uri": URI_TS9, "params": {"fslider0_": -16.0, "fslider1_": 400.0, ":bypass": 0.0}},
            {"uri": URI_ROOM, "params": {"RT": 0.3, "DRYWET": 0.5}},
        ],
        "volume": 0.7,
    },
    "Fuzz": {
        "version": 1, "name": "Fuzz",
        "plugins": [{"uri": URI_FUZZ, "params": {"FUZZ": 0.5, "LEVEL": 0.5}}],
        "pipes": [["0/out", "system:playback_1"]],
    },
    "Unused": {
        "version": 1, "name": "Unused",
        "plugins": [{"uri": URI_COMP, "params": {"KNEE": 20.0}}],
        "layout": [[123.0, 45.0]],
    },
}

SAMPLE_SWITCHES = {
    "version": 1,
    "slots": [
        {"slot": 1, "board": "Amp"},
        {"slot": 2, "board": "Fuzz"},
        {"slot": 3, "board": None},
        {"slot": 4, "board": None},
    ],
}


def make_pedals(base: Path) -> Path:
    ped = base / "PEDALS"
    (ped / "boards").mkdir(parents=True)
    for name, b in SAMPLE_BOARDS.items():
        (ped / "boards" / (name + ".json")).write_text(json.dumps(b, indent=2))
    (ped / "switches.json").write_text(json.dumps(SAMPLE_SWITCHES, indent=2))
    (ped / ".state").write_text('{"selected": 1}')
    return ped


# a real LV2 plugin of this box (the modtools/lilv scan a URI when it is
# added; a fake URI would block the scan for a long time)
REAL_URI = "http://guitarix.sourceforge.net/plugins/gxts9#ts9sim"


class PlannerTests(unittest.TestCase):
    """target_state / plan_ops: the Python port of gui/src/lv2/plan.rs."""

    def setUp(self):
        self.boards = [
            {"name": "Amp", "plugins": [{"uri": "u/a0", "params": {"x": 1.0}},
                                        {"uri": "u/a1", "params": {}}]},
            {"name": "Fuzz", "plugins": [{"uri": "u/f0", "params": {}}]},
            {"name": "Free", "plugins": [{"uri": "u/z0", "params": {}}]},
        ]
        self.assignment = {"slots": [
            {"slot": 1, "board": "Amp"}, {"slot": 2, "board": "Fuzz"}, {"slot": 3, "board": None}]}
        old = pedalplan.HostState()
        old.slots = [(1, "Amp"), (2, "Fuzz"), (3, None)]
        self.initial, self.initial_ops = pedalplan.target_state(
            self.assignment, self.boards, 1, None, old)

    def _state(self, target, assignment=None):
        st = pedalplan.HostState()
        st.instances = target.instances
        st.internal_links = target.internal_links
        st.selected_slot = target.selected_slot
        st.selected_route = target.selected_route
        st.edit_bus_board = target.edit_bus_board
        st.edit_bus_private = target.edit_bus_private
        st.edit_bus_route = target.edit_bus_route
        a = assignment or self.assignment
        st.slots = [(int(s["slot"]), s.get("board")) for s in a["slots"]]
        return st

    def test_slot_numbers_follow_the_slot_stride(self):
        t, ops = self.initial, self.initial_ops
        self.assertEqual(t.instances[(1, 0)], 1)
        self.assertEqual(t.instances[(1, 1)], 2)
        self.assertEqual(t.instances[(2, 0)], 9)  # slot 2: (2-1)*8+1
        self.assertEqual([op[0] for op in ops][:3], ["add", "add", "add"])
        adds = {op[1]: op[2] for op in ops if op[0] == "add"}
        self.assertEqual(adds, {1: "u/a0", 2: "u/a1", 9: "u/f0"})
        self.assertIn(("system:capture_1", "effect_1:in"), t.selected_route)
        self.assertIn(("effect_2:out", "qzn3t_mixer:input_1"), t.selected_route)
        self.assertIn(("effect_1:out", "effect_2:in"), t.internal_links)

    def test_edit_bus_auditions_an_unassigned_board_with_private_instances(self):
        old = self._state(self.initial)
        t, ops = pedalplan.target_state(self.assignment, self.boards, 1, "Free", old)
        self.assertEqual(t.edit_bus_board, "Free")
        self.assertEqual(t.edit_bus_private, [10])
        self.assertEqual(t.instances[(pedalplan.EDIT_BUS_KEY, 0)], 10)
        self.assertIn(("add", 10, "u/z0", {}), ops)
        self.assertIn(("connect", "system:capture_1", "effect_10:in"), ops)
        self.assertIn(("connect", "effect_10:out", "qzn3t_mixer:input_9"), ops)
        # the selected switch's route is untouched
        self.assertEqual(t.selected_route, old.selected_route)
        # leaving the bus removes the private instance and its route
        st2 = self._state(t)
        t2, ops2 = pedalplan.target_state(self.assignment, self.boards, 1, None, st2)
        self.assertEqual(t2.edit_bus_private, [])
        self.assertIn(("remove", 10), ops2)
        self.assertIn(("disconnect", "effect_10:out", "qzn3t_mixer:input_9"), ops2)
        self.assertEqual(t2.selected_route, old.selected_route)

    def test_edit_bus_shares_an_assigned_boards_instances(self):
        old = self._state(self.initial)
        t, ops = pedalplan.target_state(self.assignment, self.boards, 1, "Amp", old)
        self.assertEqual(t.edit_bus_private, [])
        self.assertIn(("connect", "effect_2:out", "qzn3t_mixer:input_9"), ops)
        self.assertFalse(any(op[0] == "add" for op in ops), ops)

    def test_web_mode_auditions_on_the_monitor_not_the_mixer(self):
        # WEB mode: no mixer (pd stopped) -> the open board goes to mod-host's
        # monitor input (mod-monitor:in_1 -> system:playback_1); opening
        # another board disconnects the previous one so only one is heard
        web = pedalplan.AUDITION_TARGET_WEB
        old = self._state(self.initial)
        t, ops = pedalplan.target_state(self.assignment, self.boards, 1, "Amp", old, audition=web)
        # Amp is slot 1's board = the selected one: its input is already on
        # the (live) selected route, only the monitor output is new
        self.assertIn(("connect", "effect_2:out", web), ops)
        self.assertNotIn(("connect", "effect_2:out", "qzn3t_mixer:input_9"), ops)
        # switch the open board to Fuzz (slot 2, effect 9)
        st = self._state(t)
        t2, ops2 = pedalplan.target_state(self.assignment, self.boards, 1, "Fuzz", st, audition=web)
        self.assertIn(("disconnect", "effect_2:out", web), ops2)
        self.assertIn(("connect", "effect_9:out", web), ops2)
        self.assertIn(("connect", "system:capture_1", "effect_9:in"), ops2)
        # leaving the bus (Default) disconnects the last board
        st2 = self._state(t2)
        t3, ops3 = pedalplan.target_state(self.assignment, self.boards, 1, None, st2, audition=web)
        self.assertIn(("disconnect", "effect_9:out", web), ops3)
        self.assertEqual(t3.edit_bus_route, [])

    def test_audition_target_matches_the_mixer(self):
        self.assertEqual(pedalplan.AUDITION_TARGET_MIXER, "qzn3t_mixer:input_9")
        self.assertEqual(pedalplan.AUDITION_TARGET_WEB, "mod-monitor:in_1")
        self.assertEqual(pedalplan.audition_target(),
                         pedalplan.AUDITION_TARGET_MIXER if pedalplan.mixer_running()
                         else pedalplan.AUDITION_TARGET_WEB)

    def test_edit_bus_private_instances_are_reused_then_released(self):
        # an unassigned board on the edit bus gets private instances above
        # the highest number in use (1..9 → 10, 11) and the same board stays
        # on them across a replan (plan.rs: reused while the board name and
        # the plugin count match); leaving the bus removes them
        old = self._state(self.initial)
        boards = [self.boards[0], self.boards[1],
                  {"name": "Free", "plugins": [{"uri": "u/z0", "params": {}},
                                               {"uri": "u/z1", "params": {}}]}]
        t, ops = pedalplan.target_state(self.assignment, boards, 1, "Free", old)
        self.assertEqual(t.edit_bus_private, [10, 11])
        self.assertEqual(sorted(o[1] for o in ops if o[0] == "add"), [10, 11])
        st = self._state(t, self.assignment)
        t2, ops2 = pedalplan.target_state(self.assignment, boards, 1, "Free", st)
        self.assertEqual(t2.edit_bus_private, [10, 11])
        self.assertEqual(ops2, [])
        t3, ops3 = pedalplan.target_state(self.assignment, boards, 1, None, st)
        self.assertEqual(t3.edit_bus_private, [])
        self.assertIn(("remove", 10), ops3)
        self.assertIn(("remove", 11), ops3)
        self.assertIn(("disconnect", "effect_11:out", "qzn3t_mixer:input_9"), ops3)

    def test_assigning_another_board_replaces_instances_add_before_remove(self):
        # switching a switch from one board to another that shares plugins:
        # an unchanged plugin (same position, uri and params) keeps its old
        # instance number, a changed one gets a fresh number added before the
        # old instance is removed (plan.rs)
        old = self._state(self.initial)
        boards = [self.boards[0], self.boards[1], self.boards[2],
                  {"name": "Swap", "plugins": [{"uri": "u/a1", "params": {}},
                                               {"uri": "u/a0", "params": {"x": 1.0}}]}]
        asg = {"slots": [{"slot": 1, "board": "Swap"}, {"slot": 2, "board": "Fuzz"},
                         {"slot": 3, "board": None}]}
        t, ops = pedalplan.target_state(asg, boards, 1, None, old)
        adds = [o for o in ops if o[0] == "add"]
        removes = [o for o in ops if o[0] == "remove"]
        # 1 and 2 are still held by the old instances (adds precede removes),
        # so the replacements get the lowest free numbers 3 and 4
        self.assertEqual([o[1] for o in adds], [3, 4], ops)
        self.assertEqual(sorted(o[1] for o in removes), [1, 2], ops)
        last_add = max(i for i, o in enumerate(ops) if o[0] == "add")
        first_remove = min(i for i, o in enumerate(ops) if o[0] == "remove")
        self.assertLess(last_add, first_remove, "adds before removes")

    def test_remove_plugin_removes_its_instance(self):
        old = self._state(self.initial)
        boards = [dict(self.boards[0], plugins=[self.boards[0]["plugins"][0]]),
                  self.boards[1], self.boards[2]]
        t, ops = pedalplan.target_state(self.assignment, boards, 1, None, old)
        self.assertNotIn((1, 1), t.instances)
        self.assertIn(("remove", 2), ops)
        self.assertIn(("disconnect", "effect_1:out", "effect_2:in"), ops)
        self.assertIn(("connect", "effect_1:out", "qzn3t_mixer:input_1"), ops)

    def test_selected_switch_change_keeps_the_instances(self):
        old = self._state(self.initial)
        t, ops = pedalplan.target_state(self.assignment, self.boards, 2, None, old)
        self.assertEqual(t.instances, old.instances)
        self.assertIn(("disconnect", "effect_2:out", "qzn3t_mixer:input_1"), ops)
        self.assertIn(("connect", "effect_9:out", "qzn3t_mixer:input_2"), ops)
        self.assertFalse(any(op[0] in ("add", "remove") for op in ops), ops)


class BridgeCtxTests(unittest.TestCase):
    """The storage mapping: PEDALS JSON <-> mod-ui records/bundles."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="modui-bridge-test-"))
        self.pedals = make_pedals(self.tmp)
        self.mirror = self.tmp / "mirror"
        bridge_ctx.STATE.pedals = self.pedals
        bridge_ctx.STATE.mirror = self.mirror
        bridge_ctx.STATE.default_bundle = self.mirror / bridge_ctx.DEFAULT_PEDALBOARD
        bridge_ctx.STATE.open_board = None

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_list_records_include_default_and_every_board(self):
        bridge_ctx.mirror_sync(self.pedals, self.mirror)
        records = bridge_ctx.records_from_boards(self.pedals)
        titles = [r["title"] for r in records]
        self.assertEqual(titles[0], "Default")
        self.assertEqual(sorted(titles[1:]), ["Amp", "Fuzz", "Unused"])
        amp = next(r for r in records if r["title"] == "Amp")
        self.assertEqual(amp["uri"], "pedals://Amp")
        self.assertFalse(amp["broken"])
        self.assertFalse(amp["factory"])
        self.assertTrue(amp["bundle"].endswith("Amp.pedalboard"))
        # the mirror holds a bundle for each board (manifest + ttl + json)
        amp_dir = Path(amp["bundle"])
        for f in ("manifest.ttl", "Amp.ttl", "addressings.json", "snapshots.json"):
            self.assertTrue((amp_dir / f).exists(), f)

    def test_info_is_derived_from_the_json(self):
        bridge_ctx.mirror_sync(self.pedals, self.mirror)
        info = bridge_ctx.info_for_bundle("pedals://Amp")
        self.assertEqual(info["title"], "Amp")
        self.assertEqual(len(info["plugins"]), 2)
        p0 = info["plugins"][0]
        self.assertEqual(p0["uri"], URI_TS9)
        self.assertEqual(p0["instance"], "effect_1")
        self.assertTrue(p0["bypassed"] is False)
        syms = {p["symbol"]: p["value"] for p in p0["ports"]}
        self.assertEqual(syms["fslider0_"], -16.0)
        self.assertNotIn(":bypass", syms)  # mod-ui gets `bypassed`, adds :bypass
        # stored layout is used for x/y, missing layout gets the auto grid
        unused = bridge_ctx.info_for_bundle("pedals://Unused")
        self.assertEqual((unused["plugins"][0]["x"], unused["plugins"][0]["y"]), (123.0, 45.0))
        self.assertEqual((p0["x"], p0["y"]), (40.0, 20.0))
        conns = [(c["source"], c["target"]) for c in info["connections"]]
        self.assertEqual(conns, [("capture_1", "effect_1/in"), ("effect_1/out", "effect_2/in"),
                                 ("effect_2/out", "playback_1")])
        with self.assertRaises(ValueError):
            bridge_ctx.info_for_bundle("pedals://NoSuchBoard")
        d = bridge_ctx.info_for_bundle("default.pedalboard")
        self.assertEqual(d["plugins"], [])

    def test_board_from_plugins_keeps_colour_volume_pipes_and_unchanged_params(self):
        title = "Amp"
        old = SAMPLE_BOARDS["Amp"]
        models = [
            {"uri": URI_TS9, "bypassed": False, "x": 10.0, "y": 20.0,
             "current_ports": {"fslider0_": 0.75, "fslider1_": 400.0}},
            {"uri": URI_ROOM, "bypassed": True, "x": 30.0, "y": 40.0,
             "current_ports": {"RT": 0.3, "DRYWET": 0.5}},
        ]
        board = bridge_ctx.board_from_plugins(title, models, old)
        self.assertEqual(board["name"], "Amp")
        self.assertEqual(board["colour"], "#e55353")
        self.assertEqual(board["volume"], 0.7)
        self.assertEqual(board["plugins"][0]["params"]["fslider0_"], 0.75)
        # :bypass stored from the UI's bypassed flag
        self.assertEqual(board["plugins"][0]["params"][":bypass"], 0.0)
        self.assertEqual(board["plugins"][1]["params"][":bypass"], 1.0)
        self.assertEqual(board["layout"], [[10.0, 20.0], [30.0, 40.0]])
        # a board with pipes keeps them (mod-ui does not edit pipes)
        fuzz = bridge_ctx.board_from_plugins(
            "Fuzz", [{"uri": URI_FUZZ, "bypassed": False, "x": 1.0, "y": 2.0,
                      "current_ports": {"FUZZ": 0.9, "LEVEL": 0.5}}], SAMPLE_BOARDS["Fuzz"])
        self.assertEqual(fuzz["pipes"], SAMPLE_BOARDS["Fuzz"]["pipes"])
        # a new plugin (not in the old board) starts with the values the UI has
        newb = bridge_ctx.board_from_plugins(
            "Amp", models + [{"uri": "http://x/new", "bypassed": False, "x": 50.0, "y": 60.0,
                              "current_ports": {"G": 0.5}}], old)
        self.assertEqual(newb["plugins"][2], {"uri": "http://x/new", "params": {"G": 0.5, ":bypass": 0.0}})

    def test_save_board_rename_updates_switches_json(self):
        pedals = self.pedals
        board = json.loads((pedals / "boards/Amp.json").read_text())
        board["name"] = "Amp 2"
        board["plugins"][0]["params"]["fslider0_"] = 0.9
        path, warn = bridge_ctx.save_board_to_pedals(board, "Amp", pedals)
        self.assertIsNone(warn, warn)
        self.assertEqual(path, pedals / "boards/Amp 2.json")
        self.assertFalse((pedals / "boards/Amp.json").exists())
        sw = json.loads((pedals / "switches.json").read_text())
        self.assertEqual(sw["slots"][0]["board"], "Amp 2")
        self.assertEqual(sw["slots"][1]["board"], "Fuzz")
        # the generated files were rewritten (lv2-sets write)
        self.assertTrue((pedals / "Initialise").exists())
        self.assertIn("Amp 2", (pedals / ".names").read_text())

    def test_ttl_is_parsed_by_the_modtools(self):
        """The mirror .ttl must be readable by mod-ui's own modtools
        (`get_pedalboard_info`, lilv-based)."""
        modui = REPO / "mod-ui"
        if not (modui / "modtools" / "utils.py").exists():
            self.skipTest("mod-ui submodule not checked out")
        if str(modui) not in sys.path:
            sys.path.insert(0, str(modui))
        try:
            from modtools.utils import init as lv2_init, get_pedalboard_info
        except Exception as e:  # no tornado etc.
            self.skipTest("modtools not importable: %s" % e)
        lib = Path(__file__).resolve().parents[3] / "mod-ui" / "utils" / "libmod_utils.so"
        if not lib.exists():
            self.skipTest("libmod_utils.so not built (tools/mod-ui/setup.sh)")
        bridge_ctx.mirror_sync(self.pedals, self.mirror)
        lv2_init()
        info = get_pedalboard_info(str(self.mirror / "Amp.pedalboard"))
        self.assertEqual(info["title"], "Amp")
        uris = [p["uri"] for p in info["plugins"]]
        self.assertEqual(uris, [URI_TS9, URI_ROOM])
        ports = {p["symbol"]: p["value"] for p in info["plugins"][0]["ports"]}
        self.assertEqual(ports["fslider0_"], -16.0)
        self.assertNotIn(":bypass", ports)
        conns = {(c["source"], c["target"]) for c in info["connections"]}
        self.assertIn(("capture_1", "effect_1/in"), conns)
        self.assertIn(("effect_2/out", "playback_1"), conns)


class ScreenshotRenderTests(unittest.TestCase):
    """The board thumbnails are rendered by mod-ui's `take_screenshot`
    (`bridge_ctx.render_screenshot`), not the 1x1 colour tile."""

    def test_tile_is_recognised(self):
        d = Path(tempfile.mkdtemp(prefix="shot-tile-"))
        try:
            p = d / "thumbnail.png"
            p.write_bytes(bridge_ctx._png_1x1("#336699"))
            self.assertTrue(bridge_ctx._is_tile_png(p))
            # a missing image counts as "needs rendering" too
            self.assertTrue(bridge_ctx._is_tile_png(d / "missing.png"))
            # a real PNG (any size) is not a tile: reuse a plugin thumbnail
            real = REPO / "tools/mod-ui/modgui/gxts9.lv2/modgui/thumbnail-gxtubescreamer.png"
            if real.exists():
                self.assertFalse(bridge_ctx._is_tile_png(real))
        finally:
            shutil.rmtree(d, ignore_errors=True)

    def test_render_screenshot_when_modtools_available(self):
        modui = REPO / "mod-ui"
        lib = modui / "utils" / "libmod_utils.so"
        if not (modui / "modtools" / "pedalboard.py").exists() or not lib.exists():
            self.skipTest("mod-ui submodule/libmod_utils.so not available")
        if not HAVE_TORNADO:
            self.skipTest("mod-ui venv not ready")
        if str(modui) not in sys.path:
            sys.path.insert(0, str(modui))
        tmp = Path(tempfile.mkdtemp(prefix="shot-render-"))
        try:
            os.environ.setdefault("LV2_PATH", "/var/modep/lv2")
            os.environ["MOD_HTML_DIR"] = str(modui / "html")
            os.environ["MOD_DATA_DIR"] = str(tmp / "data")
            import modtools.utils as mod_utils
            try:
                import mod.settings as mod_settings
                # mod.settings may have been imported earlier by another test
                # without the env set: point it at the real tree/cache
                mod_settings.HTML_DIR = str(modui / "html")
                mod_settings.CACHE_DIR = str(tmp / "cache")
                mod_settings.DATA_DIR = str(tmp / "data")
            except Exception:
                pass
            try:
                mod_utils.init()
            except Exception as e:
                self.skipTest("modtools init failed: %s" % e)
            board = SAMPLE_BOARDS["Amp"]
            bdir = bridge_ctx.write_bundle(board, "Amp", tmp / "mirror")
            thumb = bdir / "thumbnail.png"
            shot = bdir / "screenshot.png"
            self.assertTrue(thumb.is_file() and shot.is_file())
            self.assertGreater(thumb.stat().st_size, 2000, "thumbnail is still the colour tile")
            self.assertFalse(bridge_ctx._is_tile_png(thumb))
            # 638x... thumbnail (MAX_THUMB is 640)
            import struct
            w, h = struct.unpack(">II", thumb.read_bytes()[16:24])
            self.assertGreater(w, 100)
            self.assertGreater(h, 50)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


def _load_install_modgui():
    import importlib.util
    spec = importlib.util.spec_from_file_location("install_modgui", TOOLS / "install-modgui.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class InstallModguiTests(unittest.TestCase):
    """tools/mod-ui/install-modgui.py: merging the modgui assets into the
    installed LV2 bundles (manifest seeAlso + files next to the plugin)."""

    def setUp(self):
        self.im = _load_install_modgui()

    def test_add_see_also_appends_to_every_plugin(self):
        m = ("<http://x/a>\n    a lv2:Plugin ;\n    rdfs:seeAlso <a.ttl> .\n\n"
             "<http://x/b>\n    a lv2:Plugin ;\n    rdfs:seeAlso <b.ttl>  .\n")
        out = self.im.add_see_also(m, "modgui.ttl")
        self.assertEqual(out.count("<modgui.ttl>"), 2)
        self.assertRegex(out, r"rdfs:seeAlso <a\.ttl>,\s*<modgui\.ttl>\s*\.")
        self.assertRegex(out, r"rdfs:seeAlso <b\.ttl>,\s*<modgui\.ttl>\s*\.")
        # idempotent: a second run changes nothing
        self.assertEqual(self.im.add_see_also(out, "modgui.ttl"), out)

    def test_add_see_also_handles_a_list(self):
        m = "<http://x/a>\n    rdfs:seeAlso <a.ttl> ,\n                 <b.ttl> .\n"
        out = self.im.add_see_also(m, "modgui.ttl")
        self.assertIn("<modgui.ttl>", out)
        self.assertEqual(out.count("rdfs:seeAlso"), 1)
        self.assertEqual(self.im.add_see_also(out, "modgui.ttl"), out)

    def test_drop_see_also_removes_a_stale_reference(self):
        m = "rdfs:seeAlso <a.ttl>, <modgui.ttl>, <modguis.ttl>.\n"
        out = self.im.drop_see_also(m, "modgui.ttl")
        self.assertEqual(out, "rdfs:seeAlso <a.ttl>, <modguis.ttl>.\n")
        out = self.im.drop_see_also(out, "modguis.ttl")
        self.assertEqual(out, "rdfs:seeAlso <a.ttl>.\n")

    def test_gui_ttl_prefers_modguis(self):
        d = Path(tempfile.mkdtemp(prefix="modgui-ttl-"))
        try:
            (d / "modgui.ttl").write_text("")
            self.assertEqual(self.im.gui_ttl(d), "modgui.ttl")
            (d / "modguis.ttl").write_text("")
            self.assertEqual(self.im.gui_ttl(d), "modguis.ttl")
            (d / "modgui.ttl").unlink()
            self.assertEqual(self.im.gui_ttl(d), "modguis.ttl")
        finally:
            shutil.rmtree(d, ignore_errors=True)

    def test_install_bundle_copies_and_references(self):
        tmp = Path(tempfile.mkdtemp(prefix="modgui-install-"))
        try:
            assets = tmp / "assets" / "foo.lv2"
            (assets / "modgui").mkdir(parents=True)
            (assets / "modgui.ttl").write_text("<http://x/foo#foo>\n    modgui:gui [ modgui:resourcesDirectory <modgui> ] .\n")
            (assets / "modgui" / "screenshot-foo.png").write_bytes(b"\x89PNG\r\n\x1a\nfoo")
            bundle = tmp / "lv2" / "foo.lv2"
            bundle.mkdir(parents=True)
            (bundle / "manifest.ttl").write_text("<http://x/foo#foo>\n    rdfs:seeAlso <foo.ttl> .\n")
            ok, msg = self.im.install_bundle(assets, bundle, check=True)
            self.assertFalse(ok, "check must report the missing assets")
            ok, msg = self.im.install_bundle(assets, bundle, check=False)
            self.assertTrue(ok, msg)
            self.assertEqual((bundle / "modgui" / "screenshot-foo.png").read_bytes(), b"\x89PNG\r\n\x1a\nfoo")
            self.assertIn("<modgui.ttl>", (bundle / "manifest.ttl").read_text())
            self.assertTrue(self.im.install_bundle(assets, bundle, check=True)[0])
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


def _ws(port):
    s = socket.create_connection(("127.0.0.1", port), timeout=5)
    key = __import__("base64").b64encode(os.urandom(16)).decode()
    s.sendall((f"GET /websocket HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n"
               f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        buf += s.recv(4096)
    head, rest = buf.split(b"\r\n\r\n", 1)
    assert b"101" in head.split(b"\r\n")[0], head
    return s, rest


def _ws_send(s, text):
    data = text.encode()
    mask = os.urandom(4)
    hdr = bytes([0x81])
    if len(data) < 126:
        hdr += bytes([0x80 | len(data)])
    elif len(data) < 65536:
        hdr += bytes([0x80 | 126]) + struct.pack(">H", len(data))
    else:
        hdr += bytes([0x80 | 127]) + struct.pack(">Q", len(data))
    s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))


def _ws_read(s, buf, timeout=1.5):
    import select
    import struct
    out = []
    end = time.time() + timeout
    while time.time() < end:
        while len(buf) >= 2:
            b1, b2 = buf[0], buf[1]
            ln = b2 & 0x7F
            off = 2
            if ln == 126:
                if len(buf) < 4:
                    break
                ln = struct.unpack(">H", buf[2:4])[0]
                off = 4
            elif ln == 127:
                if len(buf) < 10:
                    break
                ln = struct.unpack(">Q", buf[2:10])[0]
                off = 10
            if len(buf) < off + ln:
                break
            payload = buf[off:off + ln]
            buf = buf[off + ln:]
            if (b1 & 0x0F) == 1:
                out.append(payload.decode(errors="replace"))
        r, _, _ = select.select([s], [], [], 0.05)
        if r:
            d = s.recv(65536)
            if not d:
                break
            buf += d
    return out, buf


@unittest.skipUnless(HAVE_TORNADO, "mod-ui venv not ready (tools/mod-ui/setup.sh)")
class BridgeLiveTests(unittest.TestCase):
    """The bridge wrapper over a fake mod-host + a temp PEDALS copy."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = Path(tempfile.mkdtemp(prefix="modui-live-test-"))
        cls.pedals = make_pedals(cls.tmp)
        cls.fake = FakeHost().start()
        cls.data = cls.tmp / "data"
        cls.state = cls.tmp / "state.json"
        # ephemeral port
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        cls.port = s.getsockname()[1]
        s.close()
        env = dict(os.environ)
        env.update({
            "PYTHONUNBUFFERED": "1",
            "QZN3T_PEDALS_DIR": str(cls.pedals),
            "MOD_HOST_ADDR": cls.fake.addr,
            "MOD_UI_PORT": str(cls.port),
            "MOD_DATA_DIR": str(cls.data),
            "MOD_UI_STATE_FILE": str(cls.state),
            "LV2_PATH": "/var/modep/lv2",
            "MOD_UI_FAULTHANDLER": os.environ.get("MOD_UI_FAULTHANDLER", ""),
        })
        for k in ("MOD_DEV_ENVIRONMENT", "MOD_DEV_HOST", "MOD_DEV_HMI"):
            env.pop(k, None)
        cls.log = open(cls.tmp / "bridge.log", "w")
        cls.proc = subprocess.Popen(
            [str(VENV_PY), str(TOOLS / "mod-ui-bridge.py"), "--port", str(cls.port), "--bind", "127.0.0.1",
             "--pedals-dir", str(cls.pedals), "--host", cls.fake.addr, "--data-dir", str(cls.data),
             "--state-file", str(cls.state)],
            env=env, stdout=cls.log, stderr=subprocess.STDOUT)
        # wait for the HTTP server
        for _ in range(100):
            try:
                cls._http("/api/state")
                break
            except Exception:
                time.sleep(0.2)
        else:
            raise RuntimeError("bridge did not start (log: %s)" % (cls.tmp / "bridge.log"))

    @classmethod
    def tearDownClass(cls):
        cls.proc.terminate()
        try:
            cls.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            cls.proc.kill()
        cls.log.close()
        cls.fake.stop()
        if not os.environ.get("MOD_UI_TEST_KEEP"):
            shutil.rmtree(cls.tmp, ignore_errors=True)
        else:
            print("kept:", cls.tmp)

    @classmethod
    def _http(cls, path, data=None, timeout=10):
        if os.environ.get("MOD_UI_TEST_DUMP"):
            def _dump():
                try:
                    cls.proc.send_signal(__import__("signal").SIGUSR1)
                except Exception:
                    pass
            threading.Timer(4.0, _dump).start()
        url = "http://127.0.0.1:%d%s" % (cls.port, path)
        if data is not None:
            data = urllib.parse.urlencode(data).encode()
        req = urllib.request.Request(url, data=data)
        with urllib.request.urlopen(req, timeout=timeout) as r:
            body = r.read()
        return json.loads(body) if body[:1] in (b"[", b"{") else body

    def _host_instances(self):
        return sorted(n for n in range(0, 64) if self.fake.handle("param_get %d :bypass" % n).startswith("resp 0"))

    def _board(self, name):
        return next(b for b in self._http("/api/state")["boards"] if b["name"] == name)

    def test_01_page_and_list(self):
        # the upstream mod-ui page (with the bridge's LIVE pill)
        req = urllib.request.urlopen("http://127.0.0.1:%d/" % self.port, timeout=10)
        html = req.read().decode()
        self.assertIn("mod-ui", html.lower())
        self.assertIn("bridge-live-pill", html)
        records = self._http("/pedalboard/list")
        self.assertEqual(records[0]["title"], "Default")
        self.assertEqual(sorted(r["title"] for r in records[1:]), ["Amp", "Fuzz", "Unused"])
        amp = next(r for r in records if r["title"] == "Amp")
        self.assertTrue(amp.get("selected"), "the selected switch's board is flagged")
        st = self._http("/api/state")
        self.assertTrue(st["mod_host_running"])
        self.assertEqual(st["selected_slot"], 1)
        self.assertEqual(st["selected_board"], "Amp")
        # the state file for the GUI overlay
        sf = json.loads(self.state.read_text())
        self.assertTrue(sf["mod_ui_running"])
        self.assertTrue(sf["mod_host_running"])
        self.assertFalse(sf["fallback"])

    def test_02_load_rebase_param_layout(self):
        s, buf = _ws(self.port)
        try:
            msgs, buf = _ws_read(s, buf, 1.5)
            code = self._http("/pedalboard/load_bundle/", {"bundlepath": str(self.data / "pedalboards/Amp.pedalboard")})
            self.assertTrue(code["ok"], code)
            self.assertEqual(code["name"], "Amp")
            msgs, buf = _ws_read(s, buf, 2.0)
            adds = [m for m in msgs if m.startswith("add ")]
            self.assertEqual(len(adds), 2, msgs)
            # host holds the planner numbers for slot 1: 1, 2 (not mod-ui's 0, 1)
            inst = self._host_instances()
            self.assertIn(1, inst)
            self.assertIn(2, inst)
            self.assertNotIn(0, inst)
            # the UI's plugin id is /graph/effect_1 (the mirror bundle's id)
            inst0 = adds[0].split()[1]
            self.assertEqual(inst0, "/graph/effect_1")
            # param_set through websocket -> fake host instance 1 + JSON
            _ws_send(s, "param_set %s/fslider0_ 0.75" % inst0)
            time.sleep(0.4)
            self.assertEqual(self.fake.handle("param_get 1 fslider0_"), "resp 0 0.750000")
            self.assertEqual(self._board("Amp")["plugins"][0]["params"]["fslider0_"], 0.75)
            # bypass
            _ws_send(s, "param_set %s/:bypass 1.0" % inst0)
            time.sleep(0.4)
            self.assertEqual(self._board("Amp")["plugins"][0]["params"][":bypass"], 1.0)
            # plugin_pos stored as layout
            _ws_send(s, "plugin_pos %s 222.0 111.0" % inst0)
            time.sleep(0.4)
            self.assertEqual(self._board("Amp")["layout"][0], [222.0, 111.0])
            # switches.json was not touched
            sw = json.loads((self.pedals / "switches.json").read_text())
            self.assertEqual(sw, SAMPLE_SWITCHES)
        finally:
            s.close()

    def test_03_unassigned_board_on_the_edit_bus(self):
        s, buf = _ws(self.port)
        try:
            _ws_read(s, buf, 0.5)
            code = self._http("/pedalboard/load_bundle/", {"bundlepath": str(self.data / "pedalboards/Unused.pedalboard")})
            self.assertTrue(code["ok"], code)
            _ws_read(s, buf, 1.0)
            inst = self._host_instances()
            # private edit-bus instance above the planner's numbers: 1,2 (Amp) 9 (Fuzz) -> 10
            self.assertIn(10, inst, inst)
            # the audition target: the mixer's edit bus in LIVE, mod-host's
            # monitor input in WEB (there is no mixer then)
            aud = pedalplan.audition_target()
            self.assertIn(aud, (pedalplan.AUDITION_TARGET_MIXER, pedalplan.AUDITION_TARGET_WEB))
            self.assertIn(("system:capture_1", "effect_10:in"), self.fake.connections)
            self.assertIn(("effect_10:out", aud), self.fake.connections)
            # selected switch route (slot 1 = Amp) untouched
            self.assertIn(("system:capture_1", "effect_1:in"), self.fake.connections)
            self.assertIn(("effect_2:out", "qzn3t_mixer:input_1"), self.fake.connections)
            # loading another board releases the bus instance
            code = self._http("/pedalboard/load_bundle/", {"bundlepath": str(self.data / "pedalboards/Fuzz.pedalboard")})
            self.assertTrue(code["ok"], code)
            _ws_read(s, buf, 1.0)
            inst = self._host_instances()
            self.assertNotIn(10, inst)
            self.assertNotIn(("effect_10:out", aud), self.fake.connections)
            self.assertIn(("effect_9:out", aud), self.fake.connections)  # assigned -> shared
        finally:
            s.close()

    def test_04_add_remove_plugin(self):
        s, buf = _ws(self.port)
        try:
            self._http("/pedalboard/load_bundle/", {"bundlepath": str(self.data / "pedalboards/Fuzz.pedalboard")})
            _ws_read(s, buf, 1.0)
            before = self._board("Fuzz")["plugins"]
            uri = REAL_URI
            # the UI posts the instance as /graph/<name>: /effect/add//graph/newfx
            code = self._http("/effect/add//graph/newfx?x=50&y=60&uri=" + urllib.parse.quote(uri, safe=""))
            self.assertTrue(code, "add answered False")
            msgs, buf = _ws_read(s, buf, 1.0)
            time.sleep(0.3)
            after = self._board("Fuzz")["plugins"]
            self.assertEqual([p["uri"] for p in after], [URI_FUZZ, uri])
            self.assertEqual(self._board("Fuzz")["layout"][1], [50.0, 60.0])
            # the new plugin's mod-host instance is a fresh number outside
            # the assigned slots' strides (slot 1: 1..8, slot 2: 9..16 -> 17)
            inst = self._host_instances()
            self.assertIn(17, inst, inst)
            # the browser got `add /graph/newfx <uri> ...`
            added = [m for m in msgs if m.startswith("add /graph/newfx ")]
            self.assertEqual(len(added), 1, msgs[-10:])
            # remove it again (the UI posts the raw path)
            resp = self._http("/effect/remove//graph/newfx")
            self.assertTrue(resp, "remove answered False")
            time.sleep(0.3)
            self.assertEqual([p["uri"] for p in self._board("Fuzz")["plugins"]], [URI_FUZZ])
            self.assertNotIn(("system:capture_1", "effect_17:in"), self.fake.connections)
        finally:
            s.close()

    def test_05_save_new_rename_remove_copy(self):
        self._http("/pedalboard/load_bundle/", {"bundlepath": str(self.data / "pedalboards/Amp.pedalboard")})
        # save as new: a new board, the open board stays
        code = self._http("/pedalboard/save", {"title": "Copy of Amp", "asNew": 1})
        self.assertTrue(code["ok"], code)
        self.assertEqual(code["title"], "Copy of Amp")
        self.assertTrue((self.pedals / "boards/Copy of Amp.json").exists())
        self.assertTrue((self.pedals / "boards/Amp.json").exists())
        self.assertIn("Copy of Amp", [r["title"] for r in self._http("/pedalboard/list")])
        # save over: rename the copy; switches.json references follow
        code = self._http("/pedalboard/save", {"title": "Renamed", "asNew": 0})
        self.assertTrue(code["ok"], code)
        self.assertFalse((self.pedals / "boards/Copy of Amp.json").exists())
        self.assertTrue((self.pedals / "boards/Renamed.json").exists())
        self.assertEqual(json.loads((self.pedals / "switches.json").read_text())["slots"][0]["board"], "Amp")
        # remove
        resp = self._http("/pedalboard/remove/?bundlepath=" + urllib.parse.quote(
            str(self.data / "pedalboards/Renamed.pedalboard"), safe=""))
        self.assertTrue(resp)
        self.assertFalse((self.pedals / "boards/Renamed.json").exists())
        self.assertNotIn("Renamed", [r["title"] for r in self._http("/pedalboard/list")])
        # factory copy (duplicate)
        info = self._http("/pedalboard/factorycopy/?bundlepath=" + urllib.parse.quote(
            str(self.data / "pedalboards/Amp.pedalboard"), safe="") + "&title=Amp")
        self.assertEqual(info["title"], "Amp (2)")
        self.assertTrue((self.pedals / "boards/Amp (2).json").exists())
        self.assertEqual(len(info["plugins"]), 2)
        # image
        req = urllib.request.urlopen("http://127.0.0.1:%d/pedalboard/image/thumbnail.png?bundlepath=%s" % (
            self.port, urllib.parse.quote(str(self.data / "pedalboards/Amp.pedalboard"), safe="")), timeout=5)
        self.assertEqual(req.read(8), b"\x89PNG\r\n\x1a\n")
        # lv2-sets check on the result (if the binary is built)
        lv2 = REPO / "lv2-sets" / "target" / "release" / "lv2-sets"
        if lv2.exists():
            r = subprocess.run([str(lv2), "--pedals-dir", str(self.pedals), "check"],
                               capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_06_local_editor_edit_shows_in_mod_ui(self):
        # the local editor (or the fallback web editor) writes the JSON
        # directly; mod-ui's info/list must reflect it for the next load
        p = self.pedals / "boards/Amp.json"
        b = json.loads(p.read_text())
        b["plugins"][0]["params"]["fslider0_"] = -9.0
        p.write_text(json.dumps(b))
        info = self._http("/pedalboard/info/?bundlepath=" + urllib.parse.quote(
            str(self.data / "pedalboards/Amp.pedalboard"), safe=""))
        ports = {x["symbol"]: x["value"] for x in info["plugins"][0]["ports"]}
        self.assertEqual(ports["fslider0_"], -9.0)


if __name__ == "__main__":
    unittest.main()
