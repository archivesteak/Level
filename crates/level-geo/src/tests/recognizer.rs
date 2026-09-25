//! Recogniser scenarios from synthetic touch traces.

use glam::DVec2;

use super::Driver;
use crate::{GestureConfig, GestureEvent as G, GestureFlags, TouchKind as K};

fn android() -> Driver {
    Driver::new(GestureConfig::android())
}

#[test]
fn tap_under_slop_is_a_tap() {
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[(0, 100.0, 100.0)]);
    d.send(K::Move, 30.0, 0, &[(0, 104.0, 103.0)]);
    d.send(K::Move, 60.0, 0, &[(0, 105.0, 105.0)]); // 7.07 px: still under the 8 px slop
    let up = d.send(K::Up, 90.0, 0, &[(0, 105.0, 105.0)]);
    assert_eq!(up.as_slice(), &[G::TapUp { position: DVec2::new(100.0, 100.0) }]);
    assert_eq!(d.count(|e| matches!(e, G::Pan { .. } | G::PanStart { .. })), 0);
    // Confirmed only after the double-tap timeout, so the host can wait out a double tap.
    assert_eq!(d.recognizer.next_deadline(), Some(super::ms(390.0) + 1));
    assert!(d.poll(390.0).is_empty());
    assert_eq!(d.poll(391.0).as_slice(), &[G::Tap { position: DVec2::new(100.0, 100.0) }]);
    assert!(d.poll(1000.0).is_empty());
}

#[test]
fn tap_is_immediate_without_double_tap_gestures() {
    let config = GestureConfig {
        enabled: GestureFlags { double_tap_zoom: false, quick_zoom: false, ..GestureFlags::default() },
        ..GestureConfig::android()
    };
    let mut d = Driver::new(config);
    d.send(K::Down, 0.0, 0, &[(0, 10.0, 10.0)]);
    let up = d.send(K::Up, 50.0, 0, &[(0, 10.0, 10.0)]);
    assert_eq!(up.as_slice(), &[G::TapUp { position: DVec2::splat(10.0) }, G::Tap { position: DVec2::splat(10.0) }]);
    assert_eq!(d.recognizer.next_deadline(), None);
}

#[test]
fn pan_past_slop_keeps_the_grabbed_point() {
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[(0, 100.0, 100.0)]);
    assert!(d.send(K::Move, 10.0, 0, &[(0, 100.0, 106.0)]).is_empty());
    let out = d.send(K::Move, 20.0, 0, &[(0, 100.0, 110.0)]);
    // The first pan delta is the whole distance since touch-down, so the point grabbed stays under the finger.
    assert_eq!(
        out.as_slice(),
        &[
            G::PanStart { focus: DVec2::new(100.0, 110.0) },
            G::Pan { delta: DVec2::new(0.0, 10.0), focus: DVec2::new(100.0, 110.0) }
        ]
    );
    d.send(K::Move, 30.0, 0, &[(0, 120.0, 130.0)]);
    d.send(K::Up, 40.0, 0, &[(0, 120.0, 130.0)]);
    assert_eq!(d.total_pan(), DVec2::new(20.0, 30.0));
    assert_eq!(d.count(|e| matches!(e, G::PanEnd { .. })), 1);
    assert_eq!(d.count(|e| matches!(e, G::TapUp { .. } | G::Tap { .. })), 0);
    assert!(d.poll(1000.0).is_empty());
}

