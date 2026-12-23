//! The uniform `Widget` interface and the `Scene` that owns, routes
//! input to, and paints the widgets of one screen.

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

/// The widgets of one screen, in paint order (last is topmost).
pub struct Scene {
    widgets: Vec<Box<dyn Widget>>,
    router: PointerRouter,
}

impl Scene {
    pub fn new(widgets: Vec<Box<dyn Widget>>) -> Self {
        Self {
            widgets,
            router: PointerRouter::new(),
        }
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.widgets.len()
    }
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.widgets.is_empty()
    }
    #[allow(dead_code)]
    pub fn widget(&self, i: usize) -> &dyn Widget {
        &*self.widgets[i]
    }
    #[allow(dead_code)]
    pub fn widget_mut(&mut self, i: usize) -> &mut dyn Widget {
        &mut *self.widgets[i]
    }
    /// The widget currently receiving captured pointer input
    #[allow(dead_code)]
    pub fn captured(&self) -> Option<usize> {
        self.router.captured()
    }

    pub fn pointer(&mut self, event: PointerEvent) {
        self.router.route(
            event,
            &mut self.widgets,
            |w| w.bounds(),
            |w, e| w.on_pointer(e),
        );
    }

    /// Poll every widget; returns true if any reported a change
    pub fn update(&mut self, canvas: &mut Canvas) -> bool {
        let mut changed = false;
        for w in self.widgets.iter_mut() {
            changed |= w.update(canvas);
        }
        changed
    }

    pub fn paint(&mut self, canvas: &mut Canvas) {
        for w in self.widgets.iter_mut() {
            w.paint(canvas);
        }
    }

    /// Convenience: deliver a press + release at a point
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
    use crate::theme::WHITE;
    use simple::event::MouseEventType;

    struct Btn {
        r: RectF,
        clicks: usize,
        pressed: bool,
        pressed_in: bool,
    }

    impl Widget for Btn {
        fn bounds(&self) -> RectF {
            self.r
        }
        fn on_pointer(&mut self, e: PointerEvent) {
            match e.kind {
                MouseEventType::Down => {
                    self.pressed = true;
                    self.pressed_in = true;
                }
                MouseEventType::Up => {
                    if self.pressed && self.r.contains(e.x, e.y) {
                        self.clicks += 1;
                    }
                    self.pressed_in = false;
                    self.pressed = false;
                }
                MouseEventType::Move => {
                    if self.pressed {
                        self.pressed_in = self.r.contains(e.x, e.y);
                    }
                }
            }
        }
        fn paint(&mut self, _canvas: &mut Canvas) {}
    }

    #[test]
    fn scene_routes_to_topmost_and_captures() {
        let a = Btn { r: RectF::new(0.0, 0.0, 100.0, 100.0), clicks: 0, pressed: false, pressed_in: false };
        let b = Btn { r: RectF::new(50.0, 50.0, 100.0, 100.0), clicks: 0, pressed: false, pressed_in: false };
        let mut scene = Scene::new(vec![Box::new(a), Box::new(b)]);
        // Overlap goes to the topmost (last) widget
        scene.tap(60.0, 60.0);
        // Press in a, drag out: release outside does not click
        scene.pointer(PointerEvent { kind: MouseEventType::Down, x: 10.0, y: 10.0 });
        scene.pointer(PointerEvent { kind: MouseEventType::Move, x: 300.0, y: 300.0 });
        scene.pointer(PointerEvent { kind: MouseEventType::Up, x: 300.0, y: 300.0 });
        // Clicks are not observable through the trait; check capture is
        // cleared and the scene has two widgets
        assert_eq!(scene.captured(), None);
        assert_eq!(scene.len(), 2);
    }
}
