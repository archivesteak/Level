//! Controller scenarios: gestures moving the camera, momentum, animations, events.

use glam::DVec2;

use super::ms;
use crate::{
    AndroidFling, Camera, CameraConstraints, CameraController, ChangeReason, ControllerEvent as E, EaseOptions,
    EdgeInsets, FlyOptions, GestureConfig, GesturePhase, LngLat, LngLatBounds, MercatorPoint, PlatformGesture, Pointer,
    TouchEvent, TouchKind as K, Transition, Viewport,
};

const VIEWPORT: Viewport = Viewport::new(412.0, 915.0, 2.625);
const FRAME_MS: f64 = 1000.0 / 120.0;

fn controller(camera: Camera, config: GestureConfig) -> CameraController {
    CameraController::with_options(camera, VIEWPORT, CameraConstraints::default(), config)
}

fn portland() -> Camera {
    Camera::new(LngLat::new(-122.68, 45.52), 14.0)
}

fn touch(c: &mut CameraController, kind: K, t_ms: f64, action: u32, pointers: &[(u32, f64, f64)]) {
    let pointers: Vec<Pointer> = pointers.iter().map(|&(id, x, y)| Pointer::new(id, x, y)).collect();
    c.handle_touch(&TouchEvent::new(kind, ms(t_ms), action, &pointers));
}

/// Ticks at 120 Hz from `from_ms` until nothing moves (or 10 s); returns the last tick time.
fn settle(c: &mut CameraController, from_ms: f64) -> f64 {
    let mut t = from_ms;
    while c.tick(ms(t)) && t < from_ms + 10_000.0 {
        t += FRAME_MS;
    }
    t
}

fn ground(c: &CameraController, screen: DVec2) -> MercatorPoint {
    c.transform().screen_to_mercator(screen).expect("on the ground")
}

fn events(c: &mut CameraController) -> Vec<E> {
    c.drain_events().collect()
}

fn pair(center: DVec2, radius: f64, angle_deg: f64) -> [(u32, f64, f64); 2] {
    let (s, co) = angle_deg.to_radians().sin_cos();
    let d = DVec2::new(co, s) * radius;
    [(0, center.x - d.x, center.y - d.y), (1, center.x + d.x, center.y + d.y)]
}

#[test]
fn pinch_keeps_the_ground_point_under_the_fingers() {
    for (bearing, pitch) in [(0.0, 0.0), (30.0, 0.0), (-60.0, 45.0)] {
        let mut c = controller(portland().with_bearing(bearing).with_pitch(pitch), GestureConfig::android());
        let (c0, c1) = (DVec2::new(180.0, 520.0), DVec2::new(240.0, 430.0));
        let g = ground(&c, c0);
        touch(&mut c, K::Down, 0.0, 0, &pair(c0, 60.0, 10.0)[..1]);
        touch(&mut c, K::PointerDown, 5.0, 1, &pair(c0, 60.0, 10.0));
        let steps = 30;
        for i in 1..=steps {
            let f = f64::from(i) / f64::from(steps);
            let centroid = c0.lerp(c1, f);
            touch(&mut c, K::Move, 5.0 + f64::from(i) * 8.0, 0, &pair(centroid, 60.0 + 60.0 * f, 10.0 + 30.0 * f));
            // The span passes the 7 px zoom-start threshold on step 2; pan engages with it, taking the whole motion
            // since touch-down, so from then on the point stays exactly under the fingers.
            if i >= 2 {
                let s = c.transform().mercator_to_screen(g);
                assert!((s - centroid).length() < 1e-6, "b{bearing} p{pitch} step {i}: {s} vs {centroid}");
            }
        }
        assert!((c.camera().zoom - 15.0).abs() < 1e-9, "span doubled: {}", c.camera().zoom);
        let turned = crate::shortest_angle_delta(bearing, c.camera().bearing);
        assert!(turned < -10.0 && turned > -15.0, "fingers turned 30° clockwise, minus the threshold: {turned}");
    }
}

