//! The uniform `Widget` interface and the `Scene` that owns, routes
//! input to, and paints the widgets of one screen.
//!
//! A scene is a base layer of widgets plus optional *overlays* on top
//! (e.g. the full-screen tuner).  When an overlay is visible, only its
//! widgets receive pointer input, so the screen behind it cannot be
//! touched by accident.

use crate::input::{PointerEvent, PointerRouter};
use crate::rect::{Canvas, RectF};

/// A drawable, interactive control on a screen.
///
/// A widget owns its rectangle (in physical pixels) and its state.  The
/// scene supplies pointer events and a canvas; `paint` draws the current
/// state and `update` polls background work once per frame.
pub trait Widget {
    /// Current bounds in physical pixels (fixed for the widget's life)
    fn bounds(&self) -> RectF;

    /// Whether the widget should be painted and accept input (default
    /// true).  An overlay layer only shows when all of its widgets are
    /// visible.
    fn is_visible(&self) -> bool {
        true
    }

    /// Call every frame before painting.  Poll background channels,
    /// advance animations, etc.  Return `true` if anything changed.
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        false
    }

    /// Draw the widget
    fn paint(&mut self, canvas: &mut Canvas);

    /// Handle a pointer event.  Events arrive while the pointer is
    /// captured to this widget, so `event.x`/`event.y` may be outside
    /// its bounds.
    fn on_pointer(&mut self, event: PointerEvent);
}

/// One overlay layer of a `Scene`
struct Layer {
    widgets: Vec<Box<dyn Widget>>,
    /// Pass-through layers are painted above everything but only claim
    /// pointer presses inside one of their widgets; events elsewhere fall
    /// through to the layers below (the always-on-top RESTART button)
    pass_through: bool,
}

/// The widgets of one screen, in paint order (last is topmost).
pub struct Scene {
    base: Vec<Box<dyn Widget>>,
    overlays: Vec<Layer>,
    router: PointerRouter,
    /// The overlay layer that took the press of the current gesture
    gesture_layer: Option<usize>,
}

impl Scene {
    pub fn new(widgets: Vec<Box<dyn Widget>>) -> Self {
        Self {
            base: widgets,
            overlays: Vec::new(),
            router: PointerRouter::new(),
            gesture_layer: None,
        }
    }

    /// Add an overlay layer (painted above the base layer; receives all
    /// input while visible)
    pub fn add_overlay(&mut self, widgets: Vec<Box<dyn Widget>>) {
        self.overlays.push(Layer {
            widgets,
            pass_through: false,
        });
    }

    /// Add a pass-through layer: it is painted above every other layer
    /// (widgets that are visible are drawn on top of the screen), but a
    /// pointer press only goes to it when it lands inside a widget of the
    /// layer; otherwise the press goes to the topmost layer below that
    /// claims it.  Used for the always-visible RESTART button so overlays
    /// keep working everywhere else.
    pub fn add_pass_through_layer(&mut self, widgets: Vec<Box<dyn Widget>>) {
        self.overlays.push(Layer {
            widgets,
            pass_through: true,
        });
    }

    fn layer_visible(layer: &Layer) -> bool {
        layer.widgets.iter().any(|w| w.is_visible())
    }

    /// Index of the widget currently receiving captured input (tests)
    #[allow(dead_code)]
    pub fn captured(&self) -> Option<usize> {
        self.router.captured()
    }

