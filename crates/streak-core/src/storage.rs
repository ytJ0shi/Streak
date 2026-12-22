//! Replay-buffer storage backends: RAM/disk policy and the circular disk ring file.

use crate::config::Config;
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Where new packet payloads go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backend {
    #[default]
    Ram,
    Disk,
}

/// Static storage parameters of a buffer.
#[derive(Debug, Clone)]
pub struct StorageSetup {
    /// Folder of the ring file (created, hidden).
    pub buffer_dir: PathBuf,
    pub ram_limit_bytes: u64,
    pub min_free_ram_bytes: u64,
}

impl StorageSetup {
    /// Derives the setup from the config (`storage.buffer_dir`, default `<clips dir>\.buffer`).
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            buffer_dir: cfg
                .storage
                .buffer_dir
                .clone()
                .unwrap_or_else(|| cfg.resolved_clips_dir().join(".buffer")),
            ram_limit_bytes: u64::from(cfg.ram_limit_mb) << 20,
            min_free_ram_bytes: u64::from(cfg.min_free_ram_mb) << 20,
        }
    }
}

/// Decides between RAM and disk with hysteresis.
pub struct StoragePolicy {
    pub ram_limit: u64,
    pub min_free: u64,
    /// Extra free RAM (on top of `min_free`) required before returning to RAM.
    pub resume_extra_free: u64,
    /// Buffer need must be below `ram_limit * resume_fraction` to return to RAM.
    pub resume_fraction: f64,
    /// Minimum time on disk before returning to RAM.
    pub min_dwell: Duration,
    free_ram: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
    last_switch: Option<Instant>,
}

impl std::fmt::Debug for StoragePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoragePolicy")
            .field("ram_limit", &self.ram_limit)
            .field("min_free", &self.min_free)
            .finish_non_exhaustive()
    }
}

impl StoragePolicy {
    pub fn new(ram_limit: u64, min_free: u64) -> Self {
        Self::with_free_ram(
            ram_limit,
            min_free,
            Arc::new(crate::sysinfo::available_ram_bytes),
        )
    }

    /// Uses a custom free-RAM provider (tests).
    pub fn with_free_ram(
        ram_limit: u64,
        min_free: u64,
        free_ram: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
    ) -> Self {
        Self {
            ram_limit,
            min_free,
            resume_extra_free: 1 << 30,
            resume_fraction: 0.8,
            min_dwell: Duration::from_secs(30),
            free_ram,
            last_switch: None,
        }
    }

    /// Returns the backend switch to perform, with a human-readable reason, if any.
    /// `need` is the RAM the buffer would occupy (max of current size and projection).
    pub fn decide(
        &mut self,
        current: Backend,
        need: u64,
        now: Instant,
    ) -> Option<(Backend, String)> {
        let free = (self.free_ram)();
        let decision = match current {
            Backend::Ram => if need > self.ram_limit {
                Some(format!(
                    "buffer needs {} MB > RAM limit {} MB",
                    need >> 20,
                    self.ram_limit >> 20
                ))
            } else if let Some(f) = free.filter(|f| *f < self.min_free) {
                Some(format!(
                    "free RAM {} MB < minimum {} MB",
                    f >> 20,
                    self.min_free >> 20
                ))
            } else {
                None
            }
            .map(|r| (Backend::Disk, r)),
            Backend::Disk => {
                let dwelled = self
                    .last_switch
                    .is_none_or(|t| now.duration_since(t) >= self.min_dwell);
                let free_ok = free.is_none_or(|f| f > self.min_free + self.resume_extra_free);
                let need_ok = (need as f64) < self.ram_limit as f64 * self.resume_fraction;
                if dwelled && free_ok && need_ok {
                    Some((
                        Backend::Ram,
                        format!(
                            "free RAM {} MB, need {} MB: back to RAM",
                            free.unwrap_or(u64::MAX) >> 20,
                            need >> 20
                        ),
                    ))
                } else {
                    None
                }
            }
        };
        if decision.is_some() {
            self.last_switch = Some(now);
        }
        decision
    }
}

