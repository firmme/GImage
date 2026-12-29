use super::drop_files::navigation_ready;
use crate::{App, GestureRect, MainWindow};
use slint::winit_030::winit::{
    event::{DeviceId, MouseScrollDelta, Touch, TouchPhase, WindowEvent},
    keyboard::ModifiersState,
};
use slint::{ComponentHandle, LogicalPosition};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

type Point = (f32, f32);
fn sub(a: Point, b: Point) -> Point {
    (a.0 - b.0, a.1 - b.1)
}
fn len(a: Point) -> f32 {
    a.0.hypot(a.1)
}
fn midpoint(a: Point, b: Point) -> Point {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}
fn inside(p: Point, r: &GestureRect) -> bool {
    r.w > 0. && r.h > 0. && p.0 >= r.x && p.0 < r.x + r.w && p.1 >= r.y && p.1 < r.y + r.h
}
fn canvas_point(app: &App<'_>, p: Point) -> Point {
    (
        p.0 - app.get_preview_canvas_x(),
        p.1 - app.get_preview_canvas_y(),
    )
}
fn preview_ready(window: &MainWindow) -> bool {
    let app = window.global::<App>();
    app.get_page() == 1
        && !app.get_preview_video()
        && app.get_preview_w() > 0
        && navigation_ready(window)
}
fn in_canvas(app: &App<'_>, p: Point) -> bool {
    let c = canvas_point(app, p);
    (0. ..app.get_preview_canvas_w()).contains(&c.0)
        && (0. ..app.get_preview_canvas_h()).contains(&c.1)
        && !inside(p, &app.get_preview_close_rect())
        && !inside(p, &app.get_preview_filmstrip_rect())
}
fn can_pan(app: &App<'_>) -> bool {
    app.get_preview_effective_w() as f32 * app.get_preview_zoom() > app.get_preview_canvas_w() + 2.
        || app.get_preview_effective_h() as f32 * app.get_preview_zoom()
            > app.get_preview_canvas_h() + 2.
}
fn activity(app: &App<'_>) {
    app.set_preview_activity(app.get_preview_activity().wrapping_add(1));
}
fn flip(app: &App<'_>, dx: f32) {
    if dx > 0. && app.get_preview_pos() > 1 {
        app.invoke_prev_image();
    }
    if dx < 0. && app.get_preview_pos() < app.get_preview_total() {
        app.invoke_next_image();
    }
    activity(app);
}
#[derive(Clone, Copy)]
struct ScrollState {
    last: Instant,
    pan: bool,
    sum: Point,
    flipped: bool,
}
#[derive(Clone, Copy)]
struct Finger {
    at: Point,
}
struct TouchSequence {
    image: i32,
    start: Point,
    start_time: Instant,
    pan: bool,
    allow_flip: bool,
    moved: bool,
    multi: bool,
    velocity: Point,
    last_move: Instant,
}
#[derive(Default)]
pub(super) struct PreviewGestures {
    mods: ModifiersState,
    scroll: Option<ScrollState>,
    touches: HashMap<(DeviceId, u64), Finger>,
    passthrough: HashSet<(DeviceId, u64)>,
    sequence: Option<TouchSequence>,
    last_tap: Option<(Instant, Point, i32)>,
    pinch_owned: bool,
}
impl PreviewGestures {
    pub(super) fn handle(
        &mut self,
        window: &MainWindow,
        scale: f64,
        cursor: Option<Point>,
        event: &WindowEvent,
    ) -> bool {
        self.handle_at(window, scale, cursor, event, Instant::now())
    }
    fn handle_at(
        &mut self,
        window: &MainWindow,
        scale: f64,
        cursor: Option<Point>,
        event: &WindowEvent,
        now: Instant,
    ) -> bool {
        let app = window.global::<App>();
        match event {
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                return false;
            }
            WindowEvent::Focused(false) => {
                *self = Self::default();
                app.invoke_preview_stop_fling();
                return false;
            }
            WindowEvent::MouseInput { .. } => {
                self.scroll = None;
                app.invoke_preview_stop_fling();
                return false;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.scroll = None;
                app.invoke_preview_stop_fling();
                if let Some(s) = &mut self.sequence {
                    s.multi = true;
                    s.image = -2;
                }
                return false;
            }
            WindowEvent::Touch(t) => return self.touch(window, scale, t, now),
            _ => {}
        }
        if !preview_ready(window) {
            self.scroll = None;
            self.pinch_owned = false;
            return false;
        }
        let Some(p) = cursor else {
            return false;
        };
        let accepted = in_canvas(&app, p);
        let (x, y) = canvas_point(&app, p);
        match event {
            WindowEvent::PinchGesture { delta, phase, .. } => {
                if *phase == TouchPhase::Started {
                    self.pinch_owned = accepted;
                }
                if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                    let owned = self.pinch_owned;
                    self.pinch_owned = false;
                    return owned;
                }
                if !accepted && !self.pinch_owned {
                    return false;
                }
                if delta.is_finite() && *delta != 0. {
                    self.scroll = None;
                    app.invoke_preview_zoom_at(
                        app.get_preview_zoom() * delta.clamp(-1., 1.).exp() as f32,
                        x,
                        y,
                    );
                    activity(&app);
                }
                true
            }
            WindowEvent::DoubleTapGesture { .. } if accepted => {
                app.invoke_preview_toggle_fit();
                activity(&app);
                true
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let (d, surface) = match delta {
                    MouseScrollDelta::PixelDelta(d) => {
                        let d = d.to_logical::<f32>(scale);
                        ((d.x, d.y), true)
                    }
                    MouseScrollDelta::LineDelta(dx, dy) => (
                        (*dx * 60., *dy * 60.),
                        app.get_settings_preview_legacy_touchpad()
                            || self.mods.shift_key()
                            || *dx != 0.,
                    ),
                };
                if !d.0.is_finite() || !d.1.is_finite() {
                    return false;
                }
                // Ctrl+wheel is the native Windows compatibility route for pinch.
                if !surface || self.mods.control_key() {
                    if !accepted {
                        return false;
                    }
                    self.scroll = None;
                    if d.1 != 0. {
                        app.invoke_preview_zoom_at(
                            app.get_preview_zoom() * (d.1 / 400.).clamp(-1., 1.).exp(),
                            x,
                            y,
                        );
                        activity(&app);
                    }
                    return true;
                }
                let continuing = self.scroll.is_some_and(|s| {
                    now.saturating_duration_since(s.last) < Duration::from_millis(230)
                });
                if !accepted && !continuing {
                    return false;
                }
                if !continuing {
                    self.scroll = Some(ScrollState {
                        last: now,
                        pan: can_pan(&app),
                        sum: (0., 0.),
                        flipped: false,
                    });
                }
                let s = self.scroll.as_mut().unwrap();
                s.last = now;
                if *phase == TouchPhase::Cancelled {
                    self.scroll = None;
                    return true;
                }
                app.invoke_preview_stop_fling();
                if s.pan {
                    app.invoke_preview_pan_by(d.0, d.1);
                } else if !s.flipped && app.get_preview_fit_mode() {
                    s.sum = (s.sum.0 + d.0, s.sum.1 + d.1);
                    if s.sum.0.abs() >= 80. && s.sum.0.abs() > s.sum.1.abs() * 1.5 {
                        flip(&app, s.sum.0);
                        s.flipped = true;
                    }
                }
                if d != (0., 0.) {
                    activity(&app);
                }
                true
            }
            _ => false,
        }
    }

    fn touch(&mut self, window: &MainWindow, scale: f64, touch: &Touch, now: Instant) -> bool {
        let app = window.global::<App>();
        let p = touch.location.to_logical::<f32>(scale);
        let p = (p.x, p.y);
        let id = (touch.device_id, touch.id);
        match touch.phase {
            TouchPhase::Started => {
                if self.sequence.is_none() {
                    if !self.passthrough.is_empty() || !preview_ready(window) || !in_canvas(&app, p)
                    {
                        self.passthrough.insert(id);
                        return false;
                    }
                    self.scroll = None;
                    app.invoke_preview_stop_fling();
                    self.sequence = Some(TouchSequence {
                        image: app.get_preview_id(),
                        start: p,
                        start_time: now,
                        pan: can_pan(&app),
                        allow_flip: app.get_preview_fit_mode(),
                        moved: false,
                        multi: false,
                        velocity: (0., 0.),
                        last_move: now,
                    });
                }
                if self.touches.contains_key(&id) {
                    return true;
                }
                self.touches.insert(id, Finger { at: p });
                if self.touches.len() > 1 {
                    let seq = self.sequence.as_mut().unwrap();
                    seq.multi = true;
                    seq.moved = true;
                    seq.velocity = (0., 0.);
                    self.last_tap = None;
                }
                activity(&app);
                true
            }
            TouchPhase::Moved => {
                let Some(prev) = self.touches.get(&id).copied() else {
                    return false;
                };
                let count = self.touches.len();
                let other = self
                    .touches
                    .iter()
                    .find(|(k, _)| **k != id)
                    .map(|(_, f)| f.at);
                self.touches.insert(id, Finger { at: p });
                let Some(seq) = self.sequence.as_mut() else {
                    return true;
                };
                if seq.image != app.get_preview_id() || !preview_ready(window) {
                    return true;
                }
                if count == 2 {
                    let q = other.unwrap();
                    let old_dist = len(sub(prev.at, q));
                    let new_dist = len(sub(p, q));
                    if old_dist > 4. && new_dist > 4. {
                        let a = canvas_point(&app, midpoint(prev.at, q));
                        let b = canvas_point(&app, midpoint(p, q));
                        let ratio = (new_dist / old_dist).clamp(0.25, 4.);
                        app.invoke_preview_zoom_gesture(
                            app.get_preview_zoom() * ratio,
                            a.0,
                            a.1,
                            b.0,
                            b.1,
                        );
                    }
                } else if count == 1 {
                    let d = sub(p, prev.at);
                    let total = sub(p, seq.start);
                    let first_move = !seq.moved && len(total) >= 6.;
                    seq.moved |= first_move;
                    if seq.moved && (seq.pan || seq.multi) {
                        let d = if first_move { total } else { d };
                        app.invoke_preview_pan_by(d.0, d.1);
                        let dt = now
                            .saturating_duration_since(seq.last_move)
                            .as_secs_f32()
                            .max(0.008);
                        seq.velocity = (
                            (d.0 * 0.016 / dt).clamp(-30., 30.),
                            (d.1 * 0.016 / dt).clamp(-30., 30.),
                        );
                        seq.last_move = now;
                    }
                }
                activity(&app);
                true
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.passthrough.remove(&id) || self.touches.remove(&id).is_none() {
                    return false;
                }
                if !self.touches.is_empty() {
                    return true;
                }
                let Some(seq) = self.sequence.take() else {
                    return true;
                };
                if touch.phase == TouchPhase::Cancelled
                    || seq.image != app.get_preview_id()
                    || !preview_ready(window)
                {
                    self.last_tap = None;
                    return true;
                }
                let d = sub(p, seq.start);
                if seq.moved
                    && !seq.multi
                    && !seq.pan
                    && seq.allow_flip
                    && d.0.abs() >= 80.
                    && d.0.abs() > d.1.abs() * 1.5
                {
                    flip(&app, d.0);
                    self.last_tap = None;
                } else if seq.moved {
                    if (seq.pan || seq.multi)
                        && now.saturating_duration_since(seq.last_move) < Duration::from_millis(90)
                    {
                        app.set_preview_fling_x(seq.velocity.0);
                        app.set_preview_fling_y(seq.velocity.1);
                    }
                    self.last_tap = None;
                } else if !seq.multi && len(d) < 8. {
                    let elapsed = now.saturating_duration_since(seq.start_time);
                    if elapsed >= Duration::from_millis(500) {
                        self.last_tap = None;
                        use slint::platform::{PointerEventButton, WindowEvent as UiEvent};
                        let position = LogicalPosition::new(p.0, p.1);
                        window.window().dispatch_event(UiEvent::PointerPressed {
                            position,
                            button: PointerEventButton::Right,
                        });
                        window.window().dispatch_event(UiEvent::PointerReleased {
                            position,
                            button: PointerEventButton::Right,
                        });
                    } else {
                        if self.last_tap.is_some_and(|(t, q, img)| {
                            now.saturating_duration_since(t) <= Duration::from_millis(350)
                                && len(sub(p, q)) < 24.
                                && img == seq.image
                        }) {
                            app.invoke_preview_toggle_fit();
                            self.last_tap = None;
                        } else {
                            self.last_tap = Some((now, p, seq.image));
                        }
                        app.set_preview_touch_tap_serial(
                            app.get_preview_touch_tap_serial().wrapping_add(1),
                        );
                    }
                }
                activity(&app);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> MainWindow {
        i_slint_backend_testing::init_no_event_loop();
        let w = MainWindow::new().unwrap();
        let a = w.global::<App>();
        a.set_page(1);
        a.set_preview_id(10);
        a.set_preview_w(800);
        a.set_preview_h(600);
        a.set_preview_canvas_x(200.);
        a.set_preview_canvas_y(40.);
        a.set_preview_canvas_w(800.);
        a.set_preview_canvas_h(600.);
        a.set_preview_pos(2);
        a.set_preview_total(4);
        w
    }
    fn scroll(dx: f64, dy: f64) -> WindowEvent {
        WindowEvent::MouseWheel {
            device_id: DeviceId::dummy(),
            delta: MouseScrollDelta::PixelDelta((dx, dy).into()),
            phase: TouchPhase::Moved,
        }
    }
    fn finger(id: u64, phase: TouchPhase, x: f64, y: f64) -> WindowEvent {
        WindowEvent::Touch(Touch {
            device_id: DeviceId::dummy(),
            id,
            phase,
            force: None,
            location: (x, y).into(),
        })
    }
    #[test]
    fn touchpad_pans_both_axes_without_zoom_or_page_flip() {
        let w = fixture();
        let a = w.global::<App>();
        a.invoke_preview_zoom_at(2., 400., 300.);
        let mut g = PreviewGestures::default();
        let now = Instant::now();
        assert!(g.handle_at(&w, 2., Some((600., 340.)), &scroll(-80., -40.), now));
        assert_eq!((a.get_preview_pan_x(), a.get_preview_pan_y()), (-40., -20.));
        assert_eq!(a.get_preview_zoom(), 2.);
        assert_eq!(a.get_preview_pos(), 2);
        g.handle_at(&w, 2., Some((600., 340.)), &scroll(100000., -100000.), now);
        assert_eq!(
            (a.get_preview_pan_x(), a.get_preview_pan_y()),
            (400., -300.)
        );
        a.invoke_preview_fit_image();
        assert_eq!((a.get_preview_pan_x(), a.get_preview_pan_y()), (0., 0.));
    }
    #[test]
    fn fit_swipe_flips_once_and_never_uses_vertical_scroll() {
        let w = fixture();
        let a = w.global::<App>();
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let out = count.clone();
        a.on_next_image(move || out.set(out.get() + 1));
        let mut g = PreviewGestures::default();
        let now = Instant::now();
        for d in [(-30., 0.), (-60., 0.), (-150., 0.)] {
            g.handle_at(&w, 1., Some((600., 340.)), &scroll(d.0, d.1), now);
        }
        assert_eq!(count.get(), 1);
        g.handle_at(
            &w,
            1.,
            Some((600., 340.)),
            &scroll(0., -500.),
            now + Duration::from_secs(1),
        );
        assert_eq!(count.get(), 1);
        g.handle_at(
            &w,
            1.,
            Some((600., 340.)),
            &scroll(-100., 0.),
            now + Duration::from_secs(2),
        );
        assert_eq!(count.get(), 2);
    }
    #[test]
    fn mouse_wheel_zooms_touch_pinch_tracks_centroid_and_cancel() {
        let w = fixture();
        let a = w.global::<App>();
        let mut g = PreviewGestures::default();
        let now = Instant::now();
        let before = a.get_preview_zoom();
        let wheel = WindowEvent::MouseWheel {
            device_id: DeviceId::dummy(),
            delta: MouseScrollDelta::LineDelta(0., 1.),
            phase: TouchPhase::Moved,
        };
        assert!(g.handle_at(&w, 1., Some((600., 340.)), &wheel, now));
        assert!(a.get_preview_zoom() > before);
        a.invoke_preview_zoom_at(1.6, 400., 300.);
        for (id, phase, x, y) in [
            (1, TouchPhase::Started, 500., 340.),
            (2, TouchPhase::Started, 700., 340.),
            (1, TouchPhase::Moved, 450., 340.),
            (2, TouchPhase::Moved, 770., 340.),
        ] {
            assert!(g.handle_at(&w, 1., None, &finger(id, phase, x, y), now));
        }
        assert!((a.get_preview_zoom() - 2.56).abs() < 0.01);
        assert!((a.get_preview_pan_x() - 10.).abs() < 0.1);
        assert!(g.handle_at(&w, 1., None, &finger(1, TouchPhase::Ended, 450., 340.), now));
        let pan = a.get_preview_pan_x();
        assert!(g.handle_at(
            &w,
            1.,
            None,
            &finger(2, TouchPhase::Moved, 790., 340.),
            now + Duration::from_millis(20)
        ));
        assert!((a.get_preview_pan_x() - pan - 20.).abs() < 0.1);
        assert!(g.handle_at(
            &w,
            1.,
            None,
            &finger(2, TouchPhase::Cancelled, 790., 340.),
            now
        ));
        assert!(g.touches.is_empty());
        assert_eq!(a.get_preview_fling_x(), 0.);
    }
    #[test]
    fn gesture_does_not_capture_controls_video_or_sidebar() {
        let w = fixture();
        let a = w.global::<App>();
        let now = Instant::now();
        let mut g = PreviewGestures::default();
        assert!(!g.handle_at(&w, 1., Some((100., 340.)), &scroll(0., 50.), now));
        a.set_preview_filmstrip_rect(GestureRect {
            x: 450.,
            y: 550.,
            w: 300.,
            h: 50.,
        });
        assert!(!g.handle_at(&w, 1., Some((500., 580.)), &scroll(0., 50.), now));
        assert!(!g.handle_at(
            &w,
            1.,
            None,
            &finger(1, TouchPhase::Started, 500., 580.),
            now
        ));
        assert!(!g.handle_at(
            &w,
            1.,
            None,
            &finger(2, TouchPhase::Started, 600., 340.),
            now
        ));
        a.set_preview_video(true);
        assert!(!g.handle_at(&w, 1., Some((600., 340.)), &scroll(0., 50.), now));
    }
}
