//! Property tests: arbitrary input never panics and never produces a non-finite camera.

use glam::DVec2;
use proptest::prelude::*;

use super::RawPointer;

use crate::{
    Camera, CameraAnimation, CameraConstraints, CameraController, EaseOptions, Easing, EdgeInsets, FlyOptions,
    GestureConfig, GesturePhase, LngLat, LngLatBounds, MAX_ZOOM, MIN_ZOOM, PlatformGesture, Pointer, TileCoverOptions,
    TouchEvent, TouchKind, Transform, Transition, Viewport,
};

/// Mostly ordinary numbers, sometimes hostile ones.
fn number() -> impl Strategy<Value = f64> + Clone {
    prop_oneof![
        8 => -50.0..1000.0f64,
        1 => prop::sample::select(vec![f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300, 0.0, -0.0, 1e-300]),
    ]
}

fn kind() -> impl Strategy<Value = TouchKind> {
    prop::sample::select(vec![
        TouchKind::Down,
        TouchKind::PointerDown,
        TouchKind::Move,
        TouchKind::Move,
        TouchKind::Move,
        TouchKind::PointerUp,
        TouchKind::Up,
        TouchKind::Cancel,
    ])
}

#[derive(Clone, Debug)]
struct RawTouch {
    kind: TouchKind,
    dt_ms: i64,
    action: u32,
    pointers: Vec<RawPointer>,
    history: Vec<(i64, Vec<RawPointer>)>,
    tick_ms: Option<u32>,
}

fn raw_touch() -> impl Strategy<Value = RawTouch> {
    let pointer = || (0u32..5, number(), number());
    (
        kind(),
        -20i64..200,
        0u32..6,
        prop::collection::vec(pointer(), 0..4),
        prop::collection::vec((-10i64..10, prop::collection::vec(pointer(), 0..4)), 0..3),
        prop::option::of(0u32..500),
    )
        .prop_map(|(kind, dt_ms, action, pointers, history, tick_ms)| RawTouch {
            kind,
            dt_ms,
            action,
            pointers,
            history,
            tick_ms,
        })
}

fn config() -> impl Strategy<Value = GestureConfig> {
    prop::sample::select(vec![
        GestureConfig::android(),
        GestureConfig::ios(),
        GestureConfig { enabled: crate::GestureFlags::ALL, ..GestureConfig::android() },
    ])
}