#[test]
fn double_tap_windows() {
    let at = DVec2::new(200.0, 300.0);
    let tap = |d: &mut Driver, t: f64, p: DVec2| {
        d.send(K::Down, t, 0, &[(0, p.x, p.y)]);
        d.send(K::Up, t + 60.0, 0, &[(0, p.x, p.y)]);
    };

    // Second tap 200 ms after the first ends, 30 px away: a double tap at the first position, no single taps.
    let mut d = android();
    tap(&mut d, 0.0, at);
    tap(&mut d, 260.0, at + DVec2::new(30.0, 0.0));
    d.poll(2000.0);
    assert_eq!(d.count(|e| matches!(e, G::DoubleTap { position } if *position == at)), 1);
    assert_eq!(d.count(|e| matches!(e, G::Tap { .. })), 0);
    assert_eq!(d.count(|e| matches!(e, G::TapUp { .. })), 1);

    // Too late (320 ms): two single taps.
    let mut d = android();
    tap(&mut d, 0.0, at);
    tap(&mut d, 380.0, at);
    d.poll(2000.0);
    assert_eq!(d.count(|e| matches!(e, G::DoubleTap { .. })), 0);
    assert_eq!(d.count(|e| matches!(e, G::Tap { .. })), 2);

    // Exactly at the timeout still counts.
    let mut d = android();
    tap(&mut d, 0.0, at);
    tap(&mut d, 360.0, at);
    assert_eq!(d.count(|e| matches!(e, G::DoubleTap { .. })), 1);

    // Too soon (20 ms < 40 ms minimum): the first is confirmed at once, the second is a new tap.
    let mut d = android();
    tap(&mut d, 0.0, at);
    d.send(K::Down, 80.0, 0, &[(0, at.x, at.y)]);
    assert_eq!(d.count(|e| matches!(e, G::Tap { .. })), 1);
    d.send(K::Up, 120.0, 0, &[(0, at.x, at.y)]);
    d.poll(2000.0);
    assert_eq!(d.count(|e| matches!(e, G::DoubleTap { .. })), 0);
    assert_eq!(d.count(|e| matches!(e, G::Tap { .. })), 2);

    // Too far (150 px > 100 px slop): two single taps.
    let mut d = android();
    tap(&mut d, 0.0, at);
    tap(&mut d, 200.0, at + DVec2::new(150.0, 0.0));
    d.poll(2000.0);
    assert_eq!(d.count(|e| matches!(e, G::DoubleTap { .. })), 0);
    assert_eq!(d.count(|e| matches!(e, G::Tap { .. })), 2);
}

#[test]
fn double_tap_and_drag_is_quick_zoom() {
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[(0, 200.0, 400.0)]);
    d.send(K::Up, 50.0, 0, &[(0, 200.0, 400.0)]);
    d.send(K::Down, 200.0, 0, &[(0, 200.0, 400.0)]);
    let start = d.send(K::Move, 210.0, 0, &[(0, 200.0, 410.0)]);
    assert_eq!(start.as_slice(), &[G::QuickZoomStart { anchor: DVec2::new(200.0, 400.0) }]);
    for i in 1..=10 {
        d.send(K::Move, 210.0 + f64::from(i) * 8.0, 0, &[(0, 200.0, 410.0 + f64::from(i) * 10.0)]);
    }
    d.send(K::Up, 300.0, 0, &[(0, 200.0, 510.0)]);
    let zoom: f64 = d
        .log
        .iter()
        .filter_map(|e| if let G::QuickZoom { zoom_delta, .. } = e { Some(*zoom_delta) } else { None })
        .sum();
    // Android: dragging down zooms in; span 20 → 220 at half rate ≈ between 1 and 2 levels.
    assert!(zoom > 1.0 && zoom < 2.5, "{zoom}");
    assert_eq!(d.count(|e| matches!(e, G::QuickZoomEnd { .. })), 1);
    assert_eq!(d.count(|e| matches!(e, G::DoubleTap { .. } | G::Tap { .. } | G::Pan { .. })), 0);

    // iOS direction and rate: up zooms in, one level per 100 pt.
    let mut d = Driver::new(GestureConfig::ios());
    d.send(K::Down, 0.0, 0, &[(0, 200.0, 400.0)]);
    d.send(K::Up, 50.0, 0, &[(0, 200.0, 400.0)]);
    d.send(K::Down, 200.0, 0, &[(0, 200.0, 400.0)]);
    d.send(K::Move, 210.0, 0, &[(0, 200.0, 390.0)]);
    d.send(K::Move, 260.0, 0, &[(0, 200.0, 290.0)]);
    d.send(K::Up, 270.0, 0, &[(0, 200.0, 290.0)]);
    let zoom: f64 = d
        .log
        .iter()
        .filter_map(|e| if let G::QuickZoom { zoom_delta, .. } = e { Some(*zoom_delta) } else { None })
        .sum();
    assert!((zoom - 1.0).abs() < 1e-9, "{zoom}");
}

