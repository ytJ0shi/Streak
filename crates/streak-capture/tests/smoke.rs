//! Needs a desktop session and a GPU: `cargo test -p streak-capture -- --ignored`.
use std::time::Duration;
use streak_capture::{CaptureConfig, CaptureSession, enumerate_monitors};

#[test]
#[ignore = "requires a display"]
fn standalone_capture_delivers_paced_frames() {
    assert!(!enumerate_monitors().unwrap().is_empty());
    let mut s = CaptureSession::start(CaptureConfig {
        fps: 30,
        ..Default::default()
    })
    .unwrap();
    let mut last: Option<(u64, i64)> = None;
    for _ in 0..30 {
        let f = s.recv_frame(Duration::from_secs(2)).expect("frame");
        if let Some((i, t)) = last {
            assert!(f.index > i && f.ts_us > t);
        }
        last = Some((f.index, f.ts_us));
    }
    s.stop();
    assert!(s.error().is_none());
}
