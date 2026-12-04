//! A map's camera and gestures, shared by its [`Map`](crate::Map) handle and the GPU thread (`docs/PLAN.md` §4.13).
//!
//! Touches, gestures and camera calls apply at once on the host's thread, so `camera`, `project` and `unproject` are
//! exact and synchronous. The GPU thread ticks the controller to each frame's vsync time. Ticking is idempotent for a
//! given time, and time only moves forward, so whichever thread ticks first advances the camera and the other sees
//! the same camera for that time: a host laying out its own views for a frame gets exactly the camera the map draws
//! the frame with.

use std::sync::Arc;

use level_geo::{CameraController, Transform};
use parking_lot::Mutex;

use crate::location::Puck;
use crate::markers::Markers;

/// See the module docs.
pub(crate) struct Control {
    controller: CameraController,
    /// The latest time the controller was ticked to.
    ticked_ns: u64,
    /// The map's markers: the host adds and moves them, the GPU thread places and draws them.
    pub(crate) markers: Markers,
    /// The location puck: the host sets the location and the style, the GPU thread draws where it glides.
    pub(crate) puck: Puck,
    /// The map presents through the platform compositor, so the host can show its frames with its own UI frames
    /// ([`Map::host_frame`](crate::Map::host_frame)).
    pub(crate) composited: bool,
    /// The attributions of the sources the map draws, as of its last frame ([`Map::attributions`](crate::Map::attributions)).
    pub(crate) attributions: Vec<String>,
}

/// A map's control, shared by the handle and the GPU thread.
pub(crate) type SharedControl = Arc<Mutex<Control>>;

impl Control {
    pub(crate) fn new(controller: CameraController) -> Self {
        Self {
            controller,
            ticked_ns: 0,
            markers: Markers::default(),
            puck: Puck::default(),
            composited: false,
            attributions: Vec::new(),
        }
    }

    pub(crate) fn shared(controller: CameraController) -> SharedControl {
        Arc::new(Mutex::new(Self::new(controller)))
    }

    /// The controller, to read or to feed input and camera calls.
    pub(crate) fn controller(&mut self) -> &mut CameraController {
        &mut self.controller
    }

    /// Advances animations, momentum and gesture timers to `time_ns`, unless the controller was already ticked to it
    /// or past it.
    pub(crate) fn tick(&mut self, time_ns: u64) {
        if time_ns > self.ticked_ns {
            self.ticked_ns = time_ns;
            self.controller.tick(time_ns);
        }
    }

    /// The camera and viewport as of the last tick or change.
    pub(crate) fn transform(&self) -> &Transform {
        self.controller.transform()
    }
}
