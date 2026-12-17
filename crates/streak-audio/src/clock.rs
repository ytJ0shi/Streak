//! Shared monotonic clock, identical to `streak-capture`'s (QPC in microseconds) so audio and video
//! timestamps are directly comparable.
use std::sync::OnceLock;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

fn frequency() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: plain out-parameter; cannot fail on Windows >= XP.
        let ok = unsafe { QueryPerformanceFrequency(&mut f) }.is_ok();
        if ok && f > 0 { f } else { 10_000_000 }
    })
}

/// Microseconds on the QPC timeline (same timeline WGC's `SystemRelativeTime` uses).
pub fn now_us() -> i64 {
    let mut c = 0i64;
    // SAFETY: plain out-parameter.
    let _ = unsafe { QueryPerformanceCounter(&mut c) };
    ((c as i128 * 1_000_000) / frequency() as i128) as i64
}