#[test]
fn zoom_limits_clamp_on_android() {
    let camera = Camera::new(LngLat::new(0.0, 0.0), 21.5);
    let mut c = controller(camera, GestureConfig::android());
    let p = DVec2::new(206.0, 457.0);
    touch(&mut c, K::Down, 0.0, 0, &pair(p, 50.0, 0.0)[..1]);
    touch(&mut c, K::PointerDown, 5.0, 1, &pair(p, 50.0, 0.0));
    let mut max_seen: f64 = 0.0;
    for i in 1..=20 {
        touch(&mut c, K::Move, 5.0 + f64::from(i) * 8.0, 0, &pair(p, 50.0 + f64::from(i) * 20.0, 0.0));
        max_seen = max_seen.max(c.camera().zoom);
    }
    assert_eq!(max_seen, 22.0);
    // Pinching back in responds at once: no dead zone accumulated past the limit.
    touch(&mut c, K::Move, 200.0, 0, &pair(p, 400.0, 0.0));
    assert!(c.camera().zoom < 22.0);
}

#[test]
fn zoom_limits_rubber_band_on_ios() {
    let camera = Camera::new(LngLat::new(0.0, 0.0), 15.8);
    let constraints = CameraConstraints { max_zoom: 16.0, ..CameraConstraints::default() };
    let mut c = CameraController::with_options(camera, VIEWPORT, constraints, GestureConfig::ios());
    let at = DVec2::new(100.0, 300.0);
    let g = ground(&c, at);
    let pinch = |phase, scale| PlatformGesture::Pinch { phase, location: at, scale, velocity: 0.0 };
    c.handle_platform_gesture(&pinch(GesturePhase::Began, 1.0), 0);
    c.handle_platform_gesture(&pinch(GesturePhase::Changed, 2.0), ms(10.0));
    c.handle_platform_gesture(&pinch(GesturePhase::Changed, 4.0), ms(20.0));
    let z = c.camera().zoom;
    // Raw 17.8 is 1.8 past the limit: shown as 16 + (1 − 1/(0.55·1.8 + 1)) ≈ 16.497.
    assert!((z - (16.0 + 1.0 - 1.0 / (0.55 * 1.8 + 1.0))).abs() < 1e-9, "{z}");
    assert!((c.transform().mercator_to_screen(g) - at).length() < 1e-6);
    c.handle_platform_gesture(&pinch(GesturePhase::Ended, 4.0), ms(30.0));
    assert!(c.is_animating(), "springs back");
    settle(&mut c, 40.0);
    assert_eq!(c.camera().zoom, 16.0);
    assert!(events(&mut c).ends_with(&[E::Idle]));
}

#[test]
fn double_tap_zooms_in_around_the_tap() {
    let mut c = controller(portland(), GestureConfig::android());
    let p = DVec2::new(300.0, 200.0);
    let g = ground(&c, p);
    for (t, kind) in [(0.0, K::Down), (50.0, K::Up), (150.0, K::Down), (200.0, K::Up)] {
        touch(&mut c, kind, t, 0, &[(0, p.x, p.y)]);
    }
    assert!(c.is_animating());
    let mut t = 210.0;
    while c.tick(ms(t)) {
        assert!((c.transform().mercator_to_screen(g) - p).length() < 1e-6, "the tapped point stays put");
        t += FRAME_MS;
    }
    assert_eq!(c.camera().zoom, 15.0);
    let e = events(&mut c);
    assert!(e.contains(&E::CameraChanged(ChangeReason::Gesture)) && e.ends_with(&[E::Idle]));
    assert_eq!(e.iter().filter(|e| matches!(e, E::TapUp { .. })).count(), 1);
    assert!(!e.iter().any(|e| matches!(e, E::Tap { .. })), "a double tap is not a click");
}

#[test]
fn two_finger_tap_zooms_out() {
    let mut c = controller(portland(), GestureConfig::android());
    let (a, b) = ((0, 150.0, 400.0), (1, 250.0, 400.0));
    touch(&mut c, K::Down, 0.0, 0, &[a]);
    touch(&mut c, K::PointerDown, 10.0, 1, &[a, b]);
    touch(&mut c, K::PointerUp, 80.0, 0, &[a, b]);
    touch(&mut c, K::Up, 90.0, 1, &[b]);
    settle(&mut c, 100.0);
    assert_eq!(c.camera().zoom, 13.0);
}