/// Two fingers at `c ± r·(cos a, sin a)`.
fn pair(c: DVec2, r: f64, a_deg: f64) -> [(u32, f64, f64); 2] {
    let (s, co) = a_deg.to_radians().sin_cos();
    let d = DVec2::new(co, s) * r;
    [(0, c.x - d.x, c.y - d.y), (1, c.x + d.x, c.y + d.y)]
}

#[test]
fn pinch_reports_span_ratio_and_focus() {
    let mut d = android();
    let c = DVec2::new(200.0, 400.0);
    let start = pair(c, 50.0, 0.0);
    d.send(K::Down, 0.0, 0, &start[..1]);
    d.send(K::PointerDown, 5.0, 1, &start);
    for i in 1..=20 {
        let f = f64::from(i);
        d.send(K::Move, 5.0 + f * 8.0, 0, &pair(c + DVec2::new(f, -f), 50.0 + f * 5.0, 0.0));
    }
    let end = pair(c + DVec2::new(20.0, -20.0), 150.0, 0.0);
    d.send(K::PointerUp, 200.0, 1, &end);
    d.send(K::Up, 210.0, 0, &end[..1]);
    let zoom: f64 =
        d.log.iter().filter_map(|e| if let G::Pinch { zoom_delta, .. } = e { Some(*zoom_delta) } else { None }).sum();
    assert!((zoom - (150.0f64 / 50.0).log2()).abs() < 1e-9, "{zoom}");
    assert!((d.total_pan() - DVec2::new(20.0, -20.0)).length() < 1e-9);
    assert_eq!(d.count(|e| matches!(e, G::PinchStart { .. })), 1);
    assert_eq!(d.count(|e| matches!(e, G::RotateStart { .. })), 0);
    let velocity = d.log.iter().find_map(|e| if let G::PinchEnd { velocity, .. } = e { Some(*velocity) } else { None });
    assert!(velocity.unwrap() > 1.0, "{velocity:?}");
}

#[test]
fn rotation_threshold() {
    let c = DVec2::new(200.0, 400.0);
    // 10°: below the 15.3° threshold, nothing rotates.
    let mut d = android();
    d.send(K::Down, 0.0, 0, &pair(c, 80.0, 0.0)[..1]);
    d.send(K::PointerDown, 5.0, 1, &pair(c, 80.0, 0.0));
    for i in 1..=10 {
        d.send(K::Move, 5.0 + f64::from(i) * 8.0, 0, &pair(c, 80.0, f64::from(i)));
    }
    assert_eq!(d.count(|e| matches!(e, G::RotateStart { .. } | G::Rotate { .. })), 0);
    // On to 25°: rotation starts past the threshold, without applying the threshold itself.
    for i in 11..=25 {
        d.send(K::Move, 5.0 + f64::from(i) * 8.0, 0, &pair(c, 80.0, f64::from(i)));
    }
    let rotated: f64 =
        d.log.iter().filter_map(|e| if let G::Rotate { delta_deg, .. } = e { Some(*delta_deg) } else { None }).sum();
    assert_eq!(d.count(|e| matches!(e, G::RotateStart { .. })), 1);
    assert!((rotated - 9.0).abs() < 1e-6, "clockwise, from 16° to 25°: {rotated}");
    // Pure rotation about the centroid: no pinch and no pan.
    assert_eq!(d.count(|e| matches!(e, G::PinchStart { .. })), 0);
    let pan = d.total_pan();
    assert!(pan.length() < 1e-9, "{pan}");
}

