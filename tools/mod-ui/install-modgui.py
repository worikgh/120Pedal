#!/usr/bin/env python3
"""Install the modgui assets (pedal pictures, knobs, stylesheets) of the
Guitarix LV2 plugins into their installed LV2 bundles.

mod-ui's ``get_plugin_gui`` (``mod-ui/utils/utils_lilv.cpp``) finds a plugin's
``modgui:gui`` only through the plugin's *own* bundle: lilv merges a turtle
file into the plugin's description when the bundle's ``manifest.ttl`` says
``rdfs:seeAlso <modgui.ttl>`` (or ``<modguis.ttl>``), and the
``modgui:resourcesDirectory`` / screenshot / thumbnail paths are relative to
that bundle.  A second LV2 bundle with the same plugin URI is rejected by
lilv (the installed bundle wins), so the assets cannot simply be added to
``LV2_PATH``.

The assets live in ``tools/mod-ui/modgui/<bundle>/`` in this repo (fetched
from Patchstorage, the plugin cloud MODEP uses, and the upstream
``moddevices/guitarix`` source).  This script copies them next to the
installed plugin bundle (``$LV2_PATH/<bundle>``, default
``/var/modep/lv2/<bundle>``; symlinks are followed to the real bundle) and
appends the ``seeAlso`` reference to the bundle's ``manifest.ttl`` if it is
not there yet.  It is idempotent and leaves everything else alone.

    tools/mod-ui/install-modgui.py             install / refresh
    tools/mod-ui/install-modgui.py --check     exit 0 when all bundles are installed
    tools/mod-ui/install-modgui.py --lv2-dir D install into D instead of $LV2_PATH
"""
from __future__ import annotations

import argparse
import os
import re
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ASSETS = HERE / "modgui"
DEFAULT_LV2 = "/var/modep/lv2"


def lv2_dirs(arg: str | None) -> list[Path]:
    if arg:
        return [Path(p) for p in arg.split(":") if p]
    env = os.environ.get("LV2_PATH", "")
    dirs = [Path(p) for p in env.split(":") if p]
    return dirs or [Path(DEFAULT_LV2)]


def find_bundle(name: str, dirs: list[Path]) -> tuple[Path, Path] | None:
    """(entry, real directory) of the installed bundle `name` in the first
    LV2 dir that has it.  A symlink entry (e.g. /var/modep/lv2/gxts9.lv2 ->
    /usr/lib/lv2/gxts9.lv2) is resolved: the modgui files must live in the
    same real directory as the bundle's manifest.ttl."""
    for d in dirs:
        p = d / name
        if p.exists():
            real = p.resolve()
            if real.is_dir():
                return p, real
    return None


def gui_ttl(asset_dir: Path) -> str | None:
    """The modgui turtle file of an asset bundle: `modguis.ttl` (several
    plugins in one bundle, e.g. gx_redeye) takes precedence over `modgui.ttl`."""
    for name in ("modguis.ttl", "modgui.ttl"):
        if (asset_dir / name).is_file():
            return name
    return None


def _see_also_spans(manifest: str):
    """(start, end, sep) of every `rdfs:seeAlso ... ;`/`.` list in a turtle
    file: `start`/`end` are the offsets of the list text (the predicates'
    objects, between `rdfs:seeAlso ` and the terminating `;`/`.`), `sep` is
    the terminator with the whitespace before it."""
    for m in re.finditer(r"(rdfs:seeAlso\s+)(.*?)(\s*[;.]\s*$)", manifest, re.M | re.S):
        yield m.start(2), m.end(2), m.group(3)


def _split_list(items: str) -> list[str]:
    """Split a turtle list `a, b, c` on top-level commas."""
    parts, depth, cur = [], 0, ""
    for ch in items:
        if ch in "[(":
            depth += 1
        elif ch in "])":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        parts.append(cur)
    return [p.strip() for p in parts]


def drop_see_also(manifest: str, ttl_name: str) -> str:
    """Remove a `seeAlso` entry for `ttl_name` (a stale reference to the
    other turtle name when an asset bundle switched from modgui.ttl to
    modguis.ttl, e.g. gxautowah)."""
    pat = re.compile(r"^<\s*%s\s*>$" % re.escape(ttl_name))
    out, pos = [], 0
    for start, end, tail in _see_also_spans(manifest):
        items = _split_list(manifest[start:end])
        kept = [it for it in items if not pat.match(it)]
        if len(kept) == len(items):
            continue
        out.append(manifest[pos:start])
        out.append(", ".join(kept))
        pos = end
    if not out:
        return manifest
    out.append(manifest[pos:])
    return "".join(out)