/// Pans at a constant 1500 dp/s and releases: the map glides the Android spline's distance, in a straight line.
#[test]
fn android_fling_distance() {
    let mut c = controller(portland(), GestureConfig::android());
    let mut t = 0.0;
    let mut y = 300.0;
    touch(&mut c, K::Down, t, 0, &[(0, 200.0, y)]);
    for _ in 0..20 {
        t += 8.0;
        y += 1500.0 * 0.008;
        touch(&mut c, K::Move, t, 0, &[(0, 200.0, y)]);
    }
    let finger = DVec2::new(200.0, y);
    let g = ground(&c, finger);
    touch(&mut c, K::Up, t + 4.0, 0, &[(0, 200.0, y)]);
    assert!(c.is_animating());
    let predicted = c.predicted_camera();
    let end = settle(&mut c, t + 4.0);
    let travelled = c.transform().mercator_to_screen(g) - finger;
    let expected = AndroidFling::new(DVec2::new(0.0, 1500.0), 2.625).distance();
    assert!((expected - 393.0).abs() < 393.0 * 0.01);
    assert!(travelled.x.abs() < 1e-6 && (travelled.y - expected).abs() < 1e-6, "{travelled} vs {expected}");
    assert!((end - t - 4.0 - 748.0).abs() < 10.0, "lasts about 748 ms: {}", end - t - 4.0);
    let now = c.camera();
    assert!(
        (predicted.center.lng - now.center.lng).abs() < 1e-9 && (predicted.center.lat - now.center.lat).abs() < 1e-9
    );
}

#[test]
fn a_new_touch_stops_momentum_at_once() {
    let mut c = controller(portland(), GestureConfig::android());
    touch(&mut c, K::Down, 0.0, 0, &[(0, 200.0, 300.0)]);
    for i in 1..=10 {
        touch(&mut c, K::Move, f64::from(i) * 8.0, 0, &[(0, 200.0, 300.0 + f64::from(i) * 20.0)]);
    }
    touch(&mut c, K::Up, 82.0, 0, &[(0, 200.0, 500.0)]);
    c.tick(ms(100.0));
    c.tick(ms(110.0));
    let before = *c.camera();
    touch(&mut c, K::Down, 115.0, 0, &[(0, 100.0, 100.0)]);
    assert!(!c.is_animating());
    assert!(!c.tick(ms(130.0)));
    assert_eq!(*c.camera(), before);
}

#[test]
fn ios_pan_decays_to_its_rest_point() {
    let mut c = controller(portland(), GestureConfig::ios());
    let at = DVec2::new(200.0, 400.0);
    let pan = |phase, translation: DVec2, velocity| PlatformGesture::Pan {
        phase,
        location: at + translation,
        translation,
        velocity,
    };
    c.handle_platform_gesture(&PlatformGesture::TouchDown { location: at }, 0);
    c.handle_platform_gesture(&pan(GesturePhase::Began, DVec2::new(0.0, 10.0), DVec2::ZERO), ms(10.0));
    c.handle_platform_gesture(&pan(GesturePhase::Changed, DVec2::new(0.0, 60.0), DVec2::ZERO), ms(30.0));
    let finger = at + DVec2::new(0.0, 60.0);
    let g = ground(&c, finger);
    c.handle_platform_gesture(&pan(GesturePhase::Ended, DVec2::new(0.0, 60.0), DVec2::new(0.0, 1000.0)), ms(40.0));
    settle(&mut c, 40.0);
    let travelled = c.transform().mercator_to_screen(g) - finger;
    // Rest point −v/k = 1000 / 2.002 ≈ 499.5 pt; the decay stops 0.25 pt short, below 0.5 pt/s.
    let rest = -1000.0 / (1000.0 * 0.998f64.ln());
    assert!((travelled.y - (rest - 0.5 / (-1000.0 * 0.998f64.ln()))).abs() < 1e-6, "{travelled}");
}

