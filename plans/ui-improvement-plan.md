# 120Pedal GUI improvement plan

> **Status (Dec 2026):** Phases 0–4 are implemented (commits "GUI phase 0" … "GUI phase 4"),
> plus a screen-brightness control in Settings (sysfs backlight, no extra privileges
> needed on the Pi — the `video` group already has write access).  Remaining: a
> hands-on pass on the Pi using the manual checklist in `README.md`.

## Where things stand

- The GUI is `gui/` (`qzn3t-gui`, Rust + SDL2) on top of a vendored fork of `simple`
  (`gui/simple`, with uncommitted rotation/touch fixes in `simple/src/window.rs`).
- Rendering: all widgets are immediate-mode-ish `TouchRectFn` structs that draw
  themselves each frame. Everything is positioned in 0..1 coordinates and converted to
  pixels ad hoc in each `paint`.
- Layout (logical 1280x640):
  - Top strip (25% height): **main mode button** (0–15% wide, red = Live / blue = Edit,
    also shows a cross when MIDI driver processes are not running), **tuner** (centred,
    15% wide), **mute** (85–100%, green/red).
  - Body: light-pink background with one thin vertical slider per effect.
    Each slider = blue/green `-1/+1/-10/+10` buttons on top & bottom and a 2px red
    thumb line. Selected effect is indicated by a more saturated track.
- Input: SDL finger events are converted to mouse events with rotation applied. Mouse
  pointer is hidden (`hide_mouse()`).
- State: `PEDALS/.state` JSON (`selected`, `choices: [(idx, volume)]`), watched via
  `notify`; button presses send OSC `/v/<idx>` and `/M/` to the mixer on `:5020`.
- `README.md` says the project "barely works"; `main.rs` has a `PLANNED: Allow editing the
  volume of effects` comment that no longer matches the code.

## Issues to fix (why the UI needs work)

**Discoverability / feedback**
1. No labels anywhere except the tuner note: the user cannot tell what the top-left
   button is, what the mute button is, or which slider is which effect. There is no
   visible text rendering outside the tuner (`draw_char` only draws single chars and
   rasterises one pixel at a time).
2. Hidden mouse pointer with no alternative feedback: sliders react only on *release*
   (`MouseEventType::Up`), so a touch gives no continuous feedback while dragging, and
   buttons only show press feedback if a `Move` event arrives (`mouse_in = true` is set
   in `event()` regardless of position, which is a bug).
3. Slider click is not a drag: `handle_click` is only called on `Up`, and it moves the
   value halfway toward the touch point (`delta_v / 2.0`) — surprising and hard to hit.
4. `assert!(mouse_v > 0.0)` can panic on a touch at the very top edge; `new_v` is not
   clamped to 0..1.
5. Tuner: the whole 15% top-centre box toggles the tuner on/off (a toggle that looks like
   a display), and when "off" it fills with random coloured pixels, which looks like a
   rendering fault. When on with no signal it is plain black, which looks off. The
   sharp threshold checks `cents > 10.0` while flat checks `cents < -CENTS_TOLERANCE`,
   and the in-tune fill rect is drawn with the full size rect (always covering the
   whole area) — logic is muddled.
6. Edit/Live mode button: whole top-left area toggles; state is confusingly
   coloured (red = live, blue = edit) and the failure state is an X overlay. It runs a
   shell script synchronously on the UI thread (`run_command`) which can stall the
   frame loop.
7. `qzn3t_running()` is called every 100 ms creating a `System::new_all()` and refreshing
   all process info — expensive on a Pi; the `qzn3t_beacon` thread is never joined and
   keeps running forever.
8. Effect names are not available in `PedalState` (only `(idx, volume)`), so effect 1..4
   cannot be labelled "Chorus", etc. without extending the state or a config file.

**Layout / ergonomics**
9. Sliders are thin (20% of their column) with 4 separate buttons each — tiny touch
   targets on a 7" screen at 1280x640 logical. The `-1/+1`/`-10/+10` distinction is only
   communicated by colour and line thickness.
10. `w_f = 0.2` makes the slider track narrower than its surrounding buttons'
    hit-testing in places; hit-testing and painting use different widths in a way that is
    easy to break.
11. No visual indication of volume value (numbers/dB), no master volume beyond mute, no
    labels.
12. Colours are hard-coded, high-saturation primaries on a pink background; contrast and
    visual hierarchy are poor.
13. The screen is fixed at 1280x640 while the panel is 720x1280 rotated; text sizes are
    derived from rectangle heights, so nothing adapts.
14. Startup panics with `expect` in several places (font missing, OSC port in use,
    state file unreadable, command not executable) instead of showing an error screen.
    `pedals_dir()` depends on the current working directory (`../PEDALS`).

**Code structure**
15. `main.rs` is 1500 lines mixing widgets, tuner I/O, process monitoring, OSC and
    layout. Each widget duplicates pixel conversion, hit-testing and state.
16. Rendering is done twice on events (`tsc.event` then `paint_screen` and again
    `tick` paints), and the screen is repainted in full on every frame.
17. `app.rs` has a font map but only the tuner uses it.
18. `simple` submodule is modified locally, not committed upstream.

## Goal

A touch-first control surface for a 7-inch landscape display that a player can read at a
glance on a dark stage: clearly labelled effects, large touch targets with press/drag
feedback, an obvious Live/Edit switch, an unambiguous tuner, and graceful error states.

## Plan

