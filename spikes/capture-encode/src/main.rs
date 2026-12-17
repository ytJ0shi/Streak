//! Spike A: WGC -> D3D11 VideoProcessor (BGRA->NV12) -> FFmpeg *_amf (D3D11VA, zero-copy) -> MP4.
mod capture;
mod d3d;
mod enc;

use anyhow::Result;
use clap::Parser;
use std::sync::atomic::Ordering;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::Interface;

#[derive(Parser)]
struct Args {
    /// constant output fps
    #[arg(long, default_value_t = 60)]
    fps: u32,
    /// recording length in seconds
    #[arg(long, default_value_t = 30)]
    seconds: u32,
    /// hevc_amf | h264_amf | av1_amf
    #[arg(long, default_value = "hevc_amf")]
    codec: String,
    /// target bitrate in Mbit/s
    #[arg(long, default_value_t = 20.0)]
    bitrate: f64,
    /// AMF rate control: vbr_peak | vbr_latency | qvbr | hqvbr | cbr ...
    #[arg(long, default_value = "vbr_peak")]
    rc: String,
    /// AMF quality preset: speed | balanced | quality
    #[arg(long, default_value = "speed")]
    quality: String,
    /// AMF usage: lowlatency | ultralowlatency | transcoding | webcam
    #[arg(long, default_value = "lowlatency")]
    usage: String,
    /// output size (default: native monitor size), e.g. 1280x720
    #[arg(long)]
    size: Option<String>,
    #[arg(long)]
    cursor: bool,
    /// keep the yellow capture border (default: try to disable it)
    #[arg(long)]
    border: bool,
    #[arg(long, default_value = "out/capture.mp4")]
    out: String,
}

fn ft(f: FILETIME) -> f64 {
    (((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64) as f64 / 1e7
}

fn cpu_seconds() -> f64 {
    unsafe {
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        ft(k) + ft(u)
    }
}

fn mem_mb() -> (f64, f64) {
    unsafe {
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        m.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb);
        (
            m.WorkingSetSize as f64 / 1048576.0,
            m.PeakWorkingSetSize as f64 / 1048576.0,
        )
    }
}

/// High-resolution waitable timer: sleeps until `deadline` without busy-waiting.
struct Sleeper(HANDLE);
impl Sleeper {
    fn new() -> Self {
        Self(unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .unwrap()
        })
    }
    fn until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline <= now {
            return;
        }
        let due = -((deadline - now).as_nanos() as i64 / 100);
        unsafe {
            let _ = SetWaitableTimer(self.0, &due, 0, None, None, false);
            WaitForSingleObject(self.0, INFINITE);
        }
    }
}
impl Drop for Sleeper {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn main() -> Result<()> {
    let a = Args::parse();
    std::fs::create_dir_all(
        std::path::Path::new(&a.out)
            .parent()
            .unwrap_or(".".as_ref()),
    )?;
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };

    let gpu = d3d::create_gpu()?;
    let (sw, sh) = gpu.monitor_size;
    let (ow, oh) = match &a.size {
        Some(s) => {
            let (w, h) = s.split_once('x').expect("size WxH");
            (w.parse::<u32>()?, h.parse::<u32>()?)
        }
        None => (sw, sh),
    };
    println!(
        "GPU: {} | monitor {sw}x{sh} -> encode {ow}x{oh} @ {} fps | {} {:.1} Mbit/s rc={} q={} usage={}",
        gpu.adapter_name, a.fps, a.codec, a.bitrate, a.rc, a.quality, a.usage
    );

    let mut conv = d3d::Converter::new(&gpu, (sw, sh), (ow, oh), a.fps)?;
    let enc = enc::Encoder::new(
        &gpu.device,
        &enc::EncConfig {
            codec: a.codec.clone(),
            width: ow as i32,
            height: oh as i32,
            fps: a.fps as i32,
            bitrate: (a.bitrate * 1e6) as i64,
            rc: a.rc.clone(),
            quality: a.quality.clone(),
            usage: a.usage.clone(),
            out_path: a.out.clone(),
        },
    )?;
    let cap = capture::Capture::start(&gpu, a.cursor, a.border)?;
    println!("capture started, border disabled: {}", cap.border_disabled);

    let (tx, rx) = sync_channel::<enc::SendFrame>(6);
    // frames must be allocated on this thread (encoder owns the pool); keep a cloned pool handle
    let mut pool = enc.frames.clone();
    let handle = enc::run(enc, rx);

    // wait for first captured frame
    let wait = Instant::now();
    while cap.take().is_none() {
        if wait.elapsed() > Duration::from_secs(5) {
            anyhow::bail!("no frame captured within 5 s");
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let period = Duration::from_secs_f64(1.0 / a.fps as f64);
    let total = a.seconds as u64 * a.fps as u64;
    let sleeper = Sleeper::new();
    let (mut emitted, mut dup, mut skipped, mut pool_miss, mut late) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let cpu0 = cpu_seconds();
    let t0 = Instant::now();
    let mut n: u64 = 0;
    while n < total {
        let deadline = t0 + period * n as u32;
        sleeper.until(deadline);
        // if we overslept by >= 1 period, skip ahead to the current tick (those ticks are dropped)
        let cur = (t0.elapsed().as_secs_f64() / period.as_secs_f64()) as u64;
        if cur > n {
            skipped += cur - n;
            late += 1;
            n = cur;
            if n >= total {
                break;
            }
        }
        let Some((_frame, tex, fresh)) = cap.take() else {
            n += 1;
            continue;
        };
        if !fresh {
            dup += 1;
        }
        match enc::alloc_frame(&mut pool, ow as i32, oh as i32) {
            Ok((mut f, t, idx)) => {
                let dst = unsafe {
                    windows::Win32::Graphics::Direct3D11::ID3D11Texture2D::from_raw_borrowed(&t)
                        .unwrap()
                };
                conv.convert(&tex, dst, idx)?;
                f.set_pts(n as i64);
                if tx.send(enc::SendFrame(f)).is_err() {
                    break;
                }
                emitted += 1;
            }
            Err(_) => {
                pool_miss += 1;
                skipped += 1;
            }
        }
        n += 1;
    }
    let wall = t0.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;
    let (ws, peak) = mem_mb();
    cap.stop();
    drop(tx);
    let r = handle.join().expect("encoder thread")?;
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    println!("--- result ---");
    println!(
        "wall {wall:.2}s | process CPU {cpu:.2}s = {:.1}% of one core ({:.2}% of {cores} logical)",
        cpu / wall * 100.0,
        cpu / wall * 100.0 / cores as f64
    );
    println!("working set {ws:.0} MB (peak {peak:.0} MB)");
    println!(
        "ticks {total} | emitted {emitted} | duplicated(no new capture) {dup} | dropped/skipped {skipped} (late wakeups {late}, pool exhausted {pool_miss})"
    );
    println!(
        "WGC frames arrived {} | superseded before use {} (expected > 0 when capture rate > output fps)",
        cap.stats.arrived.load(Ordering::Relaxed),
        cap.stats.superseded.load(Ordering::Relaxed)
    );
    println!(
        "packets {} | keyframes {} | {:.2} MB | avg {:.2} Mbit/s",
        r.packets,
        r.keyframes,
        r.bytes as f64 / 1048576.0,
        r.bytes as f64 * 8.0 / wall / 1e6
    );
    println!("output: {}", a.out);
    Ok(())
}