#[test]
fn rotation_snaps_to_north() {
    let mut c = controller(portland(), GestureConfig::android());
    let p = DVec2::new(206.0, 457.0);
    touch(&mut c, K::Down, 0.0, 0, &pair(p, 80.0, 0.0)[..1]);
    touch(&mut c, K::PointerDown, 5.0, 1, &pair(p, 80.0, 0.0));
    for i in 1..=20 {
        touch(&mut c, K::Move, 5.0 + f64::from(i) * 8.0, 0, &pair(p, 80.0, f64::from(i)));
    }
    let bearing = c.camera().bearing;
    assert!(bearing < -3.0 && bearing > -5.0, "{bearing}");
    touch(&mut c, K::PointerUp, 200.0, 0, &pair(p, 80.0, 20.0));
    touch(&mut c, K::Up, 210.0, 1, &pair(p, 80.0, 20.0)[1..]);
    assert!(c.is_animating());
    settle(&mut c, 220.0);
    assert_eq!(c.camera().bearing, 0.0);

    // Past the snap angle, the bearing stays.
    let mut c = controller(portland().with_bearing(40.0), GestureConfig::android());
    touch(&mut c, K::Down, 0.0, 0, &[(0, 10.0, 10.0)]);
    touch(&mut c, K::Up, 10.0, 0, &[(0, 10.0, 10.0)]);
    settle(&mut c, 20.0);
    assert_eq!(c.camera().bearing, 40.0);
}

#[test]
fn change_reasons_and_idle() {
    let mut c = controller(portland(), GestureConfig::android());
    c.jump_to(Camera::new(LngLat::new(2.35, 48.85), 12.0));
    assert_eq!(events(&mut c), [E::CameraChanged(ChangeReason::Api), E::Idle]);

    c.ease_to(Camera::new(LngLat::new(2.36, 48.86), 13.0), EaseOptions::default());
    assert!(events(&mut c).is_empty(), "the first frame shows the start camera");
    settle(&mut c, 0.0);
    assert_eq!(events(&mut c), [E::CameraChanged(ChangeReason::Animation), E::Idle]);
    assert_eq!(*c.camera(), Camera::new(LngLat::new(2.36, 48.86), 13.0));

    touch(&mut c, K::Down, 1000.0, 0, &[(0, 100.0, 100.0)]);
    touch(&mut c, K::Move, 1010.0, 0, &[(0, 100.0, 150.0)]);
    assert_eq!(events(&mut c), [E::CameraChanged(ChangeReason::Gesture)]);
    touch(&mut c, K::Up, 1100.0, 0, &[(0, 100.0, 150.0)]);
    assert!(!c.is_animating());
    assert_eq!(events(&mut c), [E::Idle]);

    // Nothing changed, nothing reported.
    c.jump_to(*c.camera());
    assert!(events(&mut c).is_empty());
}

#[test]
fn taps_are_confirmed_after_the_double_tap_timeout() {
    let mut c = controller(portland(), GestureConfig::android());
    touch(&mut c, K::Down, 0.0, 0, &[(0, 120.0, 80.0)]);
    touch(&mut c, K::Up, 60.0, 0, &[(0, 120.0, 80.0)]);
    assert_eq!(events(&mut c), [E::TapUp { position: DVec2::new(120.0, 80.0) }]);
    let deadline = c.next_deadline().unwrap();
    assert!(!c.tick(deadline - 1));
    assert!(events(&mut c).is_empty());
    c.tick(deadline);
    assert_eq!(events(&mut c), [E::Tap { position: DVec2::new(120.0, 80.0) }]);
    assert_eq!(c.next_deadline(), None);

    touch(&mut c, K::Down, 1000.0, 0, &[(0, 50.0, 50.0)]);
    c.tick(ms(1400.0));
    assert_eq!(events(&mut c), [E::LongPress { position: DVec2::new(50.0, 50.0) }]);
}

#[test]
fn fit_keeps_content_padding() {
    let padding = EdgeInsets::new(0.0, 0.0, 300.0, 0.0);
    let mut c = controller(portland().with_padding(padding), GestureConfig::android());
    let bounds = LngLatBounds::from_edges(-122.72, 45.49, -122.64, 45.54);
    c.fit(&bounds, EdgeInsets::uniform(20.0), Transition::Jump);
    assert_eq!(c.camera().padding, padding);
    let t = c.transform();
    let corners = [bounds.sw(), bounds.ne()].map(|p| t.project(p));
    let (min, max) = (corners[0].min(corners[1]), corners[0].max(corners[1]));
    assert!(min.x >= 20.0 - 1e-6 && max.x <= 392.0 + 1e-6, "{min} {max}");
    assert!(min.y >= 20.0 - 1e-6 && max.y <= 915.0 - 320.0 + 1e-6, "{min} {max}");
    assert!((min.x - 20.0).abs() < 1e-6 || (min.y - 20.0).abs() < 1e-6, "tight");

    assert!(!c.fit_points(&[], EdgeInsets::ZERO, Transition::Jump));
    assert!(c.fit_points(
        &[LngLat::new(0.0, 0.0), LngLat::new(1.0, 1.0)],
        EdgeInsets::ZERO,
        Transition::Ease(EaseOptions::default())
    ));
    assert!(c.is_animating());
}