#[test]
fn two_finger_tap() {
    let a = (0, 150.0, 400.0);
    let b = (1, 250.0, 410.0);
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[a]);
    d.send(K::PointerDown, 20.0, 1, &[a, b]);
    d.send(K::Move, 50.0, 0, &[(0, 152.0, 401.0), (1, 249.0, 412.0)]);
    d.send(K::PointerUp, 100.0, 0, &[(0, 152.0, 401.0), (1, 249.0, 412.0)]);
    let out = d.send(K::Up, 120.0, 1, &[(1, 249.0, 412.0)]);
    assert_eq!(out.as_slice(), &[G::TwoFingerTap { focus: DVec2::new(200.0, 405.0) }]);
    assert_eq!(
        d.count(|e| matches!(e, G::TapUp { .. } | G::Tap { .. } | G::PanStart { .. } | G::PinchStart { .. })),
        0
    );

    // Too slow.
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[a]);
    d.send(K::PointerDown, 20.0, 1, &[a, b]);
    d.send(K::PointerUp, 140.0, 0, &[a, b]);
    d.send(K::Up, 160.0, 1, &[b]);
    assert_eq!(d.count(|e| matches!(e, G::TwoFingerTap { .. })), 0);

    // Moved too far (6 px > 5 px).
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[a]);
    d.send(K::PointerDown, 20.0, 1, &[a, b]);
    d.send(K::Move, 40.0, 0, &[(0, 156.0, 400.0), b]);
    d.send(K::PointerUp, 60.0, 0, &[(0, 156.0, 400.0), b]);
    d.send(K::Up, 80.0, 1, &[b]);
    assert_eq!(d.count(|e| matches!(e, G::TwoFingerTap { .. })), 0);
}

#[test]
fn long_press() {
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[(0, 50.0, 60.0)]);
    d.send(K::Move, 100.0, 0, &[(0, 53.0, 62.0)]);
    assert_eq!(d.recognizer.next_deadline(), Some(super::ms(400.0)));
    assert!(d.poll(399.0).is_empty());
    assert_eq!(d.poll(400.0).as_slice(), &[G::LongPress { position: DVec2::new(50.0, 60.0) }]);
    // Afterwards nothing else is recognised until the finger lifts.
    d.send(K::Move, 450.0, 0, &[(0, 150.0, 160.0)]);
    d.send(K::Up, 500.0, 0, &[(0, 150.0, 160.0)]);
    d.poll(2000.0);
    assert_eq!(d.log.len(), 1, "{:?}", d.log);

    // A long press also fires from a later event's timestamp, without polling.
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[(0, 50.0, 60.0)]);
    let out = d.send(K::Move, 450.0, 0, &[(0, 51.0, 60.0)]);
    assert_eq!(out.as_slice(), &[G::LongPress { position: DVec2::new(50.0, 60.0) }]);

    // Moving past the slop first prevents it.
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[(0, 50.0, 60.0)]);
    d.send(K::Move, 100.0, 0, &[(0, 70.0, 60.0)]);
    d.poll(1000.0);
    assert_eq!(d.count(|e| matches!(e, G::LongPress { .. })), 0);
}

#[test]
fn velocity_from_noisy_history_samples() {
    // A 1500 px/s downward fling at 240 Hz sampling, batched as history into 120 Hz events, with ±1 px noise.
    let mut d = android();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % 2001) as f64 / 1000.0 - 1.0
    };
    let position = |t_ms: f64, n: f64| (0u32, 200.0 + n * 0.5, 100.0 + 1.5 * t_ms + n);
    d.send(K::Down, 0.0, 0, &[position(0.0, 0.0)]);
    let mut t = 0.0;
    let mut last = position(0.0, 0.0);
    for _ in 0..30 {
        let history = vec![(t + 4.17, vec![position(t + 4.17, noise())])];
        t += 8.33;
        last = position(t, noise());
        d.send_with_history(t, &[last], &history);
    }
    d.send(K::Up, t + 5.0, 0, &[last]);
    let v = d.log.iter().find_map(|e| if let G::PanEnd { velocity, .. } = e { Some(*velocity) } else { None }).unwrap();
    assert!((v.y - 1500.0).abs() < 150.0 && v.x.abs() < 150.0, "{v}");
    // History is merged: one Pan per event.
    assert_eq!(d.count(|e| matches!(e, G::Pan { .. })), 30);
}

