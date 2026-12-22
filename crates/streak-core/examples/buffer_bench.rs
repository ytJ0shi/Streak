//! Measures push throughput and process CPU time for RAM vs disk buffering at 40 Mbit/s.
//! Run: cargo run --release -p streak-core --example buffer_bench

use bytes::Bytes;
use std::time::{Duration, Instant};
use streak_core::buffer::ReplayBuffer;
use streak_core::packet::{MediaKind, Packet, Rational, StreamInfo};
use streak_core::storage::{Backend, StoragePolicy, StorageSetup};

fn cpu_time() -> Duration {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: valid out pointers.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).unwrap() };
    let t = |f: FILETIME| ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) * 100;
    Duration::from_nanos(t(k) + t(u))
}

fn run(b: &ReplayBuffer, secs: i64) -> (Duration, Duration) {
    // 60 fps video at 40 Mbit/s = ~83 KB/frame average (keyframe every 2 s is 6x).
    let payload = vec![0xA5u8; 600_000];
    let cpu0 = cpu_time();
    let t0 = Instant::now();
    for i in 0..secs * 60 {
        let key = i % 120 == 0;
        let len = if key { 600_000 } else { 70_000 };
        b.push(Packet {
            stream: 0,
            pts: i,
            dts: i,
            duration: 1,
            ts_us: i * 16_667,
            keyframe: key,
            data: Bytes::copy_from_slice(&payload[..len]),
        });
    }
    (t0.elapsed(), cpu_time() - cpu0)
}

fn main() {
    let dir = std::env::temp_dir().join("streak-bench");
    for backend in [Backend::Ram, Backend::Disk] {
        let b = ReplayBuffer::with_storage_policy(
            Duration::from_secs(60),
            StorageSetup {
                buffer_dir: dir.join(".buffer"),
                ram_limit_bytes: 8 << 30,
                min_free_ram_bytes: 0,
            },
            StoragePolicy::new(8 << 30, 0),
        )
        .unwrap();
        b.set_streams(vec![StreamInfo {
            index: 0,
            kind: MediaKind::Video,
            codec_name: "hevc".into(),
            time_base: Rational { num: 1, den: 60 },
            extradata: Bytes::new(),
            bit_rate: 40_000_000,
            width: 1920,
            height: 1080,
            frame_rate: Rational { num: 60, den: 1 },
            sample_rate: 0,
            channels: 0,
            title: None,
            layer: None,
        }]);
        b.force_backend(backend);
        let secs = 180; // of media time, pushed as fast as possible
        let (wall, cpu) = run(&b, secs);
        std::thread::sleep(Duration::from_millis(500));
        let st = b.stats();
        let mb = secs as f64 * 5.0;
        // CPU time per second of media, as % of one core at real-time pacing
        println!(
            "{backend:?}: pushed {mb:.0} MB in {:.2} s wall ({:.0} MB/s), cpu {:.2} s = {:.2} % of a core at real-time rate; final {:?}",
            wall.as_secs_f64(),
            mb / wall.as_secs_f64(),
            cpu.as_secs_f64(),
            cpu.as_secs_f64() / secs as f64 * 100.0,
            st
        );
        let t = Instant::now();
        let s = b.snapshot(Duration::from_secs(30)).unwrap();
        println!(
            "  snapshot 30 s: {} packets, {:.0} ms",
            s.packets.len(),
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}
