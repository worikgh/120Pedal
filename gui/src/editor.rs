//! The full-screen LV2 editor overlay.
//!
//! Screens (see `plans/local-lv2-editor-plan.md` D6):
//! 1. **Pedals** — one row per foot-switch slot the pedal has; each row shows
//!    the board assigned to that switch and its chain of plugin chips.  Tap
//!    a chip for its controls, `+` to browse/add, `✕` to remove, `◀`/`▶` to
//!    reorder, **Audition** to hear the board on the edit bus, **Assign** to
//!    pick the board on that switch, **Boards…** for the board list.
//! 2. **Boards** — every board (assigned or not) with assignment chips,
//!    **New**, **Duplicate**, **Rename**, **Delete**.
//! 3. **Browse** — installed plugins with type chips and a search box;
//!    tapping adds the plugin to the board that opened Browse.
//! 4. **Controls** — one control per LV2 input port (slider / switch /
//!    stepper), a `↺` reset button and a footer saying whether the board is
//!    on the edit bus (audible now) or not.
//!
//! The overlay receives all pointer input while open (it is added as an
//! overlay layer in `Scene`).  All host work happens on the editor's worker
//! threads; this file only draws the state and translates taps into
//! `EditorState` actions.

use crate::input::PointerEvent;
use crate::lv2::catalogue::{CataloguePlugin, Port, CHIPS};
use crate::lv2::{EditorState, EditorStatus};
use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::theme::*;
use crate::widget::Widget;
use pedal_state::{Board, SlotNames, parse_colour};
use simple::event::MouseEventType;