#[test]
fn stop_gap_rule_and_velocity_clamp() {
    let fling = |gap_ms: f64, speed: f64| {
        let mut d = android();
        d.send(K::Down, 0.0, 0, &[(0, 0.0, 0.0)]);
        for i in 1..=10 {
            let t = f64::from(i) * 8.0;
            d.send(K::Move, t, 0, &[(0, speed * t / 1000.0, 0.0)]);
        }
        d.send(K::Up, 80.0 + gap_ms, 0, &[(0, speed * 0.08, 0.0)]);
        d.log.iter().find_map(|e| if let G::PanEnd { velocity, .. } = e { Some(*velocity) } else { None }).unwrap()
    };
    assert!((fling(10.0, 2000.0).x - 2000.0).abs() < 1.0);
    assert!((fling(40.0, 2000.0).x - 2000.0).abs() < 1.0);
    assert_eq!(fling(41.0, 2000.0), DVec2::ZERO, "the finger had stopped");
    assert!((fling(10.0, 20_000.0).length() - 8000.0).abs() < 1e-6, "clamped to the maximum fling velocity");

    // A drag that ends slowly (40 px/s, after a 52 ms pause that cuts the fast start) is not a fling.
    let mut d = android();
    d.send(K::Down, 0.0, 0, &[(0, 0.0, 0.0)]);
    d.send(K::Move, 8.0, 0, &[(0, 20.0, 0.0)]);
    for i in 0..=15 {
        let t = 60.0 + f64::from(i) * 8.0;
        d.send(K::Move, t, 0, &[(0, 20.0 + 0.04 * (t - 60.0), 0.0)]);
    }
    d.send(K::Up, 185.0, 0, &[(0, 24.8, 0.0)]);
    let v = d.log.iter().find_map(|e| if let G::PanEnd { velocity, .. } = e { Some(*velocity) } else { None });
    assert_eq!(v, Some(DVec2::ZERO), "below the minimum fling velocity");
}

#[test]
fn cancel_ends_everything_without_momentum() {
    let mut d = android();
    let c = DVec2::new(200.0, 400.0);
    d.send(K::Down, 0.0, 0, &pair(c, 50.0, 0.0)[..1]);
    d.send(K::PointerDown, 5.0, 1, &pair(c, 50.0, 0.0));
    for i in 1..=5 {
        d.send(
            K::Move,
            5.0 + f64::from(i) * 8.0,
            0,
            &pair(c + DVec2::splat(f64::from(i) * 4.0), 50.0 + f64::from(i) * 4.0, 0.0),
        );
    }
    let out = d.send(K::Cancel, 60.0, 0, &[]);
    assert!(out.contains(&G::PanEnd { velocity: DVec2::ZERO, focus: c + DVec2::splat(20.0) }), "{out:?}");
    assert!(out.iter().any(|e| matches!(e, G::PinchEnd { velocity, .. } if *velocity == 0.0)));
    assert!(!d.recognizer.is_active());
    assert!(d.send(K::Move, 70.0, 0, &pair(c, 90.0, 0.0)).is_empty());
    assert!(d.send(K::Up, 80.0, 0, &pair(c, 90.0, 0.0)[..1]).is_empty());
    d.poll(1000.0);
    assert_eq!(d.count(|e| matches!(e, G::Tap { .. } | G::TapUp { .. } | G::TwoFingerTap { .. })), 0);
}

#[test]
fn two_finger_pan_then_lift_continues_with_one() {
    let mut d = android();
    let c = DVec2::new(200.0, 400.0);
    d.send(K::Down, 0.0, 0, &pair(c, 50.0, 0.0)[..1]);
    d.send(K::PointerDown, 5.0, 1, &pair(c, 50.0, 0.0));
    for i in 1..=5 {
        d.send(K::Move, 5.0 + f64::from(i) * 8.0, 0, &pair(c + DVec2::new(0.0, f64::from(i) * 5.0), 50.0, 0.0));
    }
    // Lift finger 0; the remaining finger keeps panning with no jump despite the centroid moving to it.
    let fingers = pair(c + DVec2::new(0.0, 25.0), 50.0, 0.0);
    d.send(K::PointerUp, 50.0, 0, &fingers);
    let before = d.total_pan();
    d.send(K::Move, 58.0, 1, &[(1, fingers[1].1, fingers[1].2 + 10.0)]);
    assert!((d.total_pan() - before - DVec2::new(0.0, 10.0)).length() < 1e-9);
    assert_eq!(d.count(|e| matches!(e, G::PanStart { .. })), 1);
}