fn check(c: &CameraController) {
    let camera = c.camera();
    assert!(camera.is_finite(), "{camera:?}");
    assert!(camera.zoom >= MIN_ZOOM - 1.0 && camera.zoom <= MAX_ZOOM + 1.0, "{camera:?}");
    assert!(camera.center.lat.abs() <= crate::MAX_LATITUDE && (-180.0..180.0).contains(&camera.center.lng));
    let predicted = c.predicted_camera();
    assert!(predicted.is_finite(), "{predicted:?}");
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn random_touch_streams(config in config(), touches in prop::collection::vec(raw_touch(), 1..60), pitch in 0.0..60.0f64, bearing in -180.0..180.0f64) {
        let camera = Camera::new(LngLat::new(-122.68, 45.52), 14.0).with_pitch(pitch).with_bearing(bearing);
        let mut c = CameraController::with_options(camera, Viewport::new(412.0, 915.0, 2.625), CameraConstraints::default(), config);
        let mut t: u64 = 1_000_000_000;
        for touch in touches {
            t = t.saturating_add_signed(touch.dt_ms * 1_000_000);
            let pointers: Vec<Pointer> = touch.pointers.iter().map(|&(id, x, y)| Pointer::new(id, x, y)).collect();
            let times: Vec<u64> = touch.history.iter().map(|(d, _)| t.saturating_add_signed(*d * 1_000_000)).collect();
            let flat: Vec<Pointer> = touch.history.iter().flat_map(|(_, ps)| ps.iter().map(|&(id, x, y)| Pointer::new(id, x, y))).collect();
            let event = TouchEvent::new(touch.kind, t, touch.action, &pointers).with_history(&times, &flat);
            c.handle_touch(&event);
            check(&c);
            if let Some(dt) = touch.tick_ms {
                c.tick(t + u64::from(dt) * 1_000_000);
                check(&c);
            }
            let _ = c.drain_events().count();
        }
        // Everything settles in bounded time once input stops.
        let mut now = t + 3_000_000_000;
        for _ in 0..2000 {
            if !c.tick(now) { break; }
            now += 8_333_333;
            check(&c);
        }
        // A cancel ends any gesture; a rubber-banded zoom then springs back, and everything comes to rest.
        c.handle_touch(&TouchEvent::new(TouchKind::Cancel, now, 0, &[]));
        check(&c);
        let mut settled = false;
        for _ in 0..2000 {
            now += 8_333_333;
            if !c.tick(now) { settled = true; break; }
            check(&c);
        }
        prop_assert!(settled);
        prop_assert!(c.camera().zoom >= MIN_ZOOM && c.camera().zoom <= MAX_ZOOM);
    }

    #[test]
    fn random_platform_gestures(
        steps in prop::collection::vec((0u8..9, 0u8..4, number(), number(), number(), number(), 0u32..100), 1..60),
    ) {
        let mut c = CameraController::with_options(Camera::new(LngLat::new(0.0, 0.0), 21.5), Viewport::new(390.0, 844.0, 3.0), CameraConstraints::default(), GestureConfig::ios());
        let mut t = 0u64;
        for (kind, phase, a, b, s, v, dt) in steps {
            t += u64::from(dt) * 1_000_000;
            let phase = [GesturePhase::Began, GesturePhase::Changed, GesturePhase::Ended, GesturePhase::Cancelled][usize::from(phase)];
            let p = DVec2::new(a, b);
            let g = match kind {
                0 => PlatformGesture::TouchDown { location: p },
                1 => PlatformGesture::Pan { phase, location: p, translation: DVec2::new(s, v), velocity: DVec2::new(v * 10.0, s) },
                2 => PlatformGesture::Pinch { phase, location: p, scale: s / 100.0, velocity: v },
                3 => PlatformGesture::Rotate { phase, location: p, rotation: s / 50.0, velocity: v },
                4 => PlatformGesture::Pitch { phase, translation: s },
                5 => PlatformGesture::OneFingerZoom { phase, location: p },
                6 => PlatformGesture::Tap { location: p, taps: (s.abs() as u8 % 3) + 1, touches: (v.abs() as u8 % 2) + 1 },
                _ => PlatformGesture::LongPress { phase, location: p },
            };
            c.handle_platform_gesture(&g, t);
            check(&c);
            c.tick(t + 5_000_000);
            check(&c);
        }
    }

    #[test]
    fn random_api_calls(
        calls in prop::collection::vec((0u8..6, number(), number(), number(), number(), number()), 1..30),
    ) {
        let mut c = CameraController::new(Camera::default(), Viewport::new(800.0, 600.0, 1.0));
        let mut t = 0u64;
        for (op, a, b, z, r, p) in calls {
            let camera = Camera { center: LngLat::new(a, b), zoom: z / 40.0, bearing: r, pitch: p / 10.0, padding: EdgeInsets::new(a, b, z, r) };
            match op {
                0 => c.jump_to(camera),
                1 => c.ease_to(camera, EaseOptions { around: Some(DVec2::new(a, b)), ..EaseOptions::default() }),
                2 => c.fly_to(camera, FlyOptions::default()),
                3 => c.fit(&LngLatBounds::from_edges(a, b, z, r), EdgeInsets::uniform(p), Transition::Fly(FlyOptions::default())),
                4 => { c.fit_points(&[LngLat::new(a, b), LngLat::new(z, r)], EdgeInsets::uniform(p), Transition::Jump); }
                _ => c.set_constraints(CameraConstraints { min_zoom: a / 50.0, max_zoom: b / 50.0, min_pitch: z, max_pitch: r, bounds: Some(LngLatBounds::from_edges(a, -10.0, b, 10.0)) }),
            }
            check(&c);
            for _ in 0..5 {
                t += 40_000_000;
                c.tick(t);
                check(&c);
            }
        }
    }

    #[test]
    fn transform_queries_are_total(lng in number(), lat in number(), zoom in number(), bearing in number(), pitch in number(), x in number(), y in number(), w in number(), h in number()) {
        let camera = Camera { center: LngLat::new(lng, lat), zoom: zoom / 40.0, bearing, pitch: pitch / 10.0, padding: EdgeInsets::uniform(x / 10.0) };
        let t = Transform::new(camera, Viewport::new(w, h, 1.0));
        prop_assert!(t.camera().is_finite());
        let _ = t.unproject(DVec2::new(x, y));
        let _ = t.project(LngLat::new(x, y));
        let tiles = t.covering_tiles(&TileCoverOptions { max_zoom: 16, margin_px: x, ..TileCoverOptions::default() });
        prop_assert!(tiles.len() <= crate::MAX_COVER_TILES);
        if let Some(tile) = tiles.first() {
            let m = t.tile_matrix(*tile, 4096);
            prop_assert!(m.iter().flatten().all(|v| v.is_finite()));
        }
        let b = t.visible_bounds();
        prop_assert!(b.west.is_finite() && b.east.is_finite() && b.south.is_finite() && b.north.is_finite());
        let _ = t.screen_matrix();
        prop_assert!(t.meters_per_pixel(lat).is_finite());
    }

    #[test]
    fn animations_are_total(a in number(), b in number(), z0 in number(), z1 in number(), e in 0u8..4, t in 0u64..5_000_000_000) {
        let from = Camera { center: LngLat::new(a, b), zoom: z0 / 40.0, ..Camera::default() };
        let to = Camera { center: LngLat::new(b, a), zoom: z1 / 40.0, bearing: a, ..Camera::default() };
        let easing = [Easing::Linear, Easing::EMPHASIZED_DECELERATE, Easing::SPRING, Easing::CubicBezier(crate::CubicBezier::new(a, b, z0, z1))][usize::from(e)];
        let viewport = Viewport::new(z0, z1, 1.0);
        for animation in [
            CameraAnimation::fly(from, to, &viewport, None, easing),
            CameraAnimation::ease(from, to, std::time::Duration::from_millis(300), easing),
            CameraAnimation::ease_around(from, to, DVec2::new(a, b), &viewport, std::time::Duration::from_millis(300), easing),
        ] {
            let (camera, _) = animation.sample(std::time::Duration::from_nanos(t));
            prop_assert!(camera.is_finite(), "{camera:?}");
            prop_assert_eq!(animation.sample(animation.duration()).0, *animation.to());
        }
    }
}
