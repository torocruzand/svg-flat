//! Helpers shared by integration tests.

#![allow(dead_code, reason = "shared by several test crates; each uses a subset")]

use std::time::{Duration, Instant};

/// Wall-clock bound for "this must not blow up" tests.
///
/// Every hostile input these tests cover took minutes (or exhausted memory)
/// before it was fixed and takes milliseconds to a few seconds after, so a
/// generous bound catches regressions without flaking on slow CI runners.
/// Set `SVG4RUST_TEST_TIME_SCALE` (e.g. `4`) on very slow machines or under
/// instrumentation such as coverage.
pub fn time_bound() -> Duration {
    let scale = std::env::var("SVG4RUST_TEST_TIME_SCALE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);
    Duration::from_secs_f64(30.0 * scale)
}

/// Runs `f`, asserting it finishes within [`time_bound`].
pub fn timed<T>(f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let out = f();
    let bound = time_bound();
    assert!(t.elapsed() < bound, "took {:?} (bound {bound:?})", t.elapsed());
    out
}
