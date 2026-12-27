For each pedal that the hardware has create a file in this directory `pedal_<N>`. E.g: the SINCO pedal in the [examples](../examples/sinco_pedal) has four switches, 1..4. So create:

```
pedal_1
pedal_2
pedal_3
pedal_4
```

This is important so the system will know how to allocate pedals and display them in the UI

Pedal definition files look like:
```
system:capture_1 effect_8:in
effect_9:output qzn3t_mixer:input_1
```

Each line can be used as an argument to `jack_connect`.  That will activate the pedal simulator.

## Boards and switches (local LV2 editor)

The local LV2 editor (EDIT on the touch screen) edits **pedalboards** stored
as JSON and a **switch assignment** that maps foot-switch slots to boards.
The generated files (`Initialise`, `pedal_<N>`, `.names`) are derived from
those and can be regenerated with `lv2-sets write`:

- `boards/<name>.json` — one pedalboard: `name`, optional `colour`,
  optional `volume` (0.0..=1.0, the fader value the front end stored for
  this board — it belongs to the board, so any switch holding the board
  plays it at that volume), `plugins` (LV2 URI + control parameters) and
  optional `pipes`.  Any number of boards can exist; a board is not tied to
  a switch.
- `switches.json` — one entry per foot-switch slot the pedal has
  (`{"slot": 1, "board": "Overdrive"}` or `"board": null` for an empty
  switch).  The number of switches is the number of `j LV2 N ...` / `j MONO N
  ...` lines in `midi_driver/examples/pedal.cfg` (currently 4).  The same
  board may be assigned to several switches.
- The edit-bus (audition) mixer channel is input 9 of `qzn3t_mixer`
  (`qzn3t_mixer_8_1.pd`), fed by the editor while auditioning a board.
- `lv2-sets import <board.ttl> [--name N] [--slot S]` imports a mod-ui board;
  `lv2-sets check` validates the files; `lv2-sets emit` prints the generated
  files; `lv2-sets emit-pedal-cfg` prints a matching pedal.cfg.
- WEB mode (the real mod-ui in the browser, bridged by
  `tools/mod-ui/mod-ui-bridge.py`) edits these same files: opening a board
  puts it on the edit bus (mixer input 9; an unassigned board is
  instantiated privately and released when another board is opened), plugin
  parameters/bypass and canvas positions are written to the board JSON
  (`params`; additive `layout: [[x, y], ...]` and `size: {"w", "h"}` which
  the local editor keeps but ignores), Save writes the JSON and re-runs
  `lv2-sets write`, and the board's snapshots/addressings stay in mod-ui's
  mirror cache (`~/.cache/120pedal/mod-ui/pedalboards/`), not here.