#[test]
fn fly_to_ends_on_target_and_reports_animation() {
    let mut c = controller(portland(), GestureConfig::android());
    let target = Camera::new(LngLat::new(139.7, 35.68), 11.0).with_bearing(20.0);
    c.fly_to(target, FlyOptions::default());
    let end = settle(&mut c, 0.0);
    assert!((400.0..=2010.0).contains(&end), "{end}");
    assert_eq!(*c.camera(), target);
    let e = events(&mut c);
    assert_eq!(e, [E::CameraChanged(ChangeReason::Animation), E::Idle]);
}

#[test]
fn scroll_zoom_keeps_the_cursor_point_and_accumulates_notches() {
    let mut c = controller(portland().with_bearing(25.0), GestureConfig::android());
    let p = DVec2::new(320.0, 180.0);
    let g = ground(&c, p);

    // Trackpad: immediate.
    c.scroll_zoom(0.25, p, false);
    assert!((c.camera().zoom - 14.25).abs() < 1e-12);
    assert!((c.transform().mercator_to_screen(g) - p).length() < 1e-6);
    assert!(!c.is_animating());
    assert_eq!(events(&mut c), [E::CameraChanged(ChangeReason::Gesture), E::Idle]);

    // Wheel notches: a second notch mid-ease extends the target instead of restarting from the current zoom.
    c.scroll_zoom(1.0, p, true);
    let mut t = 0.0;
    for _ in 0..6 {
        c.tick(ms(t));
        t += FRAME_MS;
    }
    let mid = c.camera().zoom;
    assert!(mid > 14.25 && mid < 15.25, "{mid}");
    c.scroll_zoom(1.0, p, true);
    while c.tick(ms(t)) {
        assert!((c.transform().mercator_to_screen(g) - p).length() < 1e-6, "the point under the cursor stays put");
        t += FRAME_MS;
    }
    assert!((c.camera().zoom - 16.25).abs() < 1e-9, "{}", c.camera().zoom);
    assert_eq!(c.camera().bearing, 25.0);
    assert!(events(&mut c).ends_with(&[E::Idle]));

    // Limits clamp, bad input is ignored, and zoom gestures off turns it off.
    c.scroll_zoom(100.0, p, false);
    assert_eq!(c.camera().zoom, 22.0);
    c.scroll_zoom(f64::NAN, p, false);
    c.scroll_zoom(-1.0, DVec2::new(f64::INFINITY, 0.0), false);
    assert_eq!(c.camera().zoom, 22.0);
    let mut config = GestureConfig::android();
    config.enabled.zoom = false;
    c.set_gesture_config(config);
    c.scroll_zoom(-1.0, p, true);
    assert!(!c.is_animating());
    assert_eq!(c.camera().zoom, 22.0);
}

#[test]
fn bounds_constraint_holds_while_panning() {
    let bounds = LngLatBounds::from_edges(-122.8, 45.4, -122.5, 45.6);
    let constraints = CameraConstraints { bounds: Some(bounds), ..CameraConstraints::default() };
    let mut c = CameraController::with_options(portland(), VIEWPORT, constraints, GestureConfig::android());
    touch(&mut c, K::Down, 0.0, 0, &[(0, 200.0, 100.0)]);
    for i in 1..=50 {
        touch(&mut c, K::Move, f64::from(i) * 8.0, 0, &[(0, 200.0, 100.0 + f64::from(i) * 300.0)]);
        assert!(bounds.contains(c.camera().center), "{:?}", c.camera().center);
    }
    touch(&mut c, K::Up, 500.0, 0, &[(0, 200.0, 15_100.0)]);
    settle(&mut c, 500.0);
    assert!(bounds.contains(c.camera().center));
}