### Phase 0 — Baseline (small, before any redesign)
- Commit or upstream the local `gui/simple` rotation changes (separate branch/worktree)
  so submodule state is clean; add a small headless/offscreen rendering test or
  screenshot harness if feasible so visual changes can be reviewed without the Pi.
- Fix the latent bugs: clamp slider values, remove the panicking `assert!`, fix
  `mouse_in` handling in `event()`, clamp `handle_click` input.
- Replace `qzn3t_running()` polling with a cheaper check (e.g. `pgrep`/`/proc` scan of
  only the three names, or read the existing state/heartbeat file), and make the beacon
  thread stoppable.
- Move `pedals_dir()` to an argument/env var defaulting to the repo `PEDALS/`.

### Phase 1 — Widget/rendering foundation (gui crate, keep `simple`)
- Add text rendering: `app.draw_text(text, rect, scale, colour, align)` using `ab_glyph`
  with the existing `DejaVuSerif-Bold.ttf` (and maybe a condensed sans for small labels).
  Rasterise into a small cache/surface and blit, instead of one fill_rect per pixel.
- Introduce a `Theme` module: palette (dark, stage-friendly background, high-contrast
  accents), spacing, minimum touch-target size (≥ 56 px logical), corner radius helper
  (draw rounded rects via polygon/rects), and font sizes.
- Refactor each control into a uniform `Widget` trait:
  `layout(bounds)`, `event(pointer, rect)`, `paint(&mut Canvas)`, `tick(&mut State)`.
  Centralise normalised→pixel conversion in one `Rect` type with `contains`, `inset`.
- Make input continuous: handle `Down` + `Move` + `Up` with capture (the widget that
  received Down gets Move/Up even outside its rect). This gives press feedback on touch
  without a pointer and enables dragging.

### Phase 2 — Redesign the main screen
Layout (landscape 1280x640 logical, scalable to physical size via a single scale
factor):
- **Top bar (~15% height), dark**:
  - Left: **Live / Edit** segmented toggle with icon + text ("Live" / "Edit"), distinct
    on/off styling, busy spinner while the mode switch script runs (run it on a worker
    thread and report failure with a toast, not an X).
  - Centre: compact **tuner** strip: note + octave + cents bar always visible as a
    readout; tap opens a full-screen tuner overlay with a large note and cents meter,
    tap again/close to dismiss. "No signal" shows a dimmed placeholder rather than
    random pixels; remove the random-noise idea.
  - Right: **Mute** button with speaker icon + "MUTE" label, red when muted.
  - Status LED/dot for MIDI driver health.
- **Effect strip (remaining height)**:
  - One card per effect, arranged horizontally, equal width. Card header shows effect
    slot number and name (see Phase 3), a small "active" badge when selected.
  - Each card: large vertical fader track with a chunky drag handle (touch-drag changes
    volume directly; tap on track jumps to that value), current value shown as % or dB,
    and `−` / `+` step buttons (with 1 and 10 steps via press-and-hold or a small
    long-press for coarse). Selected effect has an accent border/background.
  - Remove the four-button-per-slider arrangement; keep the step buttons but make them
    one row under the fader with clear symbols and tooltips/labels on long-press.
- **Responsive**: compute layout from `app.width/height`; keep a minimum logical size
  and scale fonts.
- **Feedback**: pressed state on Down, drag updates live and throttles OSC/state writes
  (send on change with a small rate limit, write state on release).

### Phase 3 — Effect names and pedal configuration
- Extend `PedalState` (or add a sidecar `PEDALS/.names` / read `PEDALS/pedal_<N>`
  comments) so each slot can have a display name and optional colour; fall back to
  "Effect N" when absent. Keep backwards compatibility with the existing `.state` JSON.
- Update `pedal_state` crate + tests; have `jack_midi` populate or document names.
- Add a settings/overflow page (e.g. long-press on the top bar or a gear button):
  master volume, screen brightness (if backlight allows), tuner settings, and a
  "restart MIDI driver" action. Keep it minimal for v1.

### Phase 4 — Robustness and polish
- Startup/error screen: replace panics with an on-screen status panel (missing font,
  OSC bind failure, command not executable, state read/parse error) and a retry.
- Accessibility: colour-blind-safe Live/Edit and mute states (use shape + text as well
  as colour), minimum contrast ratios, large fonts.
- Performance: keep a dirty-flag/repaint-on-change model so ticks don't repaint the whole
  screen 60 times a second unless something changed (tuner animates independently).
- Update README screenshots and the TODO/PLANNED comments to reflect reality.
- Manual test checklist on the Pi: touch accuracy at edges, rotation, hot-unplug of
  MIDI, state file edited externally, edit/live switch with mod-ui running.

## Suggested order and size

| Step | Scope                                     | Estimate  |
|------|-------------------------------------------|-----------|
| 0    | Bug fixes + baseline + submodule cleanup  | 0.5–1 day |
| 1    | Text, theme, widget trait, captured input | 1–2 days  |
| 2    | New main screen layout                    | 2–3 days  |
| 3    | Effect names in state/config              | 0.5–1 day |
| 4    | Errors, accessibility, perf, docs         | 1 day     |

Phase 1–2 give the biggest visible improvement; Phase 3 can land in parallel with 2 if
someone owns the `pedal_state`/`jack_midi` side.

## Open questions
- Should the tuner stay always visible or be tap-to-open full screen? (Plan assumes both
  a compact readout and a full-screen overlay.)
- Are effect names known to `jack_midi`/`cfgEffects`, or should they be a manual config?
- Is there a master volume concept in the mixer, or only per-effect + mute?
- Keep the pink/primary palette as brand, or move to a dark stage theme?