#[derive(Debug)]
struct Alloc {
    seq: u64,
    off: u64,
    len: u64,
    evicted: bool,
    written: bool,
}

/// Circular byte ring backed by a file. Allocation is FIFO by packet sequence number;
/// space is reclaimed from the tail once the oldest allocations are written and evicted.
#[derive(Debug)]
pub struct Ring {
    file: Arc<File>,
    path: PathBuf,
    cap: u64,
    allocs: VecDeque<Alloc>,
}

impl Ring {
    /// Creates (truncating) the ring file in `dir` with `cap` bytes preallocated.
    pub fn create(dir: &Path, cap: u64) -> Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
        let path = dir.join(RING_FILE_NAME);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        file.set_len(cap)?;
        Ok(Self {
            file: Arc::new(file),
            path,
            cap,
            allocs: VecDeque::new(),
        })
    }

    pub fn capacity(&self) -> u64 {
        self.cap
    }

    pub fn file(&self) -> Arc<File> {
        self.file.clone()
    }

    pub fn live_bytes(&self) -> u64 {
        self.allocs.iter().map(|a| a.len).sum()
    }

    /// Reserves `len` bytes for packet `seq`. `None` if the ring is full behind the tail
    /// (retry after space is freed). Grows the file when appending past the end.
    pub fn alloc(&mut self, seq: u64, len: u64) -> Option<u64> {
        let len = len.max(1);
        let off = match (self.allocs.front(), self.allocs.back()) {
            (Some(front), Some(back)) => {
                let head = back.off + back.len;
                if back.off >= front.off {
                    if head + len <= self.cap {
                        head
                    } else if len <= front.off {
                        0 // wrap
                    } else {
                        let new_cap = (head + len).max(self.cap + self.cap / 4);
                        self.file.set_len(new_cap).ok()?;
                        self.cap = new_cap;
                        head
                    }
                } else if head + len <= front.off {
                    head
                } else {
                    return None;
                }
            }
            _ => {
                if len > self.cap {
                    self.file.set_len(len).ok()?;
                    self.cap = len;
                }
                0
            }
        };
        self.allocs.push_back(Alloc {
            seq,
            off,
            len,
            evicted: false,
            written: false,
        });
        Some(off)
    }

    /// The newest slot of packet `seq`. There can be an older, abandoned one (already evicted) if the
    /// buffer switched to RAM and back while the packet was being written.
    fn find(&mut self, seq: u64) -> Option<&mut Alloc> {
        let i = self.allocs.partition_point(|a| a.seq <= seq).checked_sub(1)?;
        self.allocs.get_mut(i).filter(|a| a.seq == seq)
    }

    pub fn mark_written(&mut self, seq: u64) {
        if let Some(a) = self.find(seq) {
            a.written = true;
        }
    }

    pub fn mark_evicted(&mut self, seq: u64) {
        if self.allocs.is_empty() {
            return;
        }
        if let Some(a) = self.find(seq) {
            a.evicted = true;
        }
    }

    /// Releases the leading run of evicted+written allocations. Do not call while a reader
    /// may still be reading regions that were evicted after it took its snapshot.
    pub fn drain(&mut self) {
        while self.allocs.front().is_some_and(|a| a.evicted && a.written) {
            self.allocs.pop_front();
        }
    }
}

pub const RING_FILE_NAME: &str = "streak-buffer.ring";

impl Drop for Ring {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Creates the buffer dir (hidden), removing a stale ring file from a previous run.
pub fn prepare_buffer_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let _ = std::fs::remove_file(dir.join(RING_FILE_NAME));
    set_hidden(dir);
    Ok(())
}

