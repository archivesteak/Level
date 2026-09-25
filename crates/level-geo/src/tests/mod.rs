//! Cross-module scenario tests: recogniser traces, the controller, and property tests.

mod controller;
mod fuzz;
mod recognizer;

use glam::DVec2;

use crate::{GestureConfig, GestureEvent, GestureEvents, GestureRecognizer, Pointer, TouchEvent, TouchKind};

pub(crate) const MS: u64 = 1_000_000;

/// A pointer as `(id, x, y)`.
pub(crate) type RawPointer = (u32, f64, f64);

/// Feeds synthetic touch traces to a recogniser and records everything it reports.
pub(crate) struct Driver {
    pub recognizer: GestureRecognizer,
    pub log: Vec<GestureEvent>,
}

impl Driver {
    pub fn new(config: GestureConfig) -> Self {
        Self { recognizer: GestureRecognizer::new(config), log: Vec::new() }
    }

    pub fn send(&mut self, kind: TouchKind, t_ms: f64, action: u32, pointers: &[RawPointer]) -> GestureEvents {
        let pointers: Vec<Pointer> = pointers.iter().map(|&(id, x, y)| Pointer::new(id, x, y)).collect();
        let event = TouchEvent::new(kind, ms(t_ms), action, &pointers);
        let out = self.recognizer.handle(&event);
        self.log.extend(out.iter().copied());
        out
    }

    pub fn send_with_history(
        &mut self,
        t_ms: f64,
        pointers: &[RawPointer],
        history: &[(f64, Vec<RawPointer>)],
    ) -> GestureEvents {
        let current: Vec<Pointer> = pointers.iter().map(|&(id, x, y)| Pointer::new(id, x, y)).collect();
        let times: Vec<u64> = history.iter().map(|(t, _)| ms(*t)).collect();
        let flat: Vec<Pointer> =
            history.iter().flat_map(|(_, ps)| ps.iter().map(|&(id, x, y)| Pointer::new(id, x, y))).collect();
        let event = TouchEvent::new(TouchKind::Move, ms(t_ms), 0, &current).with_history(&times, &flat);
        let out = self.recognizer.handle(&event);
        self.log.extend(out.iter().copied());
        out
    }

    pub fn poll(&mut self, t_ms: f64) -> GestureEvents {
        let out = self.recognizer.poll(ms(t_ms));
        self.log.extend(out.iter().copied());
        out
    }

    pub fn count(&self, f: impl Fn(&GestureEvent) -> bool) -> usize {
        self.log.iter().filter(|e| f(e)).count()
    }

    pub fn total_pan(&self) -> DVec2 {
        self.log.iter().filter_map(|e| if let GestureEvent::Pan { delta, .. } = e { Some(*delta) } else { None }).sum()
    }
}

pub(crate) fn ms(t: f64) -> u64 {
    (t * MS as f64).round() as u64
}

/// The engine moves maps to its GPU thread: every public type must be `Send + Sync`.
#[test]
fn public_types_are_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<crate::CameraController>();
    check::<crate::Transform>();
    check::<crate::GestureRecognizer>();
    check::<crate::CameraAnimation>();
    check::<crate::TouchEvent<'static>>();
    check::<crate::GestureEvents>();
    check::<crate::Fling>();
}
