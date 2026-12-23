//! Pointer input: events in pixel space, with capture so the widget that
//! received a press gets the subsequent moves and the release even when
//! the finger leaves its rectangle.
//!
//! On a touch screen SDL delivers finger events which `simple` converts
//! to `Down` / `Move` / `Up` mouse events; there is no hover, so a widget
//! only sees `Move` while a finger is down.

use simple::Event;
use simple::event::MouseEventType;

/// A pointer event in physical (screen) pixels
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerEvent {
    pub kind: MouseEventType,
    pub x: f32,
    pub y: f32,
}

impl PointerEvent {
    /// Convert a `simple::Event`, if it is a mouse/touch event
    pub fn from_event(e: &Event) -> Option<Self> {
        match *e {
            Event::Mouse {
                event_type,
                mouse_x,
                mouse_y,
                ..
            } => Some(Self {
                kind: event_type,
                x: mouse_x as f32,
                y: mouse_y as f32,
            }),
            _ => None,
        }
    }
}

/// Dispatch pointer events to widgets in paint order (last painted is
/// topmost).
///
/// On `Down` the topmost widget whose rectangle contains the point is
/// captured and receives the event; it keeps receiving `Move` and `Up`
/// (including a final `Up` outside its rectangle) until the finger is
/// lifted.  If no widget contains the point the event is dropped.
pub struct PointerRouter {
    captured: Option<usize>,
}

impl Default for PointerRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl PointerRouter {
    pub fn new() -> Self {
        Self { captured: None }
    }

    /// Index of the widget currently receiving captured input
    #[allow(dead_code)]
    pub fn captured(&self) -> Option<usize> {
        self.captured
    }

    /// Release any capture (e.g. when a widget is removed)
    #[allow(dead_code)]
    pub fn release(&mut self) {
        self.captured = None;
    }

    /// Route `event` to `widgets`.  `rect_of` returns the current bounds
    /// of widget `i`; `send` delivers an event to widget `i`.
    pub fn route<W>(
        &mut self,
        event: PointerEvent,
        widgets: &mut [W],
        rect_of: impl Fn(&W) -> crate::rect::RectF,
        mut send: impl FnMut(&mut W, PointerEvent),
    ) {
        match event.kind {
            MouseEventType::Down => {
                // Topmost match wins (iterate in reverse paint order)
                let hit = widgets
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, w)| rect_of(w).contains(event.x, event.y))
                    .map(|(i, _)| i);
                self.captured = hit;
                if let Some(i) = hit {
                    send(&mut widgets[i], event);
                }
            }
            MouseEventType::Move | MouseEventType::Up => {
                if let Some(i) = self.captured {
                    if let Some(w) = widgets.get_mut(i) {
                        send(w, event);
                    } else {
                        self.captured = None;
                    }
                }
                if event.kind == MouseEventType::Up {
                    self.captured = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rect::RectF;

    struct Dummy {
        r: RectF,
        got: Vec<(MouseEventType, f32, f32)>,
    }

    fn ev(kind: MouseEventType, x: f32, y: f32) -> PointerEvent {
        PointerEvent { kind, x, y }
    }

    #[test]
    fn captures_press_and_release_outside() {
        let mut ws = vec![
            Dummy {
                r: RectF::new(0.0, 0.0, 100.0, 100.0),
                got: vec![],
            },
            Dummy {
                r: RectF::new(50.0, 50.0, 100.0, 100.0),
                got: vec![],
            },
        ];
        let mut router = PointerRouter::new();
        // Press in the overlap: the later (topmost) widget wins
        router.route(
            ev(MouseEventType::Down, 60.0, 60.0),
            &mut ws,
            |w| w.r,
            |w, e| w.got.push((e.kind, e.x, e.y)),
        );
        assert_eq!(router.captured(), Some(1));
        assert_eq!(ws[0].got.len(), 0);
        assert_eq!(ws[1].got.len(), 1);
        // Move and release outside the widget still reach it
        router.route(
            ev(MouseEventType::Move, 10.0, 10.0),
            &mut ws,
            |w| w.r,
            |w, e| w.got.push((e.kind, e.x, e.y)),
        );
        router.route(
            ev(MouseEventType::Up, 10.0, 10.0),
            &mut ws,
            |w| w.r,
            |w, e| w.got.push((e.kind, e.x, e.y)),
        );
        assert_eq!(ws[0].got.len(), 0);
        assert_eq!(ws[1].got.len(), 3);
        assert_eq!(router.captured(), None);
        // A move with no capture goes nowhere
        router.route(
            ev(MouseEventType::Move, 60.0, 60.0),
            &mut ws,
            |w| w.r,
            |w, e| w.got.push((e.kind, e.x, e.y)),
        );
        assert_eq!(ws[1].got.len(), 3);
    }

    #[test]
    fn down_outside_captures_nothing() {
        let mut ws = vec![Dummy {
            r: RectF::new(0.0, 0.0, 10.0, 10.0),
            got: vec![],
        }];
        let mut router = PointerRouter::new();
        router.route(
            ev(MouseEventType::Down, 20.0, 20.0),
            &mut ws,
            |w| w.r,
            |w, e| w.got.push((e.kind, e.x, e.y)),
        );
        assert_eq!(router.captured(), None);
        assert!(ws[0].got.is_empty());
    }
}
