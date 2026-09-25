//! The engine's clock: monotonic nanoseconds on the same base as the platform's input and display timestamps, so
//! touch times, vsync times and timers can be compared directly.
//!
//! - Android: `CLOCK_MONOTONIC` (`MotionEvent` times, `System.nanoTime`, Choreographer frame times).
//! - Apple: `CLOCK_UPTIME_RAW` (`mach_absolute_time`: `UITouch.timestamp`, `CADisplayLink`, `CACurrentMediaTime`).
//! - Elsewhere: time since the first call. Desktop hosts take their timestamps from here.

/// Now, in nanoseconds.
pub fn now_ns() -> u64 {
    imp::now_ns()
}

#[cfg(any(target_os = "android", target_os = "linux", target_vendor = "apple"))]
mod imp {
    #[cfg(target_vendor = "apple")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_vendor = "apple"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;

    pub fn now_ns() -> u64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid, writable timespec; the clock id is supported on these platforms.
        unsafe { libc::clock_gettime(CLOCK, &mut ts) };
        (ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64)
    }
}

#[cfg(not(any(target_os = "android", target_os = "linux", target_vendor = "apple")))]
mod imp {
    use std::sync::OnceLock;
    use std::time::Instant;

    pub fn now_ns() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        // Start at 1 s rather than 0, so "time 0" never means "now" by accident.
        1_000_000_000 + START.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn is_monotonic() {
        let a = super::now_ns();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = super::now_ns();
        assert!(b >= a + 1_000_000, "{a} → {b}");
    }
}