fn set_hidden(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW,
    };
    use windows::core::PCWSTR;
    let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `w` is a NUL-terminated wide string.
    unsafe {
        let _ = SetFileAttributesW(
            PCWSTR(w.as_ptr()),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_DIRECTORY,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn policy(free: &Arc<AtomicU64>) -> StoragePolicy {
        let f = free.clone();
        let mut p = StoragePolicy::with_free_ram(
            1500 << 20,
            3000 << 20,
            Arc::new(move || Some(f.load(Ordering::Relaxed) << 20)),
        );
        p.min_dwell = Duration::ZERO;
        p
    }

    #[test]
    fn policy_switches_and_hysteresis() {
        let free = Arc::new(AtomicU64::new(8000));
        let mut p = policy(&free);
        let t = Instant::now();
        // plenty of RAM, small buffer: stay
        assert!(p.decide(Backend::Ram, 500 << 20, t).is_none());
        // need exceeds limit
        let (b, why) = p.decide(Backend::Ram, 1600 << 20, t).unwrap();
        assert_eq!(b, Backend::Disk);
        assert!(why.contains("RAM limit"), "{why}");
        // free RAM drops
        free.store(2900, Ordering::Relaxed);
        let (b, why) = p.decide(Backend::Ram, 100 << 20, t).unwrap();
        assert_eq!(b, Backend::Disk);
        assert!(why.contains("free RAM"), "{why}");
        // on disk: just above min_free is not enough (hysteresis +1 GB)
        free.store(3500, Ordering::Relaxed);
        assert!(p.decide(Backend::Disk, 100 << 20, t).is_none());
        // enough free but need within 80..100% of limit: stay
        free.store(5000, Ordering::Relaxed);
        assert!(p.decide(Backend::Disk, 1300 << 20, t).is_none());
        // both fine: back
        let (b, _) = p.decide(Backend::Disk, 1000 << 20, t).unwrap();
        assert_eq!(b, Backend::Ram);
    }

    #[test]
    fn policy_dwell_time() {
        let free = Arc::new(AtomicU64::new(8000));
        let mut p = policy(&free);
        p.min_dwell = Duration::from_secs(30);
        let t = Instant::now();
        assert!(p.decide(Backend::Ram, 2000 << 20, t).is_some());
        assert!(
            p.decide(Backend::Disk, 100 << 20, t + Duration::from_secs(5))
                .is_none()
        );
        assert!(
            p.decide(Backend::Disk, 100 << 20, t + Duration::from_secs(31))
                .is_some()
        );
    }

    #[test]
    fn ring_alloc_wrap_and_grow() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = Ring::create(dir.path(), 100).unwrap();
        assert_eq!(r.alloc(0, 40), Some(0));
        assert_eq!(r.alloc(1, 40), Some(40));
        // no room at end (20 left), none at front yet -> grows
        assert_eq!(r.alloc(2, 40), Some(80));
        assert!(r.capacity() >= 120);
        for s in 0..2 {
            r.mark_written(s);
            r.mark_evicted(s);
        }
        r.drain();
        // front now at 80; 80 bytes free at the start -> wrap
        assert_eq!(r.alloc(3, 70), Some(0));
    }

    #[test]
    fn ring_wraps_to_start() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = Ring::create(dir.path(), 100).unwrap();
        assert_eq!(r.alloc(0, 50), Some(0));
        assert_eq!(r.alloc(1, 40), Some(50));
        r.mark_written(0);
        r.mark_evicted(0);
        r.mark_written(1);
        r.drain();
        assert_eq!(r.live_bytes(), 40);
        assert_eq!(r.alloc(2, 30), Some(0)); // wrapped: 90+30 > 100, 30 <= front.off (50)
        assert_eq!(r.alloc(3, 10), Some(30));
        assert_eq!(r.alloc(4, 20), None); // 40+20 > front.off (50)
        r.mark_written(2);
        r.mark_written(3);
        r.mark_evicted(1);
        r.drain();
        assert_eq!(r.alloc(4, 20), Some(40));
    }
}
