use std::sync::Mutex;

pub const SR: u64 = 48_000;

pub fn qpc_100ns() -> u64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c as u128 * 10_000_000 / f as u128) as u64
}

/// Interleaved stereo f32 timeline indexed by absolute frame since t0. Summing = mixing.
#[derive(Default)]
pub struct Timeline {
    data: Mutex<Vec<f32>>,
}

impl Timeline {
    pub fn add_at(&self, frame: u64, samples: &[f32]) {
        let start = frame as usize * 2;
        let mut d = self.data.lock().unwrap();
        if d.len() < start + samples.len() {
            d.resize(start + samples.len() + 48_000 * 2, 0.0);
        }
        for (o, s) in d[start..].iter_mut().zip(samples) {
            *o += *s;
        }
    }
    pub fn snapshot(&self, frames: usize) -> Vec<f32> {
        let mut d = self.data.lock().unwrap().clone();
        d.resize(frames * 2, 0.0);
        d
    }
}