#[test]
fn disabled_gestures_are_not_reported() {
    let config = GestureConfig { enabled: GestureFlags::NONE, ..GestureConfig::android() };
    let mut d = Driver::new(config);
    let c = DVec2::new(200.0, 400.0);
    d.send(K::Down, 0.0, 0, &pair(c, 50.0, 0.0)[..1]);
    d.send(K::PointerDown, 5.0, 1, &pair(c, 50.0, 0.0));
    for i in 1..=10 {
        let f = f64::from(i);
        d.send(K::Move, 5.0 + f * 8.0, 0, &pair(c + DVec2::splat(f * 5.0), 50.0 + f * 10.0, f * 3.0));
    }
    d.send(K::PointerUp, 100.0, 0, &pair(c, 150.0, 30.0));
    d.send(K::Up, 110.0, 1, &pair(c, 150.0, 30.0)[1..]);
    assert!(d.log.is_empty(), "{:?}", d.log);
}

#[test]
fn pitch_gesture_when_enabled() {
    let config = GestureConfig { enabled: GestureFlags::ALL, ..GestureConfig::android() };
    let mut d = Driver::new(config);
    d.send(K::Down, 0.0, 0, &[(0, 150.0, 500.0)]);
    d.send(K::PointerDown, 5.0, 1, &[(0, 150.0, 500.0), (1, 250.0, 505.0)]);
    for i in 1..=10 {
        let dy = -f64::from(i) * 4.0;
        d.send(K::Move, 5.0 + f64::from(i) * 8.0, 0, &[(0, 150.0, 500.0 + dy), (1, 250.0, 505.0 + dy)]);
    }
    assert_eq!(d.count(|e| matches!(e, G::PitchStart { .. })), 1);
    let pitch: f64 =
        d.log.iter().filter_map(|e| if let G::Pitch { delta_deg, .. } = e { Some(*delta_deg) } else { None }).sum();
    assert!(pitch > 0.0, "dragging up tilts: {pitch}");
    assert_eq!(d.count(|e| matches!(e, G::PanStart { .. } | G::PinchStart { .. } | G::RotateStart { .. })), 0);
}

#[test]
fn inconsistent_streams_are_absorbed() {
    let mut d = android();
    // Move and Up without Down.
    assert!(d.send(K::Move, 0.0, 0, &[(0, 1.0, 1.0)]).is_empty());
    assert!(d.send(K::Up, 1.0, 0, &[(0, 1.0, 1.0)]).is_empty());
    // Down twice (the first Up was lost): the second starts afresh.
    d.send(K::Down, 10.0, 0, &[(0, 10.0, 10.0)]);
    d.send(K::Move, 20.0, 0, &[(0, 40.0, 10.0)]);
    let out = d.send(K::Down, 30.0, 0, &[(0, 100.0, 100.0)]);
    assert!(out.iter().any(|e| matches!(e, G::PanEnd { velocity, .. } if *velocity == DVec2::ZERO)));
    // NaN and infinite coordinates are ignored; time going backwards is clamped.
    d.send(K::Move, 25.0, 0, &[(0, f64::NAN, f64::INFINITY)]);
    d.send(K::Move, 5.0, 0, &[(0, 100.0, 101.0)]);
    // A PointerDown for an id already down, duplicate ids, and a PointerUp for an unknown id.
    d.send(K::PointerDown, 40.0, 0, &[(0, 100.0, 101.0), (0, 300.0, 300.0)]);
    d.send(K::PointerUp, 41.0, 7, &[(0, 100.0, 101.0)]);
    d.send(K::Up, 50.0, 0, &[(0, 100.0, 101.0)]);
    assert!(!d.recognizer.is_active());
    for e in &d.log {
        let finite = match *e {
            G::Pan { delta, focus } => delta.is_finite() && focus.is_finite(),
            G::PanEnd { velocity, focus } => velocity.is_finite() && focus.is_finite(),
            _ => true,
        };
        assert!(finite, "{e:?}");
    }
}