def add_see_also(manifest: str, ttl_name: str) -> str:
    """Add `<ttl_name>` to every `rdfs:seeAlso` list in a manifest.ttl that
    does not already mention it (a turtle list may continue on following
    lines: `, <…>`)."""
    entry = "<%s>" % ttl_name
    out, pos = [], 0
    for start, end, tail in _see_also_spans(manifest):
        items = _split_list(manifest[start:end])
        if any(it == entry for it in items):
            continue
        out.append(manifest[pos:start])
        # keep the original layout: append after the last item, before the
        # whitespace that precedes the terminator
        items.append(entry)
        out.append(", ".join(items))
        pos = end
    if not out:
        return manifest
    out.append(manifest[pos:])
    return "".join(out)


def install_bundle(asset_dir: Path, target: Path, *, check: bool) -> tuple[bool, str]:
    ttl = gui_ttl(asset_dir)
    if ttl is None:
        return False, "no modgui.ttl/modguis.ttl in the asset bundle"
    manifest = target / "manifest.ttl"
    if not manifest.is_file():
        return False, f"{manifest} is missing"
    problems: list[str] = []
    src_gui = asset_dir / "modgui"
    dst_gui = target / "modgui"
    if src_gui.is_dir():
        for f in src_gui.rglob("*"):
            if not f.is_file():
                continue
            rel = f.relative_to(src_gui)
            dst = dst_gui / rel
            if not dst.is_file() or dst.stat().st_size != f.stat().st_size:
                if check:
                    problems.append(f"modgui/{rel} not installed")
                else:
                    dst.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(f, dst)
    src_ttl = asset_dir / ttl
    dst_ttl = target / ttl
    if not dst_ttl.is_file() or dst_ttl.read_bytes() != src_ttl.read_bytes():
        if check:
            problems.append(f"{ttl} not installed")
        else:
            shutil.copy2(src_ttl, dst_ttl)
    original = manifest.read_text()
    text = original
    other = "modgui.ttl" if ttl == "modguis.ttl" else "modguis.ttl"
    if not (target / other).exists() and re.search(r"<\s*%s\s*>" % re.escape(other), text):
        text = drop_see_also(text, other)
    new_text = add_see_also(text, ttl)
    if new_text != original:
        if check:
            problems.append(f"{ttl} not referenced in manifest.ttl")
        else:
            manifest.write_text(new_text)
    if problems:
        return False, "; ".join(problems[:3]) + (" …" if len(problems) > 3 else "")
    return True, "ok"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    ap.add_argument("--check", action="store_true", help="only report; exit 1 when anything is missing")
    ap.add_argument("--lv2-dir", default=None, help="LV2 directory (default $LV2_PATH or /var/modep/lv2)")
    ap.add_argument("--assets", default=str(ASSETS), help="asset bundles directory (default tools/mod-ui/modgui)")
    args = ap.parse_args(argv)
    assets = Path(args.assets)
    if not assets.is_dir():
        print(f"install-modgui: no asset bundles in {assets}", file=sys.stderr)
        return 1
    dirs = lv2_dirs(args.lv2_dir)
    missing = 0
    installed = 0
    unknown: list[str] = []
    for asset_dir in sorted(p for p in assets.iterdir() if p.is_dir() and p.name.endswith(".lv2")):
        name = asset_dir.name
        found = find_bundle(name, dirs)
        if found is None:
            unknown.append(name)
            continue
        entry, target = found
        if args.check and not os.access(target, os.W_OK) and os.geteuid() != 0:
            missing += 1
            print(f"install-modgui: {name}: {entry} -> {target} needs root (symlink to a root-owned bundle)", file=sys.stderr)
            continue
        ok, msg = install_bundle(asset_dir, target, check=args.check)
        if ok:
            installed += 1
        else:
            missing += 1
            print(f"install-modgui: {name}: {msg}", file=sys.stderr)
    if unknown:
        print("install-modgui: not installed on this box (skipped): " + ", ".join(unknown))
    if args.check:
        if missing:
            print(f"install-modgui: {missing} bundle(s) need the modgui assets "
                  f"(run tools/mod-ui/install-modgui.py)", file=sys.stderr)
            return 1
        print(f"install-modgui: {installed} bundle(s) have their modgui assets")
        return 0
    print(f"install-modgui: {installed} bundle(s) ok, {missing} failed")
    return 0 if missing == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
