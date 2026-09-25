//! Benchmarks for the per-frame hot paths: tile cover, tile matrices, projection, and gesture recognition.

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use level_geo::{
    Camera, CameraController, DVec2, EdgeInsets, GestureConfig, GestureRecognizer, LngLat, Pointer, TileCoverOptions,
    TouchEvent, TouchKind, Transform, Viewport,
};

/// A phone in portrait: 412 × 915 dp at density 2.625 (Pixel-class).
const PHONE: Viewport = Viewport::new(412.0, 915.0, 2.625);

fn portland(zoom: f64, bearing: f64, pitch: f64) -> Transform {
    let camera = Camera::new(LngLat::new(-122.679, 45.519), zoom)
        .with_bearing(bearing)
        .with_pitch(pitch)
        .with_padding(EdgeInsets::new(120.0, 0.0, 214.0, 0.0));
    Transform::new(camera, PHONE)
}

fn cover(c: &mut Criterion) {
    let mut group = c.benchmark_group("covering_tiles");
    let options = TileCoverOptions { max_zoom: 14, ..TileCoverOptions::default() };
    let prefetch = TileCoverOptions { margin_px: 256.0, ..options };
    let cases = [
        ("flat_z14.3", portland(14.3, 0.0, 0.0), options),
        ("rotated_pitched_60", portland(14.3, 37.0, 60.0), options),
        ("rotated_pitched_60_prefetch", portland(14.3, 37.0, 60.0), prefetch),
        ("overzoom_z19", portland(19.0, 12.0, 30.0), options),
        (
            "world_copies_z0.5_desktop",
            Transform::new(Camera::new(LngLat::new(170.0, 0.0), 0.5), Viewport::new(2560.0, 1440.0, 1.0)),
            options,
        ),
    ];
    let mut buffer = Vec::new();
    for (name, transform, options) in cases {
        let count = transform.covering_tiles(&options).len();
        group.bench_function(format!("{name} ({count} tiles)"), |b| {
            b.iter(|| {
                transform.covering_tiles_into(black_box(&options), &mut buffer);
                black_box(buffer.len())
            });
        });
    }
    group.finish();
}

fn matrices(c: &mut Criterion) {
    let transform = portland(21.3, 37.0, 45.0);
    let tile = transform.covering_tiles(&TileCoverOptions { max_zoom: 14, ..TileCoverOptions::default() })[0];
    c.bench_function("tile_matrix", |b| b.iter(|| black_box(&transform).tile_matrix(black_box(tile), 4096)));
    c.bench_function("transform_new", |b| {
        let camera = *transform.camera();
        b.iter(|| Transform::new(black_box(camera), black_box(PHONE)));
    });
    c.bench_function("project", |b| {
        b.iter(|| black_box(&transform).project(black_box(LngLat::new(-122.678, 45.518))));
    });
    c.bench_function("unproject", |b| b.iter(|| black_box(&transform).unproject(black_box(DVec2::new(100.0, 600.0)))));
}

/// One two-finger `Move` carrying 4 historical samples, with pan, pinch and rotation engaged — the heaviest step.
/// The finger trace is precomputed, so only the recogniser is measured.
fn recognizer(c: &mut Criterion) {
    const FRAME_NS: u64 = 8_333_333;
    const SUB_NS: u64 = FRAME_NS / 5;
    const FRAMES: usize = 1024;
    let fingers = |t: f64| {
        // Fingers circle and breathe around a drifting centre, so every gesture stays engaged.
        let center = DVec2::new(200.0 + 40.0 * (t * 0.7).sin(), 450.0 + 40.0 * (t * 0.9).cos());
        let radius = 120.0 + 60.0 * (t * 1.3).sin();
        let angle = 0.8 * (t * 0.5).sin();
        let d = DVec2::new(angle.cos(), angle.sin()) * radius;
        [Pointer::new(0, center.x - d.x, center.y - d.y), Pointer::new(1, center.x + d.x, center.y + d.y)]
    };
    // Frame i: the current sample at (i + 1)·FRAME and history at the four 1/5-frame steps before it.
    let seconds = |ns: u64| ns as f64 * 1e-9;
    let frames: Vec<([Pointer; 2], [Pointer; 8])> = (0..FRAMES as u64)
        .map(|i| {
            let end = (i + 1) * FRAME_NS;
            let mut history = [Pointer::new(0, 0.0, 0.0); 8];
            for k in 0..4u64 {
                let p = fingers(seconds(end - FRAME_NS + (k + 1) * SUB_NS));
                history[2 * k as usize] = p[0];
                history[2 * k as usize + 1] = p[1];
            }
            (fingers(seconds(end)), history)
        })
        .collect();

    let mut recognizer = GestureRecognizer::new(GestureConfig::android());
    let start = fingers(0.0);
    let _ = recognizer.handle(&TouchEvent::new(TouchKind::Down, 0, 0, &start[..1]));
    let _ = recognizer.handle(&TouchEvent::new(TouchKind::PointerDown, 1, 1, &start));
    let mut step: u64 = 0;
    let mut next = move |recognizer: &mut GestureRecognizer| {
        let (current, history) = &frames[(step % FRAMES as u64) as usize];
        step += 1;
        let end = step * FRAME_NS;
        let times: [u64; 4] = std::array::from_fn(|k| end - FRAME_NS + (k as u64 + 1) * SUB_NS);
        recognizer.handle(&TouchEvent::new(TouchKind::Move, end, 0, current).with_history(&times, history))
    };
    for _ in 0..240 {
        let _ = next(&mut recognizer);
    }
    c.bench_function("recognizer_move_2_fingers_4_history", |b| b.iter(|| black_box(next(&mut recognizer))));
}

/// One frame of an Android fling (at the maximum velocity, about 300 frames long, so re-starting it is
/// negligible): momentum sample, anchored pan, constraints and transform rebuild.
fn controller_tick(c: &mut Criterion) {
    let mut controller =
        CameraController::new(Camera::new(LngLat::new(-122.679, 45.519), 14.0).with_pitch(30.0), PHONE);
    let mut t: u64 = 0;
    let restart = |controller: &mut CameraController, t: &mut u64| {
        let mut y = 300.0;
        controller.handle_touch(&TouchEvent::new(TouchKind::Down, *t, 0, &[Pointer::new(0, 200.0, y)]));
        for _ in 0..10 {
            *t += 8_000_000;
            y += 64.0;
            controller.handle_touch(&TouchEvent::new(TouchKind::Move, *t, 0, &[Pointer::new(0, 200.0, y)]));
        }
        controller.handle_touch(&TouchEvent::new(TouchKind::Up, *t, 0, &[Pointer::new(0, 200.0, y)]));
    };
    restart(&mut controller, &mut t);
    c.bench_function("controller_tick_fling", |b| {
        b.iter(|| {
            t += 8_333_333;
            if !controller.tick(black_box(t)) {
                restart(&mut controller, &mut t);
            }
            let _ = controller.drain_events().count();
        });
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(2));
    targets = cover, matrices, recognizer, controller_tick
}
criterion_main!(benches);