    /// Number of widgets in the base layer (tests)
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.base.len()
    }

    /// Whether any overlay is currently visible
    #[allow(dead_code)]
    pub fn overlay_visible(&self) -> bool {
        self.overlays.iter().any(|o| Self::layer_visible(o))
    }

    /// Deliver a pointer event to the topmost layer that wants it.
    ///
    /// Layers are stacked bottom to top (base, then the overlays in the
    /// order they were added; a pass-through layer sits above everything).
    /// Ordinary overlay layers claim every event while visible; a
    /// pass-through layer only claims a press that lands on one of its
    /// visible widgets.  The layer that takes a press keeps the rest of the
    /// gesture (moves and the release), even when the finger leaves it.
    pub fn pointer(&mut self, event: PointerEvent) {
        let is_press = event.kind == simple::event::MouseEventType::Down;
        // A gesture in progress belongs to the layer that took the press
        if let Some(i) = self.gesture_layer {
            let layer = &mut self.overlays[i];
            self.router.route(
                event,
                &mut layer.widgets,
                |w| w.bounds(),
                |w, e| w.on_pointer(e),
            );
            if !is_press && event.kind == simple::event::MouseEventType::Up {
                self.gesture_layer = None;
            }
            return;
        }
        let mut candidates: Vec<usize> = (0..self.overlays.len()).rev().collect();
        for i in candidates.drain(..) {
            let layer = &self.overlays[i];
            if !Self::layer_visible(layer) {
                continue;
            }
            if layer.pass_through {
                let hit = is_press
                    && layer
                        .widgets
                        .iter()
                        .any(|w| w.is_visible() && w.bounds().contains(event.x, event.y));
                if !hit {
                    continue;
                }
            }
            let layer = &mut self.overlays[i];
            self.router.route(
                event,
                &mut layer.widgets,
                |w| w.bounds(),
                |w, e| w.on_pointer(e),
            );
            if is_press {
                self.gesture_layer = Some(i);
            }
            return;
        }
        self.router.route(
            event,
            &mut self.base,
            |w| w.bounds(),
            |w, e| w.on_pointer(e),
        );
    }

    /// Poll every widget (base and overlays); returns true if any
    /// reported a change.
    pub fn update(&mut self, canvas: &mut Canvas) -> bool {
        let mut changed = false;
        for w in self.base.iter_mut() {
            changed |= w.update(canvas);
        }
        for overlay in self.overlays.iter_mut() {
            for w in overlay.widgets.iter_mut() {
                changed |= w.update(canvas);
            }
        }
        changed
    }

    pub fn paint(&mut self, canvas: &mut Canvas) {
        for w in self.base.iter_mut() {
            if w.is_visible() {
                w.paint(canvas);
            }
        }
        for overlay in self.overlays.iter_mut() {
            if Self::layer_visible(overlay) {
                for w in overlay.widgets.iter_mut() {
                    if w.is_visible() {
                        w.paint(canvas);
                    }
                }
            }
        }
    }

    /// Deliver a press + release at a point (tests)
    #[allow(dead_code)]
    pub fn tap(&mut self, x: f32, y: f32) {
        use simple::event::MouseEventType;
        self.pointer(PointerEvent {
            kind: MouseEventType::Down,
            x,
            y,
        });
        self.pointer(PointerEvent {
            kind: MouseEventType::Up,
            x,
            y,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use simple::event::MouseEventType;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Btn {
        r: RectF,
        clicks: Rc<RefCell<usize>>,
        visible: Rc<RefCell<bool>>,
    }

    impl Widget for Btn {
        fn bounds(&self) -> RectF {
            self.r
        }
        fn is_visible(&self) -> bool {
            *self.visible.borrow()
        }
        fn on_pointer(&mut self, e: PointerEvent) {
            match e.kind {
                MouseEventType::Down => {}
                MouseEventType::Up => {
                    if self.r.contains(e.x, e.y) {
                        *self.clicks.borrow_mut() += 1;
                    }
                }
                MouseEventType::Move => {}
            }
        }
        fn paint(&mut self, _canvas: &mut Canvas) {}
    }

    type BtnParts = (Box<dyn Widget>, Rc<RefCell<usize>>, Rc<RefCell<bool>>);
    fn btn(r: RectF, visible: bool) -> BtnParts {
        let clicks = Rc::new(RefCell::new(0));
        let vis = Rc::new(RefCell::new(visible));
        (
            Box::new(Btn {
                r,
                clicks: clicks.clone(),
                visible: vis.clone(),
            }),
            clicks,
            vis,
        )
    }

    #[test]
    fn scene_routes_to_topmost_and_captures() {
        let (a, ca, _) = btn(RectF::new(0.0, 0.0, 100.0, 100.0), true);
        let (b, cb, _) = btn(RectF::new(50.0, 50.0, 100.0, 100.0), true);
        let mut scene = Scene::new(vec![a, b]);
        // Overlap goes to the topmost (last) widget
        scene.tap(60.0, 60.0);
        assert_eq!(*ca.borrow(), 0);
        assert_eq!(*cb.borrow(), 1);
        // Press in a, drag out: release outside does not click, and the
        // drag does not leak to b
        scene.pointer(PointerEvent {
            kind: MouseEventType::Down,
            x: 10.0,
            y: 10.0,
        });
        assert_eq!(scene.captured(), Some(0));
        scene.pointer(PointerEvent {
            kind: MouseEventType::Move,
            x: 300.0,
            y: 300.0,
        });
        scene.pointer(PointerEvent {
            kind: MouseEventType::Up,
            x: 300.0,
            y: 300.0,
        });
        assert_eq!(*ca.borrow(), 0);
        assert_eq!(scene.captured(), None);
        assert_eq!(scene.len(), 2);
    }

    #[test]
    fn hidden_overlay_blocks_nothing_and_shown_overlay_blocks_base() {
        let (base, cb, _) = btn(RectF::new(0.0, 0.0, 200.0, 200.0), true);
        let (ov, co, ov_vis) = btn(RectF::new(0.0, 0.0, 200.0, 200.0), false);
        let mut scene = Scene::new(vec![base]);
        scene.add_overlay(vec![ov]);
        assert!(!scene.overlay_visible());
        scene.tap(100.0, 100.0);
        assert_eq!(*cb.borrow(), 1);
        assert_eq!(*co.borrow(), 0);
        // Show the overlay: it takes input and the base is blocked
        *ov_vis.borrow_mut() = true;
        assert!(scene.overlay_visible());
        scene.tap(100.0, 100.0);
        assert_eq!(*cb.borrow(), 1);
        assert_eq!(*co.borrow(), 1);
    }
}