/// Which screen of the editor is showing
#[derive(Debug, Clone, PartialEq)]
pub enum Screen {
    Pedals,
    Boards,
    /// Browse plugins to add to this board
    Browse { board: String },
    /// Controls of a plugin: board name and plugin index
    Controls { board: String, plugin: usize },
    /// A simple prompt (rename, new board name, confirm delete)
    Prompt {
        title: String,
        text: String,
        action: PromptAction,
        /// Result of a "pick a colour" prompt etc.
        kind: PromptKind,
    },
    /// Pick a board for a switch slot (or "Empty")
    PickBoard { slot: u8 },
    /// Pick a colour for a board
    PickColour { board: String },
    /// Pick one of an enumeration control's named options (`lv2:scalePoint`),
    /// e.g. gx_amp's Model ("12ax7", "12AU7", …) or Cab Model ("4x12", …)
    PickOption { board: String, plugin: usize, port: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum PromptAction {
    NewBoard,
    RenameBoard(String),
    RenameBoardFrom(String, String),
    DeleteBoard(String),
    /// Leaving Edit with unsaved changes: Save / Discard / Cancel
    LeaveEdit,
    /// Browse screen's search text prompt
    SearchPlugins,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PromptKind {
    /// Text entry (on-screen keys + current text)
    Text,
    /// Yes / No confirmation
    Confirm,
    /// Save / Discard / Cancel
    SaveDiscardCancel,
}

/// Geometry of one control row on the Controls screen
pub struct ControlRow {
    pub port: Port,
    /// Slider / stepper lane (drag area)
    pub lane: RectF,
    /// Reset button
    pub reset: RectF,
    /// Whole row
    pub row: RectF,
}

/// The editor overlay widget
pub struct EditorOverlay {
    bounds: RectF,
    pub state: EditorState,
    /// Whether the overlay is showing
    pub open: bool,
    pub screen: Screen,
    /// Set by the mode toggle when EDIT is tapped (when set, the overlay
    /// opens on the next update)
    pub open_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Scroll offset of the current scrollable screen (pixels)
    scroll: f32,
    /// Touch capture inside the overlay
    drag: Option<Drag>,
    /// Text entry buffer for prompts
    pub prompt_text: String,
    /// Applies the overlay's state (open, screen) to the outside world
    /// (opens the overlay when the EDIT half is tapped)
    pressed_back: bool,
    /// Browse filter
    pub browse_chip: usize,
    pub browse_query: String,
    /// The Browse screen's board, remembered while a prompt is open
    browse_return: Option<String>,
    /// The screen to return to when a prompt is cancelled / closed
    prompt_return: Option<Screen>,
    /// The board picked in the Boards list (highlighted and acted on by
    /// Duplicate / Rename / Delete); `focus` is only for the Controls screen
    selected_board: Option<String>,
    /// Controls scroll (pixels to drag the slider value by when finger moves)
    drag_start: Option<DragStart>,
    /// The Controls screen's scroll offset while its option picker is open,
    /// restored when the picker returns to Controls
    controls_scroll: f32,
}

#[derive(Debug, Clone, PartialEq)]
enum Drag {
    /// Vertical scroll: start y, start scroll
    Scroll { start_y: f32, start_scroll: f32 },
    /// Dragging a control lane: port index, the lane rect
    Control { plugin: usize, port: usize, lane: RectF },
    /// Dragging a plugin chip to reorder (Pedals screen): board, from index
    Chip { board: String, from: usize },
}

#[derive(Debug, Clone)]
struct DragStart {
    value: f32,
}

/// Top-bar height of the editor (logical pixels at 1.0 scale)
const TOP_H: f32 = 64.0;
/// Height of one plugin chip in a chain row
const CHIP_H: f32 = 56.0;
/// Minimum height of a list row
const ROW_H: f32 = 64.0;
/// Height of one control row
const CTRL_H: f32 = 64.0;

impl EditorOverlay {
    pub fn new(bounds: RectF, state: EditorState) -> Self {
        Self {
            bounds,
            state,
            open: false,
            screen: Screen::Pedals,
            open_flag: None,
            scroll: 0.0,
            drag: None,
            prompt_text: String::new(),
            pressed_back: false,
            browse_chip: 0,
            browse_query: String::new(),
            browse_return: None,
            prompt_return: None,
            selected_board: None,
            drag_start: None,
            controls_scroll: 0.0,
        }
    }

    /// Open the editor at the Pedals screen
    pub fn open(&mut self) {
        self.open = true;
        self.screen = Screen::Pedals;
        self.scroll = 0.0;
        self.drag = None;
        self.selected_board = None;
        self.prompt_return = None;
        // Make sure the catalogue is being loaded
        self.state.catalogue.ensure_loaded(false);
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Set the current scroll offset (clamped to the screen's maximum);
    /// used by the headless `--edit-scroll` screenshot option and tests
    pub fn set_scroll(&mut self, px: f32) {
        let theme = self.theme();
        self.scroll = px.clamp(0.0, self.max_scroll(&theme));
    }

    fn theme(&self) -> Theme {
        Theme::new(self.bounds.w.round() as u16, self.bounds.h.round() as u16)
    }

    /// Top bar with Back, title and Save / Undo / Discard buttons
    fn top_bar(&self, theme: &Theme) -> (RectF, RectF, RectF, RectF, RectF) {
        let top = RectF::new(0.0, 0.0, self.bounds.w, theme.px(TOP_H));
        let inner = top.inset_xy(theme.pad(), theme.gap());
        let btn_w = theme.px(120.0).min(inner.w * 0.16);
        let (back, rest) = inner.split_left(btn_w);
        // Leave the top-right corner to the always-on-top RESTART button
        let (rest, _reserved) = rest.split_right(crate::restart::reserved_top_right(theme).w);
        let (rest, save) = rest.split_right(btn_w);
        let (rest, undo) = rest.split_right(btn_w);
        let gap = theme.gap();
        let save = save.inset_xy(gap * 0.25, 0.0);
        let undo = undo.inset_xy(gap * 0.25, 0.0);
        let back = back.inset_xy(gap * 0.25, 0.0);
        (top, back, undo, save, rest)
    }

    /// Body below the top bar
    fn body(&self, theme: &Theme) -> RectF {
        RectF::new(
            0.0,
            theme.px(TOP_H),
            self.bounds.w,
            self.bounds.h - theme.px(TOP_H),
        )
    }

    /// The visible list area of the Pedals screen (above the footer)
    fn pedals_list(&self, theme: &Theme) -> RectF {
        let body = self.body(theme);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let (list, _) = inner.split_bottom(theme.px(56.0) + theme.gap());
        list
    }

    /// Rows for the Pedals screen: (row rect, switch slot)
    fn pedal_rows(&self, theme: &Theme) -> Vec<(RectF, u8)> {
        let list = self.pedals_list(theme);
        // One row per switch slot.  Each row holds the board name, the chip
        // line(s) and its action buttons; its height adapts to the number of
        // plugins in the board.
        let mut rows = Vec::new();
        let mut y = list.y - self.scroll;
        let heading_h = theme.px(46.0);
        let chip_h = theme.px(CHIP_H) + theme.px(8.0);
        for s in &self.state.assignment.slots {
            let board = s.board.as_deref().and_then(|n| self.state.board(n));
            let plugins = board.map(|b| b.plugins.len()).unwrap_or(0);
            let chip_w = theme.px(210.0) + theme.px(8.0);
            let per_row = ((list.w - theme.px(16.0) + theme.px(8.0)) / chip_w).floor().max(1.0) as usize;
            // The "+" chip counts as one more item
            let chip_rows = (plugins + 1).div_ceil(per_row).max(1);
            let h = heading_h + theme.px(6.0) + chip_rows as f32 * chip_h + theme.px(6.0);
            rows.push((RectF::new(list.x, y, list.w, h), s.slot));
            y += h + theme.px(8.0);
        }
        rows
    }

    fn board_list(&self, theme: &Theme) -> (RectF, RectF) {
        let body = self.body(theme);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let (list, _spacer) = inner.split_bottom(theme.px(64.0) + theme.gap());
        let buttons = RectF::new(
            inner.x,
            inner.bottom() - theme.px(64.0),
            inner.w,
            theme.px(64.0),
        );
        (list, buttons)
    }

    fn browse_rows(&self, theme: &Theme) -> (RectF, RectF) {
        let body = self.body(theme);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        inner.split_top(theme.px(104.0))
    }

    /// The search field and its SEARCH button inside the Browse header band
    fn browse_search(&self, theme: &Theme, top: &RectF) -> (RectF, RectF) {
        let row = RectF::new(top.x, top.y + theme.px(50.0), top.w, theme.px(48.0));
        let (field, search) = row.split_right(theme.px(150.0));
        (
            RectF::new(field.x, field.y, field.w - theme.px(8.0), field.h),
            RectF::new(
                search.x + theme.px(4.0),
                search.y + theme.px(2.0),
                search.w - theme.px(4.0),
                search.h - theme.px(4.0),
            ),
        )
    }

    /// The visible list area of the Controls screen: the body above the
    /// footer, with a strip on the right for the scroll indicator
    fn controls_list(&self, theme: &Theme) -> RectF {
        let body = self.body(theme);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let list_h = (inner.h - theme.px(64.0) - theme.gap()).max(0.0);
        RectF::new(inner.x, inner.y, inner.w - theme.px(14.0), list_h)
    }

    /// The AUDITION / STOP button on the Controls screen's footer
    fn controls_audition_button(&self, theme: &Theme) -> RectF {
        let body = self.body(theme);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let footer = RectF::new(inner.x, inner.bottom() - theme.px(64.0), inner.w, theme.px(64.0));
        RectF::new(
            footer.right() - theme.px(160.0),
            footer.y + theme.px(4.0),
            theme.px(150.0),
            footer.h - theme.px(8.0),
        )
    }

    /// Horizontal extent of one control row (label, lane, reset)
    fn control_row_rect(&self, theme: &Theme, list: RectF, y: f32) -> RectF {
        let row_w = (list.w - theme.px(16.0)).min(theme.px(900.0));
        let x = list.x + (list.w - row_w) / 2.0;
        RectF::new(x, y, row_w, theme.px(CTRL_H))
    }

    fn control_rows(&self, theme: &Theme, board: &str, plugin: usize) -> (RectF, Vec<ControlRow>) {
        let list = self.controls_list(theme);
        let uri = self
            .state
            .board(board)
            .and_then(|b| b.plugins.get(plugin))
            .map(|p| p.uri.clone());
        let Some(cp) = uri.and_then(|u| {
            self.state
                .catalogue
                .catalogue()
                .and_then(|c| c.find(&u).or_else(|| c.find_uri_suffix(&u)).cloned())
        }) else {
            return (list, Vec::new());
        };
        let mut ports: Vec<Port> = cp.ports.iter().filter(|p| p.is_bypass()).cloned().collect();
        ports.extend(cp.ports.iter().filter(|p| !p.is_bypass()).cloned());
        let mut rows = Vec::new();
        let mut y = list.y - self.scroll + theme.gap();
        for port in ports {
            let row = self.control_row_rect(theme, list, y);
            let (value_area, rst) = row.split_right(theme.px(64.0));
            let (label_area, lane_area) = value_area.split_left(theme.px(190.0));
            let _ = label_area;
            let lane = lane_area.inset_xy(theme.px(8.0), theme.px(14.0));
            let reset = RectF::new(rst.x + theme.px(8.0), rst.y + theme.px(6.0), rst.w - theme.px(12.0), rst.h - theme.px(12.0));
            rows.push(ControlRow { port, lane, reset, row });
            y += theme.px(CTRL_H + 6.0);
        }
        (list, rows)
    }

    /// One step of a -/+ stepper: every integer control is a list of whole
    /// values (gx_amp's `model` 0..18 is the valve list, `t_model` 0..26 the
    /// tonestacks), so one tap moves to the next value
    fn integer_step(_port: &Port) -> f32 {
        1.0
    }

    /// Geometric -/+ button rects for an integer control row
    fn stepper_buttons(theme: &Theme, lane: RectF) -> (RectF, RectF) {
        let minus = RectF::new(lane.x, lane.y, theme.px(56.0), lane.h);
        let plus = RectF::new(lane.right() - theme.px(56.0), lane.y, theme.px(56.0), lane.h);
        (minus, plus)
    }

    /// True when the title bar's Back would leave the editor with unsaved
    /// changes (showing the Save/Discard/Cancel prompt instead)
    fn request_back(&mut self) {
        match self.screen.clone() {
            Screen::Pedals => {
                if self.state.dirty() {
                    self.screen = Screen::Prompt {
                        title: "Unsaved changes".into(),
                        text: "Keep changes? Save / Discard / Cancel".into(),
                        action: PromptAction::LeaveEdit,
                        kind: PromptKind::SaveDiscardCancel,
                    };
                } else {
                    self.open = false;
                    self.request_close();
                }
            }
            Screen::Boards => self.screen = Screen::Pedals,
            Screen::Browse { .. } => {
                self.screen = Screen::Pedals;
                self.scroll = 0.0;
            }
            Screen::Controls { .. } => {
                self.screen = Screen::Pedals;
                self.state.focus = None;
                self.scroll = 0.0;
            }
            Screen::Prompt { .. } => {
                self.screen = self.prompt_return.take().unwrap_or(Screen::Pedals);
            }
            Screen::PickBoard { .. } => {
                self.screen = Screen::Pedals;
            }
            Screen::PickColour { .. } => {
                self.screen = Screen::Boards;
            }
            Screen::PickOption { board, plugin, .. } => {
                // Back to the Controls screen where it was left
                self.screen = Screen::Controls { board, plugin };
                self.scroll = self.controls_scroll;
            }
        }
    }

    fn request_close(&mut self) {
        self.state.close();
        self.screen = Screen::Pedals;
        self.scroll = 0.0;
    }

    fn press(&mut self, x: f32, y: f32) {
        let theme = self.theme();
        if std::env::var_os("QZN3T_EDITOR_DEBUG").is_some() {
            eprintln!("DBG press {:?} at ({x},{y})", self.screen);
        }
        let (top, back, undo, save, title) = self.top_bar(&theme);
        if top.contains(x, y) {
            if back.contains(x, y) {
                self.request_back();
            } else if undo.contains(x, y) && self.screen == Screen::Pedals {
                self.state.undo();
            } else if save.contains(x, y) {
                match self.state.save() {
                    Ok(()) => {}
                    Err(e) => self.state.toast(format!("Save failed: {e}")),
                }
            }
            let _ = title;
            return;
        }
        // Open the host (the first interaction may be the first connection)
        match self.screen.clone() {
            Screen::Pedals => self.press_pedals(&theme, x, y),
            Screen::Boards => self.press_boards(&theme, x, y),
            Screen::Browse { board } => self.press_browse(&theme, &board, x, y),
            Screen::Controls { board, plugin } => self.press_controls(&theme, &board, plugin, x, y),
            Screen::Prompt { action, kind, .. } => self.press_prompt(&theme, &action, kind, x, y),
            Screen::PickBoard { slot } => self.press_pick_board(&theme, slot, x, y),
            Screen::PickColour { board } => self.press_pick_colour(&theme, &board, x, y),
            Screen::PickOption { board, plugin, port } => {
                self.press_pick_option(&theme, &board, plugin, &port, x, y)
            }
        }
    }

    fn press_pedals(&mut self, theme: &Theme, x: f32, y: f32) {
        let body = self.body(theme);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let (footer, _) = inner.split_bottom(theme.px(56.0) + theme.gap());
        let footer = RectF::new(footer.x, inner.bottom() - theme.px(56.0), footer.w, theme.px(56.0));
        let (b_boards, rest) = footer.split_left(theme.px(170.0));
        let (rest, b_new) = rest.split_right(theme.px(170.0));
        let (b_audition, _) = rest.inset_xy(theme.px(60.0), 0.0).split_left(theme.px(220.0));
        if b_boards.inset(theme.px(4.0)).contains(x, y) {
            self.screen = Screen::Boards;
            self.scroll = 0.0;
            return;
        }
        if b_new.inset(theme.px(4.0)).contains(x, y) {
            self.open_prompt("New board", PromptAction::NewBoard, PromptKind::Text);
            return;
        }
        if b_audition.inset(theme.px(4.0)).contains(x, y) {

            if self.state.edit_bus.is_some() {
                self.state.audition(None);
            } else if let Some(b) = self.focused_board() {
                self.state.audition(Some(&b));
            } else if let Some(n) = self.first_board_name() {
                self.state.audition(Some(&n));
            }
            return;
        }
        // Rows
        let rows = self.pedal_rows(theme);
        for (row, slot) in rows {
            if !row.contains(x, y) {
                continue;
            }
            // Board heading area: Assign... button
            let heading = RectF::new(row.x, row.y, row.w, theme.px(46.0));
            let assign_btn = RectF::new(
                heading.right() - theme.px(200.0),
                heading.y + theme.px(3.0),
                theme.px(96.0),
                heading.h - theme.px(6.0),
            );
            let audition_btn = RectF::new(
                assign_btn.x - theme.px(108.0),
                assign_btn.y,
                theme.px(100.0),
                assign_btn.h,
            );
            if assign_btn.contains(x, y) {
                self.screen = Screen::PickBoard { slot };
                return;
            }
            if audition_btn.contains(x, y) {
                if let Some(name) = self.state.assignment.board_for(slot).map(str::to_string) {
                    if self.state.edit_bus.as_deref() == Some(name.as_str()) {
                        self.state.audition(None);
                    } else {
                        self.state.audition(Some(&name));
                    }
                }
                return;
            }
            let Some(board_name) = self.state.assignment.board_for(slot).map(str::to_string) else {
                // Empty row: the whole row picks a board
                self.screen = Screen::PickBoard { slot };
                return;
            };
            let Some(board) = self.state.board(&board_name).cloned() else {
                return;
            };
            // Chips
            let chips_y = row.y + theme.px(46.0) + theme.px(6.0);
            let chip_w = theme.px(210.0);
            let chip_gap = theme.px(8.0);
            let avail_w = row.w - theme.px(8.0);
            let per_row = ((avail_w + chip_gap) / (chip_w + chip_gap)).floor().max(1.0) as usize;
            for (i, _plugin) in board.plugins.iter().enumerate() {
                let col = i % per_row;
                let line = i / per_row;
                let chip = RectF::new(
                    row.x + theme.px(8.0) + col as f32 * (chip_w + chip_gap),
                    chips_y + line as f32 * (theme.px(CHIP_H) + theme.px(8.0)),
                    chip_w,
                    theme.px(CHIP_H),
                );
                if chip.contains(x, y) {
                    let cw = chip.w;
                    let (del_w, _) = (theme.px(48.0), ());
                    let del = RectF::new(chip.right() - del_w.min(cw), chip.y + 4.0, del_w.min(cw) - 4.0, chip.h - 8.0);
                    let mv = theme.px(40.0);
                    let left = RectF::new(chip.x + 2.0, chip.y + 4.0, mv - 4.0, chip.h - 8.0);
                    let right = RectF::new(chip.x + mv + 2.0, chip.y + 4.0, mv - 4.0, chip.h - 8.0);
                    if del.contains(x, y) {
                        self.state.remove_plugin(&board_name, i);
                    } else if left.contains(x, y) {
                        if i > 0 {
                            self.state.reorder_plugin(&board_name, i, i - 1);
                        }
                    } else if right.contains(x, y) {
                        if i + 1 < board.plugins.len() {
                            self.state.reorder_plugin(&board_name, i, i + 1);
                        }
                    } else {
                        self.screen = Screen::Controls {
                            board: board_name.clone(),
                            plugin: i,
                        };
                        self.scroll = 0.0;
                        self.state.open_controls(&board_name, i);
                    }
                    return;
                }
            }
            // "+" chip to add a plugin
            let idx = board.plugins.len();
            let col = idx % per_row;
            let line = idx / per_row;
            let add = RectF::new(
                row.x + theme.px(8.0) + col as f32 * (chip_w + chip_gap),
                chips_y + line as f32 * (theme.px(CHIP_H) + theme.px(8.0)),
                theme.px(120.0),
                theme.px(CHIP_H),
            );
            if add.contains(x, y) {
                self.begin_browse(&board_name);
                return;
            }
            // The row's button at the far right of the heading is Assign
            return;
        }
    }

    fn press_boards(&mut self, theme: &Theme, x: f32, y: f32) {
        let (list, buttons) = self.board_list(theme);
        // Buttons under the list: New / Duplicate / Rename / Delete
        let (b_new, rest) = buttons.split_left(theme.px(150.0));
        let (rest, b_del) = rest.split_right(theme.px(150.0));
        let (rest, b_ren) = rest.split_right(theme.px(150.0));
        let (b_dup, _) = rest.split_left(theme.px(170.0));
        let btn = |r: RectF| r.inset_xy(theme.px(4.0), theme.px(4.0));
        for (r, action) in [
            (b_new, 0),
            (b_dup, 1),
            (b_ren, 2),
            (b_del, 3),
        ] {
            if !btn(r).contains(x, y) {
                continue;
            }
            let selected = self.selected_board_in_list();
            match action {
                0 => self.open_prompt("New board", PromptAction::NewBoard, PromptKind::Text),
                1 => {
                    if let Some(src) = selected.clone() {
                        let new = self.state.duplicate_board(&src);
                        if let Some(n) = new {
                            self.state.toast(format!("{n} created (unassigned)"));
                        }
                    }
                }
                2 => {
                    if let Some(src) = selected.clone() {
                        self.open_prompt(
                            "Rename board",
                            PromptAction::RenameBoard(src),
                            PromptKind::Text,
                        );
                    }
                }
                3 => {
                    if let Some(src) = selected {
                        self.open_prompt(
                            &format!("Delete {src}?"),
                            PromptAction::DeleteBoard(src),
                            PromptKind::Confirm,
                        );
                    }
                }
                _ => {}
            }
            return;
        }
        // List rows.  A tap selects the board (the highlighted row) and puts
        // it on the edit bus so it can be heard right away; AUDITION / STOP
        // toggles the bus, RENAME and COLOUR open their prompts, and tapping
        // the selected row again opens its chain on the Pedals screen.
        // NOTE: `y` is the in-rect coordinate; the row position is `y0`
        // (never shadow the pointer coordinates!)
        let mut y0 = list.y - self.scroll;
        let row_h = theme.px(ROW_H);
        let board_names: Vec<String> = self.state.boards.iter().map(|b| b.name.clone()).collect();
        for b_name in &board_names {
            let cur = RectF::new(list.x, y0, list.w, row_h - theme.px(8.0));
            y0 += row_h;
            if !cur.contains(x, y) {
                continue;
            }
            // Row buttons, in the same order as paint_boards: Audition,
            // Rename, Colour
            let (row_main, row_right) = cur.split_right(theme.px(285.0));
            let (aud, rest) = row_right.split_left(theme.px(95.0));
            let (ren, col) = rest.split_left(theme.px(95.0));
            if aud.contains(x, y) {
                if self.state.edit_bus.as_deref() == Some(b_name.as_str()) {
                    self.state.audition(None);
                } else {
                    self.select_board_in_list(b_name);
                    self.state.audition(Some(b_name));
                }
                return;
            }
            if ren.contains(x, y) {
                self.select_board_in_list(b_name);
                self.open_prompt(
                    "Rename board",
                    PromptAction::RenameBoard(b_name.clone()),
                    PromptKind::Text,
                );
                return;
            }
            if col.contains(x, y) {
                self.select_board_in_list(b_name);
                self.screen = Screen::PickColour { board: b_name.clone() };
                return;
            }
            if row_main.contains(x, y) {
                // Only a board that was actually picked here counts as
                // "selected" for the second tap; the default fallback (first
                // board, or the focused board) still needs a first tap to
                // select and audition it
                let was_selected = self.selected_board.as_deref() == Some(b_name.as_str());
                self.select_board_in_list(b_name);
                if self.state.edit_bus.as_deref() != Some(b_name.as_str()) {
                    self.state.audition(Some(b_name));
                }
                if was_selected {
                    // Already selected: open its chain on the Pedals screen
                    self.screen = Screen::Pedals;
                    self.scroll = 0.0;
                }
                return;
            }
            return;
        }
    }

    fn press_browse(&mut self, theme: &Theme, board: &str, x: f32, y: f32) {
        let body = self.body(theme);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let (top, rest) = inner.split_top(theme.px(104.0));
        // Type chips row: ALL | Distortion | ...
        let chip_count = CHIPS.len();
        let gap = theme.px(6.0);
        let cw = (top.w - gap * (chip_count as f32 - 1.0)) / chip_count as f32;
        for (i, _chip) in CHIPS.iter().enumerate() {
            let r = RectF::new(top.x + i as f32 * (cw + gap), top.y, cw, theme.px(44.0));
            if r.contains(x, y) {
                self.browse_chip = i;
                self.scroll = 0.0;
                return;
            }
        }
        // Search field / SEARCH button: opens the text prompt (on-screen
        // keyboard) whose result filters the list
        let (_field, search_btn) = self.browse_search(theme, &top);
        if search_btn.contains(x, y) {
            self.browse_return = Some(board.to_string());
            self.open_prompt("Search plugins", PromptAction::SearchPlugins, PromptKind::Text);
            return;
        }
        // Rows
        let list = rest;
        let row_h = theme.px(ROW_H);
        let Some(cat) = self.state.catalogue.catalogue() else {
            return;
        };
        let chip = CHIPS[self.browse_chip.min(CHIPS.len() - 1)];
        let plugins: Vec<&CataloguePlugin> = cat.search(chip, &self.browse_query);
        let mut y0 = list.y - self.scroll;
        for p in plugins {
            let row = RectF::new(list.x, y0, list.w, row_h - theme.px(6.0));
            y0 += row_h;
            if row.contains(x, y) {
                let uri = p.uri.clone();
                self.state.add_plugin(board, &uri);
                self.screen = Screen::Pedals;
                self.scroll = 0.0;
                return;
            }
        }
    }

    fn press_controls(&mut self, theme: &Theme, board: &str, plugin: usize, x: f32, y: f32) {
        let (list, rows) = self.control_rows(theme, board, plugin);
        // Footer: the AUDITION / STOP button toggles the edit bus
        if self.controls_audition_button(theme).contains(x, y) {
            if self.state.edit_bus.as_deref() == Some(board) {
                self.state.audition(None);
            } else {
                self.state.audition(Some(board));
            }
            return;
        }
        // Only rows actually inside the visible list take taps: a row scrolled
        // past the list edge is painted clipped away, so a tap there would hit
        // an invisible control (it used to start a Treble drag when tapping the
        // footer band).  Taps on the clipped part fall through to scrolling.
        for (idx, r) in rows.iter().enumerate() {
            if r.row.bottom() <= list.y || r.row.y >= list.bottom() {
                continue;
            }
            let visible = r.row.intersect(&list);
            if r.reset.contains(x, y) {
                self.state.reset_param(board, plugin, &r.port.symbol);
                return;
            }
            if !visible.contains(x, y) {
                continue;
            }
            if r.port.toggled {
                // toggles flip on press
                let cur = self.param_value(board, plugin, &r.port);
                let next = if cur >= 0.5 { 0.0 } else { 1.0 };
                self.state.set_param(board, plugin, &r.port.symbol, next, true);
                return;
            }
            if r.port.is_enum() {
                // Enumeration with named options (Model, Tonestack Model,
                // Cab Model): tapping the row opens the pick list.  The
                // Controls scroll offset is kept so returning lands on the
                // same rows.
                self.controls_scroll = self.scroll;
                self.scroll = 0.0;
                self.screen = Screen::PickOption {
                    board: board.to_string(),
                    plugin,
                    port: r.port.symbol.clone(),
                };
                return;
            }
            if r.port.integer {
                // -/+ stepper (integer without named options): the buttons
                // step by one, the middle shows the value and does nothing
                let step = Self::integer_step(&r.port);
                let (minus, plus) = Self::stepper_buttons(theme, r.lane);
                let cur = self.param_value(board, plugin, &r.port);
                let next = if minus.contains(x, y) {
                    Some(cur - step)
                } else if plus.contains(x, y) {
                    Some(cur + step)
                } else {
                    None
                };
                if let Some(v) = next {
                    let v = r.port.clamp(v);
                    self.state.set_param(board, plugin, &r.port.symbol, v, true);
                }
                return;
            }
            // Start dragging the lane
            let cur = self.param_value(board, plugin, &r.port);
            let v = self.value_for_x(&r.port, &r.lane, x);
            self.state.set_param(board, plugin, &r.port.symbol, v, true);
            self.drag = Some(Drag::Control {
                plugin,
                port: idx,
                lane: r.lane,
            });
            self.drag_start = Some(DragStart { value: cur });
            return;
        }
        // No control hit: a vertical drag scrolls the control list
        self.drag = Some(Drag::Scroll {
            start_y: y,
            start_scroll: self.scroll,
        });
    }

    fn press_prompt(&mut self, theme: &Theme, action: &PromptAction, kind: PromptKind, x: f32, y: f32) {
        let _ = theme;
        if kind == PromptKind::SaveDiscardCancel {
            let (panel, buttons) = self.prompt_panel();
            let cols = buttons.columns(3, theme.px(12.0));
            for (i, r) in cols.iter().enumerate() {
                if r.inset_xy(theme.px(4.0), theme.px(4.0)).contains(x, y) {
                    match i {
                        0 => {
                            // Save then leave
                            match self.state.save() {
                                Ok(()) => {
                                    self.open = false;
                                    self.request_close();
                                }
                                Err(e) => self.state.toast(format!("Save failed: {e}")),
                            }
                        }
                        1 => {
                            // Discard and leave
                            self.state.discard_draft();
                            self.open = false;
                            self.screen = Screen::Pedals;
                        }
                        _ => self.screen = Screen::Pedals,
                    }
                    let _ = panel;
                    return;
                }
            }
            return;
        }
        let (panel, _buttons) = self.prompt_panel();
        let _ = panel;
        // Text prompt: on-screen keyboard of A-Z, 0-9, space, backspace plus
        // OK / Cancel; confirm: Yes / No.
        let (keys, ok_cancel) = prompt_keys(&self.prompt_panel(), theme);
        // A prompt opened from a screen other than Pedals (Boards, PickColour,
        // Browse) returns there on Cancel/OK instead of dropping to Pedals.
        let return_screen = self.prompt_return.take().unwrap_or(Screen::Pedals);
        let (ok, cancel) = ok_cancel;
        if kind == PromptKind::Confirm {
            if ok.contains(x, y) {
                self.confirm_prompt(action.clone());
            } else if cancel.contains(x, y) {
                self.screen = return_screen;
            }
            return;
        }
        for (ch, r) in keys {
            if r.contains(x, y) {
                match ch {
                    '\u{8}' => {
                        self.prompt_text.pop();
                    }
                    ' ' => {
                        if self.prompt_text.len() < 24 {
                            self.prompt_text.push(' ');
                        }
                    }
                    c => {
                        if self.prompt_text.chars().count() < 24 {
                            self.prompt_text.push(c);
                        }
                    }
                }
                return;
            }
        }
        if ok.contains(x, y) {
            let text = self.prompt_text.trim().to_string();
            if !text.is_empty() {
                self.confirm_prompt(action.clone());
            } else {
                self.screen = return_screen;
            }
        } else if cancel.contains(x, y) {
            self.screen = return_screen;
        }
    }

    fn press_pick_board(&mut self, theme: &Theme, slot: u8, x: f32, y: f32) {
        let list = self.pick_list(&theme);
        let row_h = theme.px(ROW_H);
        let mut y0 = list.y - self.scroll;
        // First row: "Empty" (unassign)
        let empty = RectF::new(list.x, y0, list.w, row_h - theme.px(6.0));
        y0 += row_h;
        if empty.contains(x, y) {
            self.state.assign(slot, None);
            self.screen = Screen::Pedals;
            return;
        }
        for b in &self.state.boards {
            let row = RectF::new(list.x, y0, list.w, row_h - theme.px(6.0));
            y0 += row_h;
            if row.contains(x, y) {
                let name = b.name.clone();
                self.state.assign(slot, Some(&name));
                self.screen = Screen::Pedals;
                return;
            }
        }
    }

    fn press_pick_colour(&mut self, theme: &Theme, board: &str, x: f32, y: f32) {
        let (cells, none) = self.colour_cells(theme);
        if none.contains(x, y) {
            self.state.recolour_board(board, None);
            self.screen = Screen::Boards;
            return;
        }
        for (colour, r) in cells {
            if r.contains(x, y) {
                self.state.recolour_board(board, Some(&colour));
                self.screen = Screen::Boards;
                return;
            }
        }
    }

    fn confirm_prompt(&mut self, action: PromptAction) {
        match action {
            PromptAction::NewBoard => {
                let name = self.prompt_text.trim().to_string();
                if !name.is_empty() {
                    let n = self.state.new_board(&name);
                    // Select the new board in the list so Rename / Duplicate /
                    // Delete act on it straight away
                    self.select_board_in_list(&n);
                    self.state.toast(format!("{n} created (unassigned)"));
                }
                self.screen = Screen::Boards;
            }
            PromptAction::RenameBoard(old) => {
                let new = self.prompt_text.trim().to_string();
                if !new.is_empty() && new != old {
                    if self.state.boards.iter().any(|b| b.name == new) {
                        self.state.toast(format!("A board named {new} already exists"));
                    } else {
                        self.state.rename_board(&old, &new);
                        // Keep the renamed board selected (rename_board updates
                        // the focus, but this also works when it was not set)
                        self.select_board_in_list(&new);
                    }
                }
                self.screen = Screen::Boards;
            }
            PromptAction::RenameBoardFrom(old, _) => {
                let new = self.prompt_text.trim().to_string();
                if !new.is_empty() {
                    self.state.rename_board(&old, &new);
                }
                self.screen = Screen::Pedals;
            }
            PromptAction::DeleteBoard(name) => {
                self.state.delete_board(&name);
                self.screen = Screen::Boards;
            }
            PromptAction::SearchPlugins => {
                self.browse_query = self.prompt_text.trim().to_string();
                self.scroll = 0.0;
                self.screen = match self.browse_return.take() {
                    Some(board) => Screen::Browse { board },
                    None => Screen::Pedals,
                };
            }
            PromptAction::LeaveEdit => unreachable!("handled by the Save/Discard/Cancel buttons"),
        }
    }

    fn open_prompt(&mut self, title: &str, action: PromptAction, kind: PromptKind) {
        if let Screen::Browse { board } = &self.screen
            && self.browse_return.is_none()
        {
            self.browse_return = Some(board.clone());
        }
        // Cancel returns to Boards / PickColour / Browse; a prompt opened
        // from Pedals returns to Pedals
        self.prompt_return = match &self.screen {
            Screen::Boards | Screen::PickColour { .. } | Screen::Browse { .. } => {
                Some(self.screen.clone())
            }
            _ => None,
        };
        self.prompt_text = match &action {
            PromptAction::RenameBoard(old) => old.clone(),
            PromptAction::SearchPlugins => self.browse_query.clone(),
            _ => String::new(),
        };
        self.screen = Screen::Prompt {
            title: title.to_string(),
            text: match kind {
                PromptKind::Confirm => String::new(),
                _ => self.prompt_text.clone(),
            },
            action,
            kind,
        };
    }

    fn begin_browse(&mut self, board: &str) {
        self.browse_query.clear();
        self.screen = Screen::Browse {
            board: board.to_string(),
        };
        self.scroll = 0.0;
        self.state.catalogue.ensure_loaded(false);
    }

    /// Value of a control from the draft (falls back to the catalogue default)
    fn param_value(&self, board: &str, plugin: usize, port: &Port) -> f32 {
        self.state
            .board(board)
            .and_then(|b| b.plugins.get(plugin))
            .and_then(|p| p.params.get(&port.symbol).copied())
            .unwrap_or(port.default)
    }

    fn value_for_x(&self, port: &Port, lane: &RectF, x: f32) -> f32 {
        let t = ((x - lane.x) / lane.w.max(1.0)).clamp(0.0, 1.0);
        port.pos_to_value(t)
    }

    fn focused_board(&self) -> Option<String> {
        self.state.focused().map(|(b, _)| b)
    }

    fn first_board_name(&self) -> Option<String> {
        self.state.boards.first().map(|b| b.name.clone())
    }

    /// The board selected in the Boards list: the one last picked there,
    /// else the focused board, else the first board.  Selection lives in
    /// `selected_board`, not in `state.focus` (that is the open Controls
    /// plugin, which the Pedals screen reads via `focused_board`).
    fn selected_board_in_list(&self) -> Option<String> {
        if let Some(b) = &self.selected_board
            && self.state.boards.iter().any(|x| &x.name == b)
        {
            return Some(b.clone());
        }
        self.focused_board()
            .filter(|b| self.state.boards.iter().any(|x| &x.name == b))
            .or_else(|| self.state.boards.first().map(|b| b.name.clone()))
    }

    fn select_board_in_list(&mut self, name: &str) {
        self.selected_board = Some(name.to_string());
        // Keep the open Controls plugin (`state.focus`, `board#index`) in
        // step when its board is renamed; the index is unchanged
        if let Some((board, idx)) = self.state.focused()
            && board != name
            && self.state.boards.iter().any(|b| b.name == board)
        {
            self.state.focus = Some(format!("{name}#{idx}"));
        }
    }

    fn pick_list(&self, theme: &Theme) -> RectF {
        let body = self.body(theme);
        body.inset_xy(theme.pad(), theme.gap())
    }

    /// The catalogue metadata of a plugin on a board
    fn plugin_meta(&self, board: &str, plugin: usize) -> Option<CataloguePlugin> {
        let uri = self
            .state
            .board(board)
            .and_then(|b| b.plugins.get(plugin))
            .map(|p| p.uri.clone())?;
        self.state
            .catalogue
            .catalogue()
            .and_then(|c| c.find(&uri).or_else(|| c.find_uri_suffix(&uri)).cloned())
    }

    /// The catalogue port named `symbol` on a plugin
    fn port_of(&self, board: &str, plugin: usize, symbol: &str) -> Option<Port> {
        self.plugin_meta(board, plugin)
            .and_then(|cp| cp.ports.into_iter().find(|p| p.symbol == symbol))
    }

    /// The display name of a control port (`lv2:name`, e.g. "Model",
    /// "Tonestack Model", "Cab Model")
    fn port_name(&self, board: &str, plugin: usize, symbol: &str) -> Option<String> {
        self.port_of(board, plugin, symbol).map(|p| p.name)
    }

    fn press_pick_option(&mut self, theme: &Theme, board: &str, plugin: usize, port: &str, x: f32, y: f32) {
        let list = self.pick_list(theme);
        let row_h = theme.px(ROW_H);
        let Some(p) = self.port_of(board, plugin, port) else {
            self.screen = Screen::Controls { board: board.to_string(), plugin };
            self.scroll = self.controls_scroll;
            return;
        };
        let mut y0 = list.y - self.scroll;
        for sp in &p.scale_points {
            let row = RectF::new(list.x, y0, list.w, row_h - theme.px(6.0));
            y0 += row_h;
            // only rows visible inside the list take taps (a row scrolled
            // past the edge is painted clipped away)
            if row.bottom() <= list.y || row.y >= list.bottom() {
                continue;
            }
            if row.intersect(&list).contains(x, y) {
                self.state.set_param(board, plugin, port, p.clamp(sp.value), true);
                self.screen = Screen::Controls { board: board.to_string(), plugin };
                self.scroll = self.controls_scroll;
                return;
            }
        }
    }

    fn prompt_panel(&self) -> (RectF, RectF) {
        let b = self.bounds;
        let w = (b.w * 0.60).min(760.0).max(320.0);
        let h = (b.h * 0.80).min(560.0).max(280.0);
        let panel = RectF::new(b.center_x() - w / 2.0, b.center_y() - h / 2.0, w, h);
        let inner = panel.inset(20.0);
        let (title, rest) = inner.split_top(52.0);
        let _ = title;
        let (_, buttons) = rest.split_bottom(64.0);
        (panel, buttons)
    }

    fn colour_cells(&self, theme: &Theme) -> (Vec<(String, RectF)>, RectF) {
        let b = self.bounds;
        let w = (b.w * 0.6).min(700.0);
        let h = (b.h * 0.5).min(340.0);
        let panel = RectF::new(b.center_x() - w / 2.0, b.center_y() - h / 2.0, w, h);
        let inner = panel.inset(20.0);
        let (_, rest) = inner.split_top(52.0);
        let (_, grid) = rest.split_bottom(64.0);
        let colours = ["#e55353", "#e5a53d", "#3da53d", "#3da5ff", "#7a5cff", "#b98aff", "#e553b8", "#8e98a8"];
        let cols = 4;
        let cell_w = (grid.w - theme.px(8.0) * (cols as f32 - 1.0)) / cols as f32;
        let cell_h = theme.px(64.0);
        let mut out = Vec::new();
        for (i, c) in colours.iter().enumerate() {
            let cx = grid.x + (i % cols) as f32 * (cell_w + theme.px(8.0));
            let cy = grid.y + (i / cols) as f32 * (cell_h + theme.px(8.0));
            out.push((c.to_string(), RectF::new(cx, cy, cell_w, cell_h)));
        }
        let none = RectF::new(grid.x, grid.y + 2.0 * (cell_h + theme.px(8.0)) + theme.px(16.0), theme.px(160.0), cell_h);
        (out, none)
    }

    fn press_scroll_down(&mut self, x: f32, y: f32) {
        // The start of a scrollable drag; the press handler may already have
        // consumed the point.
        let _ = (x, y);
    }

    fn max_scroll(&self, theme: &Theme) -> f32 {
        match &self.screen {
            Screen::Pedals => {
                let rows = self.pedal_rows(theme);
                let bottom = rows.last().map(|(r, _)| r.bottom()).unwrap_or(0.0);
                let list = self.pedals_list(theme);
                (bottom - list.bottom() + self.scroll).max(0.0)
            }
            Screen::Boards => {
                let (list, _) = self.board_list(theme);
                let total = self.state.boards.len() as f32 * theme.px(ROW_H);
                (total - list.h).max(0.0)
            }
            Screen::Browse { .. } => {
                let (_, rest) = self.browse_rows(theme);
                let chip = CHIPS[self.browse_chip.min(CHIPS.len() - 1)];
                let n = self
                    .state
                    .catalogue
                    .catalogue()
                    .map(|c| c.search(chip, &self.browse_query).len())
                    .unwrap_or(0);
                (n as f32 * theme.px(ROW_H) - rest.h).max(0.0)
            }
            Screen::Controls { board, plugin } => {
                // Row rects are positioned with `- self.scroll` applied, so
                // add the current scroll back to get the scroll-independent
                // content height (using the scrolled bottom directly would
                // shrink the maximum as the user scrolls, capping the list
                // at about half way)
                let (list, rows) = self.control_rows(theme, board, *plugin);
                let content_h = rows
                    .last()
                    .map(|r| r.row.bottom() - list.y + self.scroll + theme.gap())
                    .unwrap_or(0.0);
                (content_h - list.h).max(0.0)
            }
            Screen::PickOption { board, plugin, port } => {
                let list = self.pick_list(theme);
                let n = self
                    .port_of(board, *plugin, port)
                    .map(|p| p.scale_points.len())
                    .unwrap_or(0);
                (n as f32 * theme.px(ROW_H) - list.h).max(0.0)
            }
            _ => 0.0,
        }
    }
}

/// On-screen keyboard geometry and buttons for a text prompt
///
/// Layout: three rows of ten keys (`A..T`, `U..Z`, `0..3`, and the start of
/// the digit row) — the characters are laid out 10 per row for the first
/// three rows (30 keys: A-Z, 0-3) and the fourth row holds the remaining
/// digits 4-9, a wide space bar and a backspace key.
#[allow(clippy::type_complexity)]
fn prompt_keys(panel: &(RectF, RectF), theme: &Theme) -> (Vec<(char, RectF)>, (RectF, RectF)) {
    let (p, buttons) = panel;
    let inner = p.inset(20.0);
    let (_, rest) = inner.split_top(52.0);
    let (_field, rest) = rest.split_top(theme.px(48.0));
    // Keyboard occupies the remaining space above the buttons
    let kb = RectF::new(
        rest.x,
        rest.y + theme.px(8.0),
        rest.w,
        (buttons.y - rest.y - theme.px(16.0)).max(0.0),
    );
    let rows = 4usize;
    let cols = 10usize;
    let gap = theme.px(4.0);
    let kw = (kb.w - gap * (cols as f32 - 1.0)) / cols as f32;
    let kh = (kb.h - gap * (rows as f32 - 1.0)) / rows as f32;
    let chars: Vec<char> = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789".chars().collect();
    let mut keys = Vec::new();
    // The first three rows: 30 characters (A-Z and 0-3)
    for (i, c) in chars.iter().take(rows * cols - cols).enumerate() {
        let row = i / cols;
        let col = i % cols;
        let r = RectF::new(
            kb.x + col as f32 * (kw + gap),
            kb.y + row as f32 * (kh + gap),
            kw,
            kh,
        );
        keys.push((*c, r));
    }
    // The last row: the remaining digits (4-9), the space bar and backspace
    let last_row_y = kb.y + (rows as f32 - 1.0) * (kh + gap);
    let mut col = 0usize;
    for c in chars.iter().skip(rows * cols - cols) {
        let r = RectF::new(
            kb.x + col as f32 * (kw + gap),
            last_row_y,
            kw,
            kh,
        );
        keys.push((*c, r));
        col += 1;
    }
    let remaining = cols.saturating_sub(col);
    let space_cols = remaining.saturating_sub(1).max(1);
    let space_w = space_cols as f32 * kw + (space_cols as f32 - 1.0) * gap;
    keys.push((' ', RectF::new(kb.x + col as f32 * (kw + gap), last_row_y, space_w, kh)));
    col += space_cols;
    let bs_w = (kb.right() - (kb.x + col as f32 * (kw + gap))).max(kw);
    keys.push(('\u{8}', RectF::new(kb.x + col as f32 * (kw + gap), last_row_y, bs_w, kh)));
    // OK on the left, CANCEL on the right of the button row
    let (ok, cancel) = buttons.split_left(buttons.w / 2.0 - theme.px(6.0));
    (
        keys,
        (
            ok.inset_xy(theme.px(4.0), theme.px(4.0)),
            cancel.inset_xy(theme.px(4.0), theme.px(4.0)),
        ),
    )
}

/// A small button look: fill + rounded border + centred label
#[allow(clippy::too_many_arguments)]
fn button(
    canvas: &mut Canvas,
    r: RectF,
    label: &str,
    active: bool,
    accent: Colour,
    theme: &Theme,
) {
    let bg = if active { accent } else { BUTTON };
    let fg = if active { TEXT_ON_ACCENT } else { TEXT };
    let radius = theme.radius() * 0.8;
    canvas.fill_rounded(r, radius, bg);
    if !active {
        canvas.stroke_rounded(r, radius, BORDER);
    }
    let w = r.w.max(1.0);
    let size = (r.h * 0.42).min((w * 0.9) / (label.chars().count().max(1) as f32 * 0.62)).max(theme.px(10.0));
    canvas.text(label, r, FONT_SANS_BOLD, size, fg, Align::Center, VAlign::Middle);
}

impl Widget for EditorOverlay {
    fn bounds(&self) -> RectF {
        self.bounds
    }

    fn is_visible(&self) -> bool {
        self.open
    }

    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        let mut changed = false;
        if let Some(flag) = &self.open_flag
            && flag.swap(false, std::sync::atomic::Ordering::SeqCst)
            && !self.is_open()
        {
            self.open();
            changed = true;
        }
        changed | self.state.poll()
    }

    fn on_pointer(&mut self, event: PointerEvent) {
        match event.kind {
            MouseEventType::Down => {
                self.drag = None;
                self.press(event.x, event.y);
                // If a list screen was hit without a control, start a scroll
                if self.drag.is_none() {
                    match self.screen {
                        Screen::Pedals
                        | Screen::Boards
                        | Screen::Browse { .. }
                        | Screen::Controls { .. }
                        | Screen::PickBoard { .. }
                        | Screen::PickOption { .. } => {
                            let theme = self.theme();
                            let (top, ..) = self.top_bar(&theme);
                            if !top.contains(event.x, event.y) && self.max_scroll(&theme) > 0.0 {
                                self.drag = Some(Drag::Scroll {
                                    start_y: event.y,
                                    start_scroll: self.scroll,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            MouseEventType::Move => match self.drag.clone() {
                Some(Drag::Scroll { start_y, start_scroll }) => {
                    let theme = self.theme();
                    let dy = event.y - start_y;
                    self.scroll = (start_scroll - dy).clamp(0.0, self.max_scroll(&theme));
                }
                Some(Drag::Control { plugin, port, lane }) => {
                    let Screen::Controls { board, .. } = self.screen.clone() else {
                        return;
                    };
                    let (_, rows) = self.control_rows(&self.theme(), &board, plugin);
                    let Some(r) = rows.get(port) else { return };
                    let v = self.value_for_x(&r.port, &lane, event.x);
                    self.state.set_param(&board, plugin, &r.port.symbol, v, false);
                }
                _ => {}
            },
            MouseEventType::Up => {
                match self.drag.take() {
                    Some(Drag::Control { plugin, port, .. }) => {
                        // Send the final value immediately
                        if let Screen::Controls { board, .. } = self.screen.clone() {
                            let (_, rows) = self.control_rows(&self.theme(), &board, plugin);
                            if let Some(r) = rows.get(port) {
                                let v = self.param_value(&board, plugin, &r.port);
                                self.state.set_param(&board, plugin, &r.port.symbol, v, true);
                            }
                        }
                    }
                    _ => {}
                }
                self.drag_start = None;
            }
        }
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        let title_font = FONT_SANS_BOLD;
        canvas.fill(b, BG);
        // ---- top bar ----
        let (top, back, undo, save, title) = self.top_bar(&theme);
        canvas.fill(top, BAR_BG);
        canvas.fill(RectF::new(0.0, top.bottom() - 1.0, b.w, 1.0), BORDER);
        button(canvas, back, "< BACK", false, INFO, &theme);
        let can_save = self.state.dirty();
        button(canvas, undo, "UNDO", false, INFO, &theme);
        button(canvas, save, "SAVE", can_save, GOOD, &theme);
        let title_text = match &self.screen {
            Screen::Pedals => "PEDALS".to_string(),
            Screen::Boards => "BOARDS".to_string(),
            Screen::Browse { board } => format!("ADD TO {board}"),
            Screen::Controls { board, plugin } => {
                let name = self.plugin_name(board, *plugin);
                format!("{name}  —  {board}")
            }
            Screen::Prompt { title, .. } => title.clone(),
            Screen::PickBoard { slot } => format!("BOARD ON SWITCH {slot}"),
            Screen::PickColour { board } => format!("COLOUR OF {board}"),
            Screen::PickOption { board, plugin, port } => {
                let name = self.plugin_name(board, *plugin);
                let port_name = self.port_name(board, *plugin, port).unwrap_or_else(|| port.clone());
                format!("{port_name}  —  {name}")
            }
        };
        canvas.text(&title_text, title, title_font, theme.font_heading(), TEXT, Align::Center, VAlign::Middle);
        // Unsaved-changes badge: next to the title, so a dirty draft is
        // visible while editing (SAVE is also filled in when there is
        // something to save)
        if self.state.dirty() {
            let w = theme.px(110.0);
            let pill = RectF::new(title.right() - w, title.y + theme.px(6.0), w, title.h - theme.px(12.0));
            canvas.fill_rounded(pill, theme.radius(), WARN);
            canvas.text("● UNSAVED", pill, FONT_SANS_BOLD, theme.font_small(), TEXT_ON_ACCENT, Align::Center, VAlign::Middle);
        }
        // status pill
        if let EditorStatus::Busy = self.state.status {
            let pill = RectF::new(title.right() - theme.px(150.0), title.y + theme.px(6.0), theme.px(140.0), title.h - theme.px(12.0));
            canvas.fill_rounded(pill, theme.radius(), BUTTON_PRESSED);
            canvas.text("APPLYING…", pill, FONT_SANS_BOLD, theme.font_small(), TEXT, Align::Center, VAlign::Middle);
        }
        // ---- screens ----
        match self.screen.clone() {
            Screen::Pedals => self.paint_pedals(canvas),
            Screen::Boards => self.paint_boards(canvas),
            Screen::Browse { board } => self.paint_browse(canvas, &board),
            Screen::Controls { board, plugin } => self.paint_controls(canvas, &board, plugin),
            Screen::Prompt { .. } => self.paint_prompt(canvas),
            Screen::PickBoard { slot } => self.paint_pick_board(canvas, slot),
            Screen::PickColour { board } => self.paint_pick_colour(canvas, &board),
            Screen::PickOption { board, plugin, port } => {
                self.paint_pick_option(canvas, &board, plugin, &port)
            }
        }
        // Toast: drawn over the screen, just below the top bar (the screen
        // body would cover it if it were drawn with the top bar)
        if let Some(msg) = self.state.toast_text() {
            let text = msg.to_string();
            let w = theme.px(520.0).min(b.w - theme.px(40.0));
            let pill = RectF::new(
                (b.center_x() - w / 2.0).round(),
                top.bottom() + theme.px(8.0),
                w,
                theme.px(34.0),
            );
            let colour = if self.state.last_error.is_some() { WARN } else { GOOD };
            canvas.fill_rounded(pill, theme.radius() * 0.8, colour);
            canvas.text(&text, pill, FONT_SANS_BOLD, theme.font_small(), TEXT_ON_ACCENT, Align::Center, VAlign::Middle);
        }
    }
}

impl EditorOverlay {
    fn plugin_name(&self, board: &str, plugin: usize) -> String {
        let uri = self
            .state
            .board(board)
            .and_then(|b| b.plugins.get(plugin))
            .map(|p| p.uri.clone());
        uri.and_then(|u| {
            self.state
                .catalogue
                .catalogue()
                .and_then(|c| c.find(&u))
                .map(|p| p.short_name())
        })
        .unwrap_or_else(|| "Plugin".to_string())
    }

    fn paint_pedals(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let body = self.body(&theme);
        canvas.fill(body, BG);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let footer = RectF::new(inner.x, inner.bottom() - theme.px(56.0), inner.w, theme.px(56.0));
        let list_top = inner.y;
        // Clip rows to the list area by skipping rows outside; simple
        let rows = self.pedal_rows(&theme);
        let list_bottom = footer.y - theme.px(4.0);

        for (row, slot) in rows {
            if row.y >= list_bottom || row.bottom() <= list_top {
                continue;
            }
            let selected = self.state.selected_slot == Some(slot);
            let board_name = self.state.assignment.board_for(slot).map(str::to_string);
            let board = board_name.as_deref().and_then(|n| self.state.board(n)).cloned();
            let accent = board
                .as_ref()
                .and_then(|b| b.colour.as_deref())
                .and_then(parse_colour)
                .unwrap_or(ACCENT);
            let radius = theme.radius();
            canvas.fill_rounded(row, radius, if selected { PANEL } else { BAR_BG });
            canvas.stroke_rounded(row, radius, if selected { accent } else { BORDER });
            // Heading: switch number, board name, assignment state
            let heading = RectF::new(row.x, row.y, row.w, theme.px(42.0));
            let (num, rest) = heading.split_left(theme.px(40.0));
            canvas.text(&slot.to_string(), num.inset_xy(theme.px(8.0), 0.0), FONT_SANS_BOLD, theme.font_heading(), if selected { accent } else { TEXT_DIM }, Align::Left, VAlign::Middle);
            let name = board_name.clone().unwrap_or_else(|| "Empty".to_string());
            let sub = if board.is_none() {
                "tap to choose a board".to_string()
            } else if selected {
                "ACTIVE  •  selected switch".to_string()
            } else {
                format!("assigned  •  {} plugin(s)", board.as_ref().map(|b| b.plugins.len()).unwrap_or(0))
            };
            let name_rect = RectF::new(rest.x, rest.y + theme.px(2.0), rest.w - theme.px(320.0), theme.px(20.0));
            canvas.text(&name, name_rect, FONT_SANS_BOLD, theme.font_body(), TEXT, Align::Left, VAlign::Middle);
            let sub_rect = RectF::new(rest.x, rest.y + theme.px(20.0), rest.w - theme.px(320.0), theme.px(18.0));
            canvas.text(&sub, sub_rect, FONT_SANS, theme.font_small(), if selected { GOOD } else { TEXT_DIM }, Align::Left, VAlign::Middle);
            // Buttons: Assign..., Audition
            let assign = RectF::new(row.right() - theme.px(208.0), row.y + theme.px(4.0), theme.px(96.0), theme.px(34.0));
            let audition = RectF::new(assign.x - theme.px(108.0), assign.y, theme.px(100.0), assign.h);
            let on_bus = board_name
                .as_deref()
                .is_some_and(|n| self.state.edit_bus.as_deref() == Some(n));
            button(canvas, audition, if on_bus { "STOP" } else { "AUDITION" }, on_bus, GOOD, &theme);
            button(canvas, assign, "ASSIGN…", false, INFO, &theme);
            let Some(board) = board else { continue };
            // Chips
            let chips_y = row.y + theme.px(46.0) + theme.px(6.0);
            let chip_w = theme.px(210.0);
            let chip_gap = theme.px(8.0);
            let avail_w = row.w - theme.px(8.0);
            let per_row = ((avail_w + chip_gap) / (chip_w + chip_gap)).floor().max(1.0) as usize;
            for (i, _plugin) in board.plugins.iter().enumerate() {
                let col = i % per_row;
                let line = i / per_row;
                let chip = RectF::new(
                    row.x + theme.px(8.0) + col as f32 * (chip_w + chip_gap),
                    chips_y + line as f32 * (theme.px(CHIP_H) + theme.px(8.0)),
                    chip_w,
                    theme.px(CHIP_H),
                );
                if chip.bottom() > list_bottom {
                    continue;
                }
                self.paint_chip(canvas, chip, i, &board.name);
            }
            // "+" chip
            let idx = board.plugins.len();
            let col = idx % per_row;
            let line = idx / per_row;
            let add = RectF::new(
                row.x + theme.px(8.0) + col as f32 * (chip_w + chip_gap),
                chips_y + line as f32 * (theme.px(CHIP_H) + theme.px(8.0)),
                theme.px(120.0),
                theme.px(CHIP_H),
            );
            if add.bottom() <= list_bottom {
                button(canvas, add, "+ ADD", false, GOOD, &theme);
            }
        }
        // Footer: Boards..., Audition, New board
        let (b_boards, rest) = footer.split_left(theme.px(170.0));
        let (rest, b_new) = rest.split_right(theme.px(170.0));
        let (b_audition, _) = rest.inset_xy(theme.px(60.0), 0.0).split_left(theme.px(220.0));
        button(canvas, b_boards.inset_xy(theme.px(4.0), theme.px(4.0)), "BOARDS…", false, INFO, &theme);
        button(canvas, b_new.inset_xy(theme.px(4.0), theme.px(4.0)), "+ NEW BOARD", false, GOOD, &theme);
        let bus = self.state.edit_bus.clone();
        let listening = match &bus {
            Some(n) => {
                let muted = self.state.selected_slot.is_none()
                    && self.state.assignment.slots.iter().all(|s| s.board.as_deref() != Some(n.as_str()));
                (format!("AUDITIONING: {n}"), !muted)
            }
            None => ("AUDITION (edit bus)".to_string(), false),
        };
        button(canvas, b_audition.inset_xy(theme.px(4.0), theme.px(4.0)), &listening.0, listening.1 && self.state.edit_bus.is_some(), GOOD, &theme);
    }

    fn paint_chip(&self, canvas: &mut Canvas, chip: RectF, index: usize, board: &str) {
        let theme = canvas.theme();
        let uri = self
            .state
            .board(board)
            .and_then(|b| b.plugins.get(index))
            .map(|p| p.uri.clone());
        let name = uri
            .as_deref()
            .map(|u| {
                self.state
                    .catalogue
                    .catalogue()
                    .and_then(|c| c.find(u).or_else(|| c.find_uri_suffix(u)))
                    .map(|p| p.short_name())
                    .unwrap_or_else(|| short_uri_name(u))
            })
            .unwrap_or_default();
        canvas.fill_rounded(chip, theme.radius() * 0.8, BUTTON);
        canvas.stroke_rounded(chip, theme.radius() * 0.8, BORDER);
        let mv = theme.px(40.0);
        let left = RectF::new(chip.x + 2.0, chip.y, mv - 4.0, chip.h);
        let right = RectF::new(chip.x + mv, chip.y, mv - 4.0, chip.h);
        canvas.text("◀", left, FONT_SANS_BOLD, theme.font_body(), TEXT_DIM, Align::Center, VAlign::Middle);
        canvas.text("▶", right, FONT_SANS_BOLD, theme.font_body(), TEXT_DIM, Align::Center, VAlign::Middle);
        let del_w = theme.px(48.0);
        let del = RectF::new(chip.right() - del_w, chip.y, del_w - 2.0, chip.h);
        canvas.text("✕", del, FONT_SANS_BOLD, theme.font_body(), WARN, Align::Center, VAlign::Middle);
        let mid = RectF::new(chip.x + 2.0 * mv, chip.y, (chip.w - 2.0 * mv - del_w).max(0.0), chip.h);
        // fit the name: drop the index prefix when long, ellipsis if needed
        let label = fit_text(canvas, &format!("{}. {}", index + 1, name), &format!("{name}"), FONT_SANS_BOLD, theme.font_small(), mid.w);
        canvas.text(&label, mid, FONT_SANS_BOLD, theme.font_small(), TEXT, Align::Left, VAlign::Middle);
    }

    fn paint_boards(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let body = self.body(&theme);
        canvas.fill(body, BG);
        let (list, buttons) = self.board_list(&theme);
        if self.state.boards.is_empty() {
            canvas.text("No boards yet — create one with + NEW BOARD", RectF::new(list.x, list.y + 40.0, list.w, 40.0), FONT_SANS_BOLD, theme.font_body(), TEXT_DIM, Align::Center, VAlign::Middle);
        }
        let row_h = theme.px(ROW_H);
        let mut y = list.y - self.scroll;
        let selected = self.selected_board_in_list();
        for b in &self.state.boards {
            if y + row_h > list.y && y < list.bottom() {
                let cur = RectF::new(list.x, y, list.w, row_h - theme.px(8.0));
                let accent = b.colour.as_deref().and_then(parse_colour).unwrap_or(ACCENT);
                canvas.fill_rounded(cur, theme.radius(), if selected.as_deref() == Some(b.name.as_str()) { PANEL } else { BAR_BG });
                canvas.stroke_rounded(cur, theme.radius(), BORDER);
                // colour tile
                let tile = RectF::new(cur.x + theme.px(8.0), cur.y + theme.px(8.0), theme.px(40.0), cur.h - theme.px(16.0));
                let initials: String = b.name.chars().filter(|c| c.is_alphanumeric()).take(2).collect::<String>().to_uppercase();
                canvas.fill_rounded(tile, theme.px(6.0), accent);
                canvas.text(&initials, tile, FONT_SANS_BOLD, theme.font_body(), crate::effects::contrast_text(accent), Align::Center, VAlign::Middle);
                let text_area = RectF::new(tile.right() + theme.px(10.0), cur.y, cur.w - tile.w - theme.px(305.0), cur.h);
                let name = RectF::new(text_area.x, cur.y + theme.px(6.0), text_area.w, theme.px(24.0));
                canvas.text(&b.name, name, FONT_SANS_BOLD, theme.font_body(), TEXT, Align::Left, VAlign::Middle);
                let switches = self.state.assignment.switches_of(&b.name);
                let on_bus = self.state.edit_bus.as_deref() == Some(b.name.as_str());
                let sub = if switches.is_empty() {
                    format!("Unassigned  •  {} plugin(s)", b.plugins.len())
                } else {
                    let list: Vec<String> = switches.iter().map(|s| format!("switch {s}")).collect();
                    format!("Assigned to {}  •  {} plugin(s)", list.join(", "), b.plugins.len())
                };
                let sub = if on_bus { format!("LISTENING  •  {sub}") } else { sub };
                let sub_r = RectF::new(text_area.x, cur.y + theme.px(28.0), text_area.w, theme.px(22.0));
                let sub_colour = if on_bus { GOOD } else if switches.is_empty() { TEXT_DIM } else { GOOD };
                canvas.text(&sub, sub_r, FONT_SANS, theme.font_small(), sub_colour, Align::Left, VAlign::Middle);
                let (row_main, row_right) = cur.split_right(theme.px(285.0));
                let _ = row_main;
                let (aud, rest) = row_right.split_left(theme.px(95.0));
                let (ren, col) = rest.split_left(theme.px(95.0));
                button(canvas, aud.inset_xy(theme.px(2.0), theme.px(8.0)), if on_bus { "STOP" } else { "AUDITION" }, on_bus, GOOD, &theme);
                button(canvas, ren.inset_xy(theme.px(2.0), theme.px(8.0)), "RENAME", false, INFO, &theme);
                button(canvas, col.inset_xy(theme.px(2.0), theme.px(8.0)), "COLOUR", false, INFO, &theme);
            }
            y += row_h;
        }
        // Buttons under the list
        let (b_new, rest) = buttons.split_left(theme.px(150.0));
        let (rest, b_del) = rest.split_right(theme.px(150.0));
        let (rest, b_ren) = rest.split_right(theme.px(150.0));
        let (b_dup, _) = rest.split_left(theme.px(170.0));
        button(canvas, b_new.inset_xy(theme.px(4.0), theme.px(4.0)), "+ NEW", false, GOOD, &theme);
        button(canvas, b_dup.inset_xy(theme.px(4.0), theme.px(4.0)), "DUPLICATE", false, INFO, &theme);
        button(canvas, b_ren.inset_xy(theme.px(4.0), theme.px(4.0)), "RENAME", false, INFO, &theme);
        button(canvas, b_del.inset_xy(theme.px(4.0), theme.px(4.0)), "DELETE", false, WARN, &theme);
    }

    fn paint_browse(&mut self, canvas: &mut Canvas, board: &str) {
        let theme = canvas.theme();
        let body = self.body(&theme);
        canvas.fill(body, BG);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let (top, _rest) = inner.split_top(theme.px(104.0));
        // chips
        let chip_count = CHIPS.len();
        let gap = theme.px(6.0);
        let cw = (top.w - gap * (chip_count as f32 - 1.0)) / chip_count as f32;
        for (i, chip) in CHIPS.iter().enumerate() {
            let r = RectF::new(top.x + i as f32 * (cw + gap), top.y, cw, theme.px(44.0));
            button(canvas, r.inset_xy(theme.px(2.0), theme.px(2.0)), chip, i == self.browse_chip, INFO, &theme);
        }
        // search field and SEARCH button (opens the on-screen keyboard prompt)
        let (field, search_btn) = self.browse_search(&theme, &top);
        canvas.fill_rounded(field, theme.radius() * 0.8, RECESSED);
        canvas.stroke_rounded(field, theme.radius() * 0.8, BORDER);
        let q = if self.browse_query.is_empty() {
            "Filter by name, author or type…".to_string()
        } else {
            self.browse_query.clone()
        };
        let q = fit_text(canvas, &q, &q, FONT_SANS, theme.font_body(), field.w - theme.px(24.0));
        canvas.text(&q, field.inset_xy(theme.px(12.0), 0.0), FONT_SANS, theme.font_body(), if self.browse_query.is_empty() { TEXT_DIM } else { TEXT }, Align::Left, VAlign::Middle);
        button(canvas, search_btn, "SEARCH", false, INFO, &theme);
        let list = _rest;
        match &self.state.catalogue.state {
            crate::lv2::catalogue::CatalogueState::Idle | crate::lv2::catalogue::CatalogueState::Scanning => {
                canvas.text("Scanning plugins…", list, FONT_SANS_BOLD, theme.font_heading(), TEXT, Align::Center, VAlign::Middle);
                return;
            }
            crate::lv2::catalogue::CatalogueState::Empty(e) => {
                canvas.text(e, list, FONT_SANS_BOLD, theme.font_body(), WARN, Align::Center, VAlign::Middle);
                return;
            }
            _ => {}
        }
        let Some(cat) = self.state.catalogue.catalogue() else {
            return;
        };
        let chip = CHIPS[self.browse_chip.min(CHIPS.len() - 1)];
        let plugins: Vec<&CataloguePlugin> = cat.search(chip, &self.browse_query);
        if plugins.is_empty() {
            canvas.text("No matching plugins", list, FONT_SANS_BOLD, theme.font_body(), TEXT_DIM, Align::Center, VAlign::Middle);
        }
        let row_h = theme.px(ROW_H);
        let mut y = list.y - self.scroll;
        for p in plugins {
            if y + row_h > list.y && y < list.bottom() {
                let row = RectF::new(list.x, y, list.w, row_h - theme.px(6.0));
                canvas.fill_rounded(row, theme.radius(), BAR_BG);
                canvas.stroke_rounded(row, theme.radius(), BORDER);
                // thumbnail or initials tile
                let tile = RectF::new(row.x + theme.px(8.0), row.y + theme.px(6.0), row.h - theme.px(12.0), row.h - theme.px(12.0));
                paint_plugin_tile(canvas, tile, p);
                let text = RectF::new(tile.right() + theme.px(12.0), row.y, row.w - tile.w - theme.px(30.0), row.h);
                let name = RectF::new(text.x, row.y + theme.px(6.0), text.w, theme.px(26.0));
                canvas.text(&p.name, name, FONT_SANS_BOLD, theme.font_body(), TEXT, Align::Left, VAlign::Middle);
                let sub = RectF::new(text.x, row.y + theme.px(30.0), text.w, theme.px(20.0));
                let line = if p.author.is_empty() { p.chip().to_string() } else { format!("{}  •  {}", p.author, p.chip()) };
                canvas.text(&line, sub, FONT_SANS, theme.font_small(), TEXT_DIM, Align::Left, VAlign::Middle);
                // add hint
                let add_r = RectF::new(row.right() - theme.px(110.0), row.y + theme.px(10.0), theme.px(100.0), row.h - theme.px(20.0));
                button(canvas, add_r, "+ ADD", true, GOOD, &theme);
            }
            y += row_h;
        }
        let _ = board;
    }

    fn paint_controls(&mut self, canvas: &mut Canvas, board: &str, plugin: usize) {
        let theme = canvas.theme();
        let body = self.body(&theme);
        canvas.fill(body, BG);
        let (list, rows) = self.control_rows(&theme, board, plugin);
        let inner = body.inset_xy(theme.pad(), theme.gap());
        let footer = RectF::new(inner.x, inner.bottom() - theme.px(64.0), inner.w, theme.px(64.0));
        // Find the plugin in the board
        let Some(p) = self.state.board(board).and_then(|b| b.plugins.get(plugin)).cloned() else {
            canvas.text("Plugin not found", list, FONT_SANS_BOLD, theme.font_body(), WARN, Align::Center, VAlign::Middle);
            return;
        };
        let cp = self
            .state
            .catalogue
            .catalogue()
            .and_then(|c| c.find(&p.uri).or_else(|| c.find_uri_suffix(&p.uri)).cloned());
        if cp.is_none() {
            let msg = match &self.state.catalogue.state {
                crate::lv2::catalogue::CatalogueState::Scanning => "Scanning plugins…".to_string(),
                crate::lv2::catalogue::CatalogueState::Empty(e) => e.clone(),
                _ => format!("Plugin metadata not found:\n{}", p.uri),
            };
            canvas.text(&msg, list, FONT_SANS_BOLD, theme.font_body(), TEXT_DIM, Align::Center, VAlign::Middle);
        }
        for r in &rows {
            if r.row.bottom() <= list.y || r.row.y >= list.bottom() {
                continue;
            }
            let value = self.param_value(board, plugin, &r.port);
            canvas.fill_rounded(r.row, theme.radius() * 0.8, BAR_BG);
            canvas.stroke_rounded(r.row, theme.radius() * 0.8, BORDER);
            let (label_area, lane_area) = r.row.split_left(theme.px(190.0));
            let _ = lane_area;
            canvas.text(&r.port.name, label_area.inset_xy(theme.px(12.0), 0.0), FONT_SANS_BOLD, theme.font_body(), TEXT, Align::Left, VAlign::Middle);
            if r.port.toggled {
                // Toggle switch drawn in the lane start
                let t = RectF::new(r.lane.x, r.row.center_y() - theme.px(18.0), theme.px(84.0), theme.px(36.0));
                let on = value >= 0.5;
                let tr = t.h / 2.0;
                canvas.fill_rounded(t, tr, if on { GOOD } else { RECESSED });
                canvas.stroke_rounded(t, tr, BORDER);
                let knob_x = if on { t.right() - tr } else { t.x + tr };
                canvas.fill_circle(knob_x, t.center_y(), tr - theme.px(5.0), TEXT);
                canvas.text(if on { "ON" } else { "OFF" }, RectF::new(t.right() + theme.px(10.0), t.y, theme.px(70.0), t.h), FONT_SANS_BOLD, theme.font_body(), if on { TEXT } else { TEXT_DIM }, Align::Left, VAlign::Middle);
            } else if r.port.is_enum() {
                // Named enumeration (Model, Tonestack Model, Cab Model): a
                // select box showing the web front end's option label; a tap
                // opens the list of options
                let label = r.port.option_label(value).unwrap_or("");
                let box_rect = RectF::new(r.lane.x, r.lane.y, r.lane.w, r.lane.h);
                canvas.fill_rounded(box_rect, theme.radius() * 0.8, BUTTON);
                canvas.stroke_rounded(box_rect, theme.radius() * 0.8, BORDER);
                let (text_area, arrow) = box_rect.split_right(theme.px(40.0));
                let shown = fit_text(canvas, label, label, FONT_SANS_BOLD, theme.font_body(), text_area.w - theme.px(24.0));
                canvas.text(
                    &shown,
                    text_area.inset_xy(theme.px(12.0), 0.0),
                    FONT_SANS_BOLD,
                    theme.font_body(),
                    TEXT,
                    Align::Left,
                    VAlign::Middle,
                );
                canvas.text("▾", arrow, FONT_SANS_BOLD, theme.font_body(), TEXT_DIM, Align::Center, VAlign::Middle);
                button(canvas, r.reset, "↺", false, INFO, &theme);
                continue;
            } else if r.port.integer {
                // -/+ stepper
                let (minus, plus) = Self::stepper_buttons(&theme, r.lane);
                button(canvas, minus, "−", false, INFO, &theme);
                button(canvas, plus, "+", false, INFO, &theme);
                let mid = RectF::new(minus.right(), r.lane.y, plus.x - minus.right(), r.lane.h);
                canvas.text(&r.port.format_value(value), mid, FONT_SANS_BOLD, theme.font_body(), TEXT, Align::Center, VAlign::Middle);
            } else {
                // Slider: filled track + thumb
                let lane = r.lane;
                let bar_h = theme.px(14.0).min(lane.h);
                let track = RectF::new(lane.x, lane.center_y() - bar_h / 2.0, lane.w, bar_h);
                canvas.fill_rounded(track, bar_h / 2.0, RECESSED);
                let t = r.port.value_to_pos(value);
                let filled = RectF::new(track.x, track.y, track.w * t, track.h);
                if filled.w > 0.0 {
                    canvas.fill_rounded(filled, bar_h / 2.0, ACCENT);
                }
                let thumb_w = theme.px(16.0);
                let thumb = RectF::new(
                    (track.x + track.w * t - thumb_w / 2.0).clamp(track.x, track.right() - thumb_w),
                    track.y - theme.px(8.0),
                    thumb_w,
                    track.h + theme.px(16.0),
                );
                canvas.fill_rounded(thumb, thumb_w / 2.0, WHITE);
                // value text at the right of the lane
                canvas.text(&r.port.format_value(value), RectF::new(lane.x, r.row.y - theme.px(2.0), lane.w, theme.px(14.0)), FONT_SANS_BOLD, theme.font_small(), TEXT_DIM, Align::Right, VAlign::Middle);
            }
            // Reset button
            button(canvas, r.reset, "↺", false, INFO, &theme);
        }
        // Footer: audition state
        let on_bus = self.state.edit_bus.as_deref() == Some(board);
        let assigned = self.state.board_assigned(board);
        let (msg, colour) = if on_bus {
            (format!("AUDITIONING: {board} audible on the edit bus"), GOOD)
        } else if assigned {
            (format!("{board} is on a switch — tap AUDITION to hear it while editing"), TEXT_DIM)
        } else {
            (format!("{board} is unassigned — tap AUDITION to hear it; changes are saved on SAVE"), TEXT_DIM)
        };
        let aud_btn = self.controls_audition_button(&theme);
        let msg_r = RectF::new(footer.x, footer.y, (aud_btn.x - footer.x - theme.px(8.0)).max(0.0), footer.h);
        canvas.text(&msg, msg_r, FONT_SANS_BOLD, theme.font_small(), colour, Align::Left, VAlign::Middle);
        let status = self.state.status.clone();
        if matches!(status, EditorStatus::Busy) {
            canvas.text("APPLYING…", aud_btn, FONT_SANS_BOLD, theme.font_small(), TEXT, Align::Center, VAlign::Middle);
        }
        button(canvas, aud_btn, if on_bus { "STOP AUDITION" } else { "AUDITION" }, on_bus, GOOD, &theme);
        if let Some(err) = &self.state.last_error
            && !matches!(status, EditorStatus::Ready)
        {
            let err = fit_text(canvas, err, err, FONT_SANS_BOLD, theme.font_small(), msg_r.w);
            canvas.text(&err, msg_r, FONT_SANS_BOLD, theme.font_small(), WARN, Align::Left, VAlign::Middle);
        }
        // Scroll indicator: when the plugin has more controls than fit on the
        // screen (AMP-X has 14, only 6 fit), show a track + thumb on the right
        // edge of the list so it is clear the list scrolls (drag anywhere
        // outside a control row, or on the clipped strip below the last row).
        let content_h = rows
            .last()
            .map(|r| r.row.bottom() - list.y + theme.gap())
            .unwrap_or(list.h)
            .max(list.h);
        self.paint_scroll_thumb(canvas, list, content_h);
    }

    /// Track + thumb on the right edge of a scrollable list (drawn when the
    /// content is taller than `list`)
    fn paint_scroll_thumb(&self, canvas: &mut Canvas, list: RectF, content_h: f32) {
        if content_h <= list.h {
            return;
        }
        let theme = canvas.theme();
        let track = RectF::new(list.right() + theme.px(4.0), list.y, theme.px(6.0), list.h);
        canvas.fill_rounded(track, track.w / 2.0, RECESSED);
        let thumb_h = (list.h * (list.h / content_h).clamp(0.0, 1.0)).max(theme.px(32.0)).min(list.h);
        let t = (self.scroll / (content_h - list.h)).clamp(0.0, 1.0);
        let thumb = RectF::new(track.x, track.y + (track.h - thumb_h) * t, track.w, thumb_h);
        canvas.fill_rounded(thumb, track.w / 2.0, ACCENT);
    }

    fn paint_prompt(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        canvas.fill(self.bounds, [0x08, 0x09, 0x0c, 0xf0]);
        let (panel, buttons) = self.prompt_panel();
        canvas.fill_rounded(panel, theme.radius(), BAR_BG);
        canvas.stroke_rounded(panel, theme.radius(), BORDER);
        let Screen::Prompt { title, text, kind, .. } = self.screen.clone() else { unreachable!() };
        let inner = panel.inset(20.0);
        let (title_r, rest) = inner.split_top(52.0);
        canvas.text(&title, title_r, FONT_SANS_BOLD, theme.font_heading(), TEXT, Align::Left, VAlign::Middle);
        if kind == PromptKind::SaveDiscardCancel {
            canvas.text(&text, rest, FONT_SANS, theme.font_body(), TEXT_DIM, Align::Left, VAlign::Top);
            let cols = buttons.columns(3, theme.px(12.0));
            button(canvas, cols[0].inset_xy(theme.px(4.0), theme.px(4.0)), "SAVE", true, GOOD, &theme);
            button(canvas, cols[1].inset_xy(theme.px(4.0), theme.px(4.0)), "DISCARD", false, WARN, &theme);
            button(canvas, cols[2].inset_xy(theme.px(4.0), theme.px(4.0)), "CANCEL", false, INFO, &theme);
            return;
        }
        if kind == PromptKind::Confirm {
            canvas.text(&text, rest, FONT_SANS, theme.font_body(), TEXT_DIM, Align::Left, VAlign::Top);
            let (ok, cancel) = buttons.split_left(buttons.w / 2.0 - theme.px(6.0));
            button(canvas, ok.inset_xy(theme.px(4.0), theme.px(4.0)), "YES", true, WARN, &theme);
            button(canvas, cancel.inset_xy(theme.px(4.0), theme.px(4.0)), "NO", false, INFO, &theme);
            return;
        }
        // Text prompt: field + keyboard + OK/Cancel
        let (field, rest) = rest.split_top(theme.px(48.0));
        canvas.fill_rounded(field, theme.radius() * 0.8, RECESSED);
        canvas.stroke_rounded(field, theme.radius() * 0.8, BORDER);
        canvas.text(&self.prompt_text, field.inset_xy(theme.px(10.0), 0.0), FONT_SANS_BOLD, theme.font_body(), TEXT, Align::Left, VAlign::Middle);
        let _ = rest;
        let (keys, (ok, cancel)) = prompt_keys(&(panel, buttons), &theme);
        for (ch, r) in keys {
            let label = match ch {
                '\u{8}' => "⌫".to_string(),
                c => c.to_string(),
            };
            button(canvas, r, &label, false, INFO, &theme);
        }
        button(canvas, ok, "OK", true, GOOD, &theme);
        button(canvas, cancel, "CANCEL", false, INFO, &theme);
    }

    fn paint_pick_board(&mut self, canvas: &mut Canvas, slot: u8) {
        let theme = canvas.theme();
        let body = self.body(&theme);
        canvas.fill(body, BG);
        let list = self.pick_list(&theme);
        let row_h = theme.px(ROW_H);
        let mut y = list.y - self.scroll;
        let current = self.state.assignment.board_for(slot).map(str::to_string);
        let empty = RectF::new(list.x, y, list.w, row_h - theme.px(6.0));
        button(canvas, empty.inset_xy(theme.px(2.0), theme.px(2.0)), "EMPTY (silent switch)", current.is_none(), INFO, &theme);
        y += row_h;
        for b in &self.state.boards {
            if y + row_h > list.y && y < list.bottom() {
                let row = RectF::new(list.x, y, list.w, row_h - theme.px(6.0));
                let cur = current.as_deref() == Some(b.name.as_str());
                button(canvas, row.inset_xy(theme.px(2.0), theme.px(2.0)), &format!("{}  ({} plugin(s))", b.name, b.plugins.len()), cur, ACCENT, &theme);
            }
            y += row_h;
        }
    }

    fn paint_pick_colour(&mut self, canvas: &mut Canvas, board: &str) {
        let theme = canvas.theme();
        canvas.fill(self.bounds, [0x08, 0x09, 0x0c, 0xf0]);
        let (cells, none) = self.colour_cells(&theme);
        // Panel background around the cells: use the bounding box
        let mut all: Vec<&RectF> = cells.iter().map(|(_, r)| r).collect();
        all.push(&none);
        let x0 = all.iter().map(|r| r.x).fold(f32::INFINITY, f32::min);
        let y0 = all.iter().map(|r| r.y).fold(f32::INFINITY, f32::min) - theme.px(80.0);
        let x1 = all.iter().map(|r| r.right()).fold(f32::NEG_INFINITY, f32::max);
        let y1 = all.iter().map(|r| r.bottom()).fold(f32::NEG_INFINITY, f32::max);
        let panel = RectF::new(x0 - theme.px(20.0), y0, x1 - x0 + theme.px(40.0), y1 - y0 + theme.px(20.0));
        canvas.fill_rounded(panel, theme.radius(), BAR_BG);
        canvas.stroke_rounded(panel, theme.radius(), BORDER);
        canvas.text(&format!("COLOUR OF {board}"), RectF::new(x0, y0 + theme.px(10.0), x1 - x0, theme.px(48.0)), FONT_SANS_BOLD, theme.font_heading(), TEXT, Align::Left, VAlign::Middle);
        let current = self.state.board(board).and_then(|b| b.colour.clone());
        for (colour, r) in cells {
            let c = parse_colour(&colour).unwrap_or(ACCENT);
            canvas.fill_rounded(r, theme.radius(), c);
            if current.as_deref() == Some(colour.as_str()) {
                canvas.stroke_rounded(r, theme.radius(), WHITE);
                canvas.stroke_rounded(r.inset(2.0), theme.radius(), WHITE);
            }
        }
        button(canvas, none, "NO COLOUR", current.is_none(), INFO, &theme);
    }

    /// The named options of an enumeration control (`lv2:scalePoint`): the
    /// label the web front end shows for each value; the current value is
    /// highlighted, tapping a row selects it and returns to Controls
    fn paint_pick_option(&mut self, canvas: &mut Canvas, board: &str, plugin: usize, port: &str) {
        let theme = canvas.theme();
        let body = self.body(&theme);
        canvas.fill(body, BG);
        let list = self.pick_list(&theme);
        let row_h = theme.px(ROW_H);
        let Some(p) = self.port_of(board, plugin, port) else {
            canvas.text("Control not found", list, FONT_SANS_BOLD, theme.font_body(), TEXT_DIM, Align::Center, VAlign::Middle);
            return;
        };
        let current = self.param_value(board, plugin, &p);
        let mut y = list.y - self.scroll;
        for sp in &p.scale_points {
            if y + row_h > list.y && y < list.bottom() {
                let row = RectF::new(list.x, y, list.w, row_h - theme.px(6.0));
                let cur = (sp.value - p.clamp(current)).abs() < 0.5;
                button(canvas, row.inset_xy(theme.px(2.0), theme.px(2.0)), &sp.label, cur, ACCENT, &theme);
            }
            y += row_h;
        }
        let content_h = p.scale_points.len() as f32 * row_h;
        self.paint_scroll_thumb(canvas, list, content_h);
    }
}

/// A plugin thumbnail or an initials tile
fn paint_plugin_tile(canvas: &mut Canvas, tile: RectF, p: &CataloguePlugin) {
    let theme = canvas.theme();
    let colour = match p.chip() {
        "Distortion" => [0xe5, 0x53, 0x53, 0xff],
        "Delay" => [0x3d, 0xa5, 0xff, 0xff],
        "Reverb" => [0x7a, 0x5c, 0xff, 0xff],
        "Modulation" => [0x2e, 0xb8, 0x72, 0xff],
        "Dynamics" => [0xe5, 0xa5, 0x3d, 0xff],
        _ => [0x5a, 0x64, 0x76, 0xff],
    };
    canvas.fill_rounded(tile, theme.px(6.0), colour);
    let initials: String = p
        .name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    canvas.text(&initials, tile, FONT_SANS_BOLD, theme.font_body(), crate::effects::contrast_text(colour), Align::Center, VAlign::Middle);
}

/// Fit `preferred` into `max_w` at the given font/size: fall back to `short`,
/// then truncate with an ellipsis
pub fn fit_text(canvas: &mut Canvas, preferred: &str, short: &str, font: &str, size: f32, max_w: f32) -> String {
    if canvas.text_width(preferred, font, size) <= max_w {
        return preferred.to_string();
    }
    if canvas.text_width(short, font, size) <= max_w {
        return short.to_string();
    }
    let mut s: String = short.to_string();
    while s.chars().count() > 1 && canvas.text_width(&format!("{s}…"), font, size) > max_w {
        s.pop();
    }
    format!("{s}…")
}

/// A readable short name from a plugin URI when the catalogue does not know it
pub fn short_uri_name(uri: &str) -> String {
    uri.rsplit(['#', '/']).next().unwrap_or(uri).trim_matches('_').to_string()
}

/// Names for the main screen's cards derived from the active assignment
/// (kept so the Live cards show the board names from `switches.json`)
pub fn names_from_boards(assignment: &pedal_state::SwitchAssignment, boards: &[Board]) -> SlotNames {
    let mut names = SlotNames::new();
    for s in &assignment.slots {
        if let Some(b) = s.board.as_deref().and_then(|n| boards.iter().find(|b| b.name == n)) {
            names.insert(
                s.slot,
                pedal_state::SlotName {
                    name: b.name.clone(),
                    colour: b.colour.clone(),
                },
            );
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qzn3t-ovl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("boards")).unwrap();
        std::fs::write(dir.join("pedal.cfg"), "j LV2 1 pedal_1\nj LV2 2 pedal_2\n").unwrap();
        dir
    }

    #[test]
    fn short_names_and_prompt_keys() {
        assert_eq!(short_uri_name("http://x/y#_bossds1_"), "bossds1");
        assert_eq!(short_uri_name("http://x/y#ts9sim"), "ts9sim");
        let theme = Theme::new(1280, 640);
        let panel = (RectF::new(100.0, 100.0, 600.0, 400.0), RectF::new(120.0, 440.0, 560.0, 56.0));
        let (keys, (ok, cancel)) = prompt_keys(&panel, &theme);
        assert!(keys.iter().any(|(c, _)| *c == 'A'));
        assert!(keys.iter().any(|(c, _)| *c == '9'));
        assert!(keys.iter().any(|(c, _)| *c == '\u{8}'));
        assert!(ok.w < cancel.x + 1.0);
    }

    #[test]
    fn names_and_colours_cover_every_switch() {
        use pedal_state::{Board, Plugin, SwitchAssignment, SwitchSlot};
        let a = SwitchAssignment {
            version: 1,
            slots: vec![
                SwitchSlot { slot: 1, board: Some("A".into()) },
                SwitchSlot { slot: 2, board: None },
            ],
        };
        let boards = vec![Board {
            version: 1,
            name: "A".into(),
            colour: Some("#112233".into()),
            plugins: vec![Plugin { uri: "http://x".into(), params: Default::default() }],
            pipes: vec![],
            volume: None,
            extras: Default::default(),
        }];
        let names = names_from_boards(&a, &boards);
        assert_eq!(names[&1].name, "A");
        assert!(!names.contains_key(&2));
    }

    #[test]
    fn prompt_buttons_are_the_bottom_row_and_keys_fit() {
        let dir = temp_dir("promptgeom");
        let state = EditorState::load(&dir, "127.0.0.1:1");
        let ov = EditorOverlay::new(RectF::new(0.0, 0.0, 1280.0, 640.0), state);
        let theme = Theme::new(1280, 640);
        let (panel, buttons) = ov.prompt_panel();
        // The buttons are the bottom 64 px of the panel's inner area, not
        // the area above them
        assert!(buttons.bottom() <= panel.bottom());
        assert!(buttons.y > panel.center_y(), "buttons at the bottom: {buttons:?}");
        assert!(buttons.h <= 64.0, "{buttons:?}");
        let (keys, (ok, cancel)) = prompt_keys(&(panel, buttons), &theme);
        // All keys have a positive height and are inside the keyboard area
        assert!(keys.len() >= 38, "{}", keys.len());
        for (c, r) in &keys {
            assert!(r.h > 10.0, "key {c:?} has height {}: {r:?}", r.h);
            assert!(r.x >= panel.x && r.right() <= panel.right() + 1.0, "key {c:?}: {r:?}");
        }
        // Digits 4-9 and the space bar exist and do not overlap
        for c in ['4', '5', '6', '7', '8', '9', ' '] {
            assert!(keys.iter().any(|(k, _)| *k == c), "missing key {c:?}");
        }
        // OK and CANCEL are inside the button row
        for r in [ok, cancel] {
            assert!(r.y >= buttons.y && r.bottom() <= buttons.bottom() + 0.5, "{r:?}");
            assert!(r.h > 30.0, "{r:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_visibility_follows_state_open() {
        let dir = temp_dir("vis");
        let state = EditorState::load(&dir, "127.0.0.1:1");
        let mut ov = EditorOverlay::new(RectF::new(0.0, 0.0, 1280.0, 640.0), state);
        assert!(!ov.is_visible());
        ov.open();
        assert!(ov.is_visible());
        ov.open = false;
        assert!(!ov.is_visible());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fake mod-host that accepts every command (so transactions commit)
    fn fake_host() -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 512];
                loop {
                    let n = match s.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(pos) = buf.iter().position(|b| *b == 0) {
                        let msg = String::from_utf8_lossy(&buf[..pos]).to_string();
                        buf.drain(..=pos);
                        let reply = if msg.starts_with("add ") {
                            format!("resp {}", msg.split_whitespace().last().unwrap())
                        } else {
                            "resp 0".to_string()
                        };
                        let _ = s.write_all(format!("{reply}\0").as_bytes());
                    }
                }
            }
        });
        addr
    }

    fn boards_fixture(name: &str) -> (PathBuf, String) {
        let dir = temp_dir(name);
        let host = fake_host();
        let boards = [
            Board {
                version: 1,
                name: "Alpha".into(),
                colour: Some("#e55353".into()),
                plugins: vec![pedal_state::Plugin { uri: "http://x/a".into(), params: Default::default() }],
                pipes: vec![],
                volume: None,
                extras: Default::default(),
            },
            Board {
                version: 1,
                name: "Beta".into(),
                colour: None,
                plugins: vec![pedal_state::Plugin { uri: "http://x/b".into(), params: Default::default() }],
                pipes: vec![],
                volume: None,
                extras: Default::default(),
            },
        ];
        for b in &boards {
            pedal_state::save_board(b, &dir).unwrap();
        }
        let a = pedal_state::SwitchAssignment {
            version: 1,
            slots: vec![
                pedal_state::SwitchSlot { slot: 1, board: Some("Alpha".into()) },
                pedal_state::SwitchSlot { slot: 2, board: None },
            ],
        };
        pedal_state::save_assignment(&a, &dir).unwrap();
        (dir, host)
    }

    fn settle(ov: &mut EditorOverlay) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            ov.state.poll();
            if !ov.state.busy() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "editor stuck busy");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        ov.state.poll();
    }

    fn tap(ov: &mut EditorOverlay, x: f32, y: f32) {
        for kind in [MouseEventType::Down, MouseEventType::Up] {
            ov.on_pointer(PointerEvent { kind, x, y });
        }
    }

    /// Board row geometry on the Boards screen at 1280x640 (row index 0, 1)
    fn boards_row_rects(ov: &mut EditorOverlay) -> Vec<(RectF, RectF)> {
        let theme = Theme::new(1280, 640);
        let (list, _) = ov.board_list(&theme);
        let row_h = theme.px(ROW_H);
        (0..ov.state.boards.len())
            .map(|i| {
                let cur = RectF::new(list.x, list.y + i as f32 * row_h, list.w, row_h - theme.px(8.0));
                let (_, right) = cur.split_right(theme.px(285.0));
                (cur, right)
            })
            .collect()
    }

    #[test]
    fn boards_screen_selects_auditions_renames_and_recolours() {
        let (dir, host) = boards_fixture("boards-actions");
        let state = EditorState::load(&dir, &host);
        let mut ov = EditorOverlay::new(RectF::new(0.0, 0.0, 1280.0, 640.0), state);
        ov.open();
        ov.screen = Screen::Boards;
        let rows = boards_row_rects(&mut ov);
        let (alpha_row, alpha_right) = rows[0].clone();
        let (beta_row, beta_right) = rows[1].clone();

        // Tap the Alpha row: it becomes selected and is put on the edit bus
        tap(&mut ov, alpha_row.x + 40.0, alpha_row.center_y());
        settle(&mut ov);
        assert_eq!(ov.selected_board_in_list().as_deref(), Some("Alpha"));
        assert_eq!(ov.state.edit_bus.as_deref(), Some("Alpha"));
        assert_eq!(ov.screen, Screen::Boards, "first tap selects, stays on Boards");

        // AUDITION button on Beta: selects Beta and puts it on the bus
        let (aud, _) = beta_right.split_left(95.0);
        tap(&mut ov, aud.center_x(), aud.center_y());
        settle(&mut ov);
        assert_eq!(ov.selected_board_in_list().as_deref(), Some("Beta"));
        assert_eq!(ov.state.edit_bus.as_deref(), Some("Beta"));
        // Tapping Beta's AUDITION again stops it
        tap(&mut ov, aud.center_x(), aud.center_y());
        settle(&mut ov);
        assert_eq!(ov.state.edit_bus, None);

        // RENAME button on Beta opens the prompt pre-filled with the name
        let (_, rest) = beta_right.split_left(95.0);
        let (ren, col) = rest.split_left(95.0);
        tap(&mut ov, ren.center_x(), ren.center_y());
        assert!(matches!(&ov.screen, Screen::Prompt { action: PromptAction::RenameBoard(old), kind: PromptKind::Text, .. } if old == "Beta"), "{:?}", ov.screen);
        assert_eq!(ov.prompt_text, "Beta");
        // Type "X" and OK: Beta becomes "BetaX" and we are back on Boards
        let theme = Theme::new(1280, 640);
        let (keys, (ok, _cancel)) = prompt_keys(&ov.prompt_panel(), &theme);
        let (_, x_key) = keys.iter().find(|(c, _)| *c == 'X').unwrap();
        tap(&mut ov, x_key.center_x(), x_key.center_y());
        tap(&mut ov, ok.center_x(), ok.center_y());
        settle(&mut ov);
        assert_eq!(ov.screen, Screen::Boards);
        assert!(ov.state.boards.iter().any(|b| b.name == "BetaX"), "{:?}", ov.state.boards.iter().map(|b| &b.name).collect::<Vec<_>>());
        assert_eq!(ov.selected_board_in_list().as_deref(), Some("BetaX"));

        // COLOUR button opens the colour picker and picking returns to Boards
        let rows = boards_row_rects(&mut ov);
        let (_, beta_right) = rows[1].clone();
        let (_, rest) = beta_right.split_left(95.0);
        let (_, col) = rest.split_left(95.0);
        tap(&mut ov, col.center_x(), col.center_y());
        assert!(matches!(&ov.screen, Screen::PickColour { board } if board == "BetaX"), "{:?}", ov.screen);
        let (cells, _) = ov.colour_cells(&theme);
        let (colour, cell) = cells.first().unwrap().clone();
        tap(&mut ov, cell.center_x(), cell.center_y());
        settle(&mut ov);
        assert_eq!(ov.screen, Screen::Boards);
        assert_eq!(ov.state.board("BetaX").and_then(|b| b.colour.clone()), Some(colour));

        // Tapping the already-selected row again opens the Pedals screen
        let (beta_row, _) = boards_row_rects(&mut ov)[1].clone();
        tap(&mut ov, beta_row.x + 40.0, beta_row.center_y());
        assert_eq!(ov.screen, Screen::Pedals);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_cancel_returns_to_the_opening_screen() {
        let (dir, host) = boards_fixture("boards-cancel");
        let state = EditorState::load(&dir, &host);
        let mut ov = EditorOverlay::new(RectF::new(0.0, 0.0, 1280.0, 640.0), state);
        ov.open();
        ov.screen = Screen::Boards;
        ov.open_prompt("Rename board", PromptAction::RenameBoard("Alpha".into()), PromptKind::Text);
        let theme = Theme::new(1280, 640);
        let (_keys, (_ok, cancel)) = prompt_keys(&ov.prompt_panel(), &theme);
        tap(&mut ov, cancel.center_x(), cancel.center_y());
        assert_eq!(ov.screen, Screen::Boards);
        // The colour picker's BACK also returns to Boards
        ov.screen = Screen::PickColour { board: "Alpha".into() };
        let (_, back, ..) = ov.top_bar(&theme);
        tap(&mut ov, back.center_x(), back.center_y());
        assert_eq!(ov.screen, Screen::Boards);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A board with a 14-control plugin (like AMP-X / gx_amp): the controls
    /// run past the bottom of the 1280x640 Controls screen
    fn amp_fixture(name: &str) -> (PathBuf, String, String) {
        let dir = temp_dir(name);
        let host = fake_host();
        let uri = "http://guitarix.sourceforge.net/plugins/gx_amp#GUITARIX";
        let b = Board {
            version: 1,
            name: "AMP-X".into(),
            colour: None,
            plugins: vec![pedal_state::Plugin {
                uri: uri.into(),
                params: Default::default(),
            }],
            pipes: vec![],
            volume: None,
            extras: Default::default(),
        };
        pedal_state::save_board(&b, &dir).unwrap();
        // The temp pedal declares 2 switches; AMP-X sits on switch 2
        let a = pedal_state::SwitchAssignment {
            version: 1,
            slots: vec![
                pedal_state::SwitchSlot { slot: 1, board: None },
                pedal_state::SwitchSlot { slot: 2, board: Some("AMP-X".into()) },
            ],
        };
        pedal_state::save_assignment(&a, &dir).unwrap();
        (dir, host, uri.to_string())
    }

    fn amp_catalogue(uri: &str) -> crate::lv2::catalogue::Catalogue {
        use crate::lv2::catalogue::{Catalogue, CataloguePlugin, Port, ScalePoint};
        let port = |sym: &str, name: &str, min: f32, max: f32, default: f32, integer: bool, toggled: bool, sp: &[(f32, &str)]| Port {
            symbol: sym.into(),
            name: name.into(),
            min,
            max,
            default,
            integer,
            toggled,
            logarithmic: false,
            units: String::new(),
            scale_points: sp.iter().map(|(v, l)| ScalePoint { value: *v, label: (*l).into() }).collect(),
        };
        // A representative slice of the gx_amp.lv2 scale points (the labels
        // the web front end shows)
        let model_sp: Vec<(f32, &str)> = (0..=18)
            .map(|v| {
                let l = ["12ax7", "12AU7", "12AT7", "6DJ8", "6C16", "6V6", "12ax7 feedback", "12AU7 feedback",
                         "12AT7 feedback", "6DJ8 feedback", "pre 12ax7/ master 6V6", "pre 12AU7/ master 6V6",
                         "pre 12AT7/ master 6V6", "pre 6DJ8/ master 6V6", "pre 12ax7/ push-pull 6V6",
                         "pre 12AU7/ push-pull 6V6", "pre 12AT7/ push pull 6V6", "pre 6DJ8/ push-pull 6V6", "--"][v];
                (v as f32, l)
            })
            .collect();
        let t_model_sp: Vec<(f32, &str)> = (0..=26)
            .map(|v| {
                let l = ["default", "Bassman Style", "Twin Reverb Style", "Princeton Style", "JCM-800 Style",
                         "JCM-2000 Style", "M-Lead Style", "M2199 Style", "AC-30 Style", "Mesa Boogie Style",
                         "SOL 100 Style", "JTM-45 Style", "AC-15 Style", "Peavey Style", "Ibanez Style",
                         "Roland Style", "Ampeg Style", "Rev.Rocket Style", "MIG 100 H Style",
                         "Triple Giant Style", "Trio Preamp Style", "Hughes&Kettner Style",
                         "Fender Junior Style", "Fender Style", "Fender Deville Style", "Gibsen Style", "Off"][v];
                (v as f32, l)
            })
            .collect();
        let c_model_sp: Vec<(f32, &str)> = (0..=18)
            .map(|v| {
                let l = ["4x12", "2x12", "1x12", "4x10", "2x10", "HighGain Style", "Twin Style", "Bassman Style",
                         "Marshall Style", "AC30 Style", "Princeton Style", "A2 Style", "1x15", "Mesa Style",
                         "Briliant", "Vitalize", "Charisma", "1x8", "Off"][v];
                (v as f32, l)
            })
            .collect();
        Catalogue {
            version: crate::lv2::catalogue::CACHE_VERSION,
            plugins: vec![CataloguePlugin {
                uri: uri.into(),
                name: "GxAmplifier-X".into(),
                author: "Guitarix".into(),
                class: "Amp".into(),
                category: "Amp".into(),
                audio_in: 1,
                audio_out: 1,
                midi_in: 0,
                midi_out: 0,
                thumbnail: String::new(),
                ports: vec![
                    port("MasterGain", "MasterGain", -20.0, 20.0, 0.0, false, false, &[]),
                    port("PreGain", "PreGain", -20.0, 20.0, 0.0, false, false, &[]),
                    port("Distortion", "Distortion", 1.0, 100.0, 20.0, false, false, &[]),
                    port("Drive", "Drive", 0.01, 1.0, 0.25, false, false, &[]),
                    port("Middle", "Middle", 0.0, 1.0, 0.5, false, false, &[]),
                    port("Bass", "Bass", 0.0, 1.0, 0.5, false, false, &[]),
                    port("Treble", "Treble", 0.0, 1.0, 0.5, false, false, &[]),
                    port("Cabinet", "Cabinet", 1.0, 20.0, 10.0, false, false, &[]),
                    port("Presence", "Presence", 0.0, 10.0, 5.0, false, false, &[]),
                    port("model", "Model", 0.0, 18.0, 0.0, true, false, &model_sp),
                    port("t_model", "Tonestack Model", 0.0, 26.0, 1.0, true, false, &t_model_sp),
                    port("c_model", "Cab Model", 0.0, 18.0, 0.0, true, false, &c_model_sp),
                    port("BYPASS", "BYPASS", 0.0, 1.0, 1.0, false, true, &[]),
                    port("HIGHGAIN", "HIGHGAIN", 0.0, 1.0, 0.0, false, true, &[]),
                ],
            }],
        }
    }

    fn amp_overlay(name: &str) -> (EditorOverlay, PathBuf, String) {
        let (dir, host, uri) = amp_fixture(name);
        let mut state = EditorState::load(&dir, &host);
        state.catalogue.set_ready(amp_catalogue(&uri));
        let mut ov = EditorOverlay::new(RectF::new(0.0, 0.0, 1280.0, 640.0), state);
        ov.open();
        // `open()` calls `catalogue.ensure_loaded(false)`, which replaces a
        // Ready catalogue with the on-disk cache when there is one; put the
        // fixture back so the test does not depend on the machine's cache
        ov.state.catalogue.set_ready(amp_catalogue(&uri));
        ov.screen = Screen::Controls { board: "AMP-X".into(), plugin: 0 };
        ov.state.open_controls("AMP-X", 0);
        settle(&mut ov);
        (ov, dir, host)
    }

    #[test]
    fn controls_screen_lists_every_port_and_scrolls_to_the_last() {
        let (mut ov, dir, _host) = amp_overlay("controls-scroll");
        let theme = Theme::new(1280, 640);
        let (list, rows) = ov.control_rows(&theme, "AMP-X", 0);
        // Local editor order: BYPASS first, then the rest; nothing dropped
        let names: Vec<&str> = rows.iter().map(|r| r.port.symbol.as_str()).collect();
        assert_eq!(rows.len(), 14, "{names:?}");
        for want in [
            "BYPASS", "MasterGain", "PreGain", "Distortion", "Drive", "Middle", "Bass", "Treble",
            "Cabinet", "Presence", "model", "t_model", "c_model", "HIGHGAIN",
        ] {
            assert!(names.contains(&want), "missing {want} in {names:?}");
        }
        assert_eq!(names[0], "BYPASS");
        // At scroll 0 the last rows are below the visible list (that is what
        // made them look "missing"), and max_scroll brings the last one in.
        let last = rows.last().unwrap();
        assert!(last.row.bottom() > list.bottom(), "AMP-X's last row is off-screen at scroll 0");
        let max = ov.max_scroll(&theme);
        assert!(max > 0.0, "the Controls screen must scroll (max {max})");
        // The maximum must not shrink as the list scrolls: drag in small
        // steps (as a finger does) all the way down and the last row
        // (HIGHGAIN) must end up fully inside the list (the first version
        // computed the content height from the scrolled row rects and
        // stopped around half way, hiding Tonestack Model / Cab Model /
        // HIGHGAIN)
        let start = list.bottom() - theme.px(4.0);
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: 30.0, y: start });
        let mut y = start;
        for _ in 0..30 {
            y -= 20.0;
            ov.on_pointer(PointerEvent { kind: MouseEventType::Move, x: 30.0, y });
        }
        ov.on_pointer(PointerEvent { kind: MouseEventType::Up, x: 30.0, y });
        assert_eq!(ov.scroll, max, "a long drag reaches the full max scroll");
        let (list, rows) = ov.control_rows(&theme, "AMP-X", 0);
        let last = rows.last().unwrap();
        assert_eq!(last.port.symbol, "HIGHGAIN");
        assert!(last.row.y >= list.y && last.row.bottom() <= list.bottom() + 1.0,
            "at max scroll the last row is inside the list: {:?} vs {:?}", last.row, list);
        // the whole bottom group is visible there (Treble is the top row and
        // is clipped a little at the list's top edge, the rest is whole)
        for sym in ["Treble", "Cabinet", "Presence", "model", "t_model", "c_model", "HIGHGAIN"] {
            let r = rows.iter().find(|r| r.port.symbol == sym).unwrap();
            assert!(r.row.bottom() > list.y && r.row.y < list.bottom(),
                "{sym} is visible at max scroll: {:?} vs {:?}", r.row, list);
            if sym != "Treble" {
                assert!(r.row.y >= list.y && r.row.bottom() <= list.bottom() + 1.0,
                    "{sym} is fully visible at max scroll: {:?} vs {:?}", r.row, list);
            }
        }
        // and the first row is now above the list
        assert!(rows[0].row.bottom() <= list.y, "scrolled past the first row");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn taps_on_offscreen_rows_and_the_footer_band_do_not_hit_invisible_controls() {
        let (mut ov, dir, _host) = amp_overlay("controls-hidden-tap");
        let theme = Theme::new(1280, 640);
        let (list, _) = ov.control_rows(&theme, "AMP-X", 0);
        // Press on the clipped strip between the last visible row and the
        // footer (where Treble/HIGHGAIN rows are laid out but painted away)
        let y = list.bottom() + theme.px(12.0);
        ov.on_pointer(PointerEvent { kind: MouseEventType::Down, x: 600.0, y });
        // No parameter may have changed (it used to start a Treble drag and
        // write a new value from qzn3t's persisted params)
        assert!(
            ov.state.board("AMP-X").unwrap().plugins[0].params.is_empty(),
            "invisible row was hit: {:?}",
            ov.state.board("AMP-X").unwrap().plugins[0].params
        );
        // The press on the empty strip starts a scroll drag instead: moving
        // it scrolls the list
        match &ov.drag {
            Some(Drag::Scroll { start_y, start_scroll }) => {
                let (sy, sc) = (*start_y, *start_scroll);
                assert_eq!((sy, sc), (y, 0.0));
            }
            _ => panic!("expected a scroll drag, got {:?}", ov.drag),
        }
        ov.on_pointer(PointerEvent { kind: MouseEventType::Move, x: 600.0, y: y - 60.0 });
        assert!(ov.scroll > 0.0, "dragging up scrolled the list (scroll={})", ov.scroll);
        ov.on_pointer(PointerEvent { kind: MouseEventType::Up, x: 600.0, y: y - 60.0 });
        assert!(ov.drag.is_none());
        ov.scroll = 0.0;

        // The footer AUDITION button toggles the edit bus (it had no hit
        // test at all, so the button did nothing).  Opening Controls already
        // auditions the board (`open_controls`): the first tap turns it off,
        // the second on again.
        let aud = ov.controls_audition_button(&theme);
        assert_eq!(ov.state.edit_bus.as_deref(), Some("AMP-X"));
        tap(&mut ov, aud.center_x(), aud.center_y());
        settle(&mut ov);
        assert_eq!(ov.state.edit_bus, None);
        tap(&mut ov, aud.center_x(), aud.center_y());
        settle(&mut ov);
        assert_eq!(ov.state.edit_bus.as_deref(), Some("AMP-X"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggles_flip_and_named_enums_offer_a_pick_list() {
        let (mut ov, dir, _host) = amp_overlay("controls-enum");
        let theme = Theme::new(1280, 640);
        // Scroll to the bottom so the enum rows (model/t_model/c_model) and
        // HIGHGAIN are on screen
        ov.scroll = ov.max_scroll(&theme);
        let (_, rows) = ov.control_rows(&theme, "AMP-X", 0);
        let find = |sym: &str| rows.iter().position(|r| r.port.symbol == sym).unwrap();

        // HIGHGAIN is a toggle: tapping it flips 0 -> 1
        let hg = &rows[find("HIGHGAIN")];
        assert!(hg.port.toggled);
        tap(&mut ov, hg.row.x + theme.px(30.0), hg.row.center_y());
        assert_eq!(ov.state.board("AMP-X").unwrap().plugins[0].params.get("HIGHGAIN"), Some(&1.0));
        tap(&mut ov, hg.row.x + theme.px(30.0), hg.row.center_y());
        assert_eq!(ov.state.board("AMP-X").unwrap().plugins[0].params.get("HIGHGAIN"), Some(&0.0));

        // The names are the lv2:name the web front end shows
        let port = |sym: &str| rows[find(sym)].port.clone();
        assert_eq!(port("model").name, "Model");
        assert_eq!(port("t_model").name, "Tonestack Model");
        assert_eq!(port("c_model").name, "Cab Model");
        assert_eq!(port("HIGHGAIN").name, "HIGHGAIN");
        assert_eq!(port("Cabinet").name, "Cabinet");
        assert_eq!(port("Presence").name, "Presence");

        // Model is an enumeration 0..18 with named options: the row shows
        // the option label ("12ax7") and a tap opens the pick list, not a
        // numeric stepper
        let m = &rows[find("model")];
        assert!(m.port.is_enum());
        assert_eq!(m.port.option_label(0.0), Some("12ax7"));
        assert_eq!(m.port.option_label(18.0), Some("--"));
        let scroll_before = ov.scroll;
        tap(&mut ov, m.lane.center_x(), m.lane.center_y());
        assert!(
            matches!(&ov.screen, Screen::PickOption { board, plugin, port } if board == "AMP-X" && *plugin == 0 && port == "model"),
            "{:?}", ov.screen
        );
        // The pick list shows the named options in value order; tapping
        // "12AU7" (value 1) selects it and returns to Controls at the same
        // scroll position
        let list = ov.pick_list(&theme);
        let row_h = theme.px(ROW_H);
        let sp = ov.port_of("AMP-X", 0, "model").unwrap();
        assert_eq!(sp.scale_points.len(), 19);
        let idx = sp.scale_points.iter().position(|s| s.label == "12AU7").unwrap();
        assert_eq!(sp.scale_points[idx].value, 1.0);
        let row_y = list.y + idx as f32 * row_h;
        tap(&mut ov, list.x + 40.0, row_y + (row_h - theme.px(6.0)) / 2.0);
        assert_eq!(ov.screen, Screen::Controls { board: "AMP-X".into(), plugin: 0 });
        assert_eq!(ov.scroll, scroll_before, "returns to the same scroll position");
        assert_eq!(ov.state.board("AMP-X").unwrap().plugins[0].params.get("model"), Some(&1.0));

        // Tonestack Model: the label of value 1 is "Bassman Style" and the
        // list has 27 named entries; selecting "Off" (26) sets 26
        let t = &rows[find("t_model")];
        assert!(t.port.is_enum());
        assert_eq!(t.port.option_label(1.0), Some("Bassman Style"));
        tap(&mut ov, t.lane.center_x(), t.lane.center_y());
        assert!(matches!(&ov.screen, Screen::PickOption { port, .. } if port == "t_model"), "{:?}", ov.screen);
        // "Off" is the last option (y beyond the visible list): scroll the
        // picker to the bottom (27 rows at 70 px = 1890 px) and tap it
        let max = ov.max_scroll(&theme);
        assert!(max > 0.0, "27 options need scrolling (max {max})");
        ov.scroll = max;
        let list = ov.pick_list(&theme);
        let sp = ov.port_of("AMP-X", 0, "t_model").unwrap();
        let idx = sp.scale_points.iter().position(|s| s.label == "Off").unwrap();
        assert_eq!(idx, 26);
        let row_y = list.y - ov.scroll + idx as f32 * row_h;
        assert!(row_y >= list.y && row_y + row_h <= list.bottom() + 1.0, "{row_y} {list:?}");
        tap(&mut ov, list.x + 40.0, row_y + (row_h - theme.px(6.0)) / 2.0);
        assert_eq!(ov.state.board("AMP-X").unwrap().plugins[0].params.get("t_model"), Some(&26.0));
        assert_eq!(ov.screen, Screen::Controls { board: "AMP-X".into(), plugin: 0 });

        // BACK from the pick list returns to Controls without changing the
        // value; the Cab Model picker lists the cabinet names ("4x12", …)
        let c = &rows[find("c_model")];
        assert!(c.port.is_enum());
        assert_eq!(c.port.option_label(5.0), Some("HighGain Style"));
        tap(&mut ov, c.lane.center_x(), c.lane.center_y());
        assert!(matches!(&ov.screen, Screen::PickOption { port, .. } if port == "c_model"), "{:?}", ov.screen);
        let (_, back, ..) = ov.top_bar(&theme);
        tap(&mut ov, back.center_x(), back.center_y());
        assert_eq!(ov.screen, Screen::Controls { board: "AMP-X".into(), plugin: 0 });
        assert_eq!(ov.state.board("AMP-X").unwrap().plugins[0].params.get("c_model"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
