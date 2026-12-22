//! Thread-safe replay buffer of encoded packets with RAM and disk payload storage.
//!
//! Packet metadata always lives in memory. Payload bytes live in RAM (`Bytes`) or in a
//! circular spill file (see [`crate::storage`]). Eviction works on whole video GOPs so the
//! retained history always starts at a video keyframe. Audio packets older than the first
//! retained keyframe are dropped with it.
//!
//! Overlay layer streams ([`StreamInfo::layer`]) are not video for any of this. Only the layer
//! GOP that is running at a cut is retained and included, so the overlay exists from the start.
//!
//! # Storage switching
//! Create with [`ReplayBuffer::with_storage`] and call [`ReplayBuffer::maintain`] every ~2 s
//! (any thread). It evaluates the [`StoragePolicy`] and migrates live: new packets go to
//! disk immediately, existing RAM payloads are written by a background thread and freed as
//! they land. `push` never performs I/O; `snapshot` reads disk payloads on the caller thread.
//! [`ReplayBuffer::new`] keeps the old RAM-only behaviour with a hard byte cap.

use crate::packet::{MediaKind, Packet, StreamInfo};
use crate::storage::{Backend, Ring, StoragePolicy, StorageSetup, prepare_buffer_dir};
use bytes::Bytes;
use std::collections::VecDeque;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A cut of the buffer ready for muxing.
#[derive(Debug, Clone)]
pub struct ClipData {
    pub streams: Vec<StreamInfo>,
    /// Packets of all streams in push order, starting at a video keyframe.
    pub packets: Vec<Packet>,
}

/// Snapshot of buffer occupancy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufferStats {
    pub duration: Duration,
    /// Total payload bytes (RAM + disk).
    pub bytes: usize,
    pub packets: usize,
    /// Payload bytes currently held in RAM (includes payloads still waiting to be written).
    pub ram_bytes: usize,
    /// Payload bytes resident only in the disk ring.
    pub disk_bytes: usize,
    pub backend: Backend,
}

#[derive(Debug, Clone, Copy)]
struct KeyEntry {
    /// Absolute sequence number of the keyframe packet.
    seq: u64,
    ts_us: i64,
}

#[derive(Debug)]
enum Payload {
    /// In RAM, not scheduled for disk.
    Ram(Bytes),
    /// In RAM, waiting for (or in the middle of) the background write.
    Queued(Bytes),
    /// Only in the ring file at this offset.
    Disk(u64),
}

#[derive(Debug)]
struct Entry {
    stream: u32,
    pts: i64,
    dts: i64,
    duration: i64,
    ts_us: i64,
    keyframe: bool,
    len: usize,
    payload: Payload,
}

/// Upper bound on buffered bytes while spilling to disk (safety net only).
const DISK_MAX_BYTES: usize = 16 << 30;

/// A layer keyframe older than this before a cut does not belong to the GOP running at the cut
/// (layer GOPs are about 0.5 s).
const LAYER_GOP_MAX_US: i64 = 2_000_000;

#[derive(Debug, Clone, Copy)]
struct LayerKey {
    stream: u32,
    seq: u64,
    ts_us: i64,
}

#[derive(Debug)]
struct Inner {
    max_duration_us: i64,
    max_bytes: usize,
    streams: Vec<StreamInfo>,
    /// Stream indices carrying video.
    video_streams: Vec<u32>,
    /// Stream indices of overlay layers.
    layer_streams: Vec<u32>,
    /// Keyframes of the layer streams, in push order.
    layer_keys: VecDeque<LayerKey>,
    entries: VecDeque<Entry>,
    /// Sequence number of `entries[0]`. Never reset, so sequence numbers are unique.
    base_seq: u64,
    keyframes: VecDeque<KeyEntry>,
    bytes: usize,
    ram_bytes: usize,
    disk_bytes: usize,
    newest_ts_us: i64,
    mode: Backend,
    ring: Option<Ring>,
    /// Next sequence number the writer thread inspects.
    write_seq: u64,
    /// Snapshots currently reading the ring; freed ring space is not reused meanwhile.
    pins: usize,
    stop: bool,
}

impl Inner {
    fn has_video(&self) -> bool {
        !self.video_streams.is_empty()
    }

    fn is_video(&self, stream: u32) -> bool {
        self.video_streams.contains(&stream)
    }

    /// Sequence number up to which packets may be dropped when `kf` is the first retained
    /// keyframe: stops early to keep the layer GOP running at `kf`.
    fn evict_end(&self, kf: KeyEntry) -> u64 {
        let mut latest: Vec<(u32, u64)> = Vec::new();
        for k in self.layer_keys.iter().take_while(|k| k.ts_us <= kf.ts_us) {
            latest.retain(|(s, _)| *s != k.stream);
            if kf.ts_us - k.ts_us <= LAYER_GOP_MAX_US {
                latest.push((k.stream, k.seq));
            }
        }
        latest.iter().fold(kf.seq, |end, (_, seq)| end.min(*seq))
    }

    fn pop_front(&mut self) {
        if let Some(e) = self.entries.pop_front() {
            let seq = self.base_seq;
            self.bytes -= e.len;
            match e.payload {
                Payload::Disk(_) => self.disk_bytes -= e.len,
                _ => self.ram_bytes -= e.len,
            }
            if let Some(r) = &mut self.ring {
                r.mark_evicted(seq);
            }
            self.base_seq += 1;
        }
    }

    fn drain_ring(&mut self) {
        if self.pins == 0
            && let Some(r) = &mut self.ring
        {
            r.drain();
        }
    }

    /// Drops the oldest GOP: everything pushed before the second keyframe.
    /// Requires at least two keyframes; trailing older audio is trimmed afterwards.
    fn evict_gop(&mut self) {
        self.keyframes.pop_front();
        let Some(kf) = self.keyframes.front().copied() else {
            return;
        };
        let end = self.evict_end(kf);
        while self.base_seq < end {
            self.pop_front();
        }
    }

    /// Drops audio that precedes the first retained keyframe in time.
    fn trim_before_first_keyframe(&mut self) {
        let Some(kf) = self.keyframes.front().copied() else {
            return;
        };
        let end = self.evict_end(kf);
        while self.base_seq < end && self.entries.front().is_some_and(|p| p.ts_us < kf.ts_us) {
            self.pop_front();
        }
    }

    fn evict(&mut self) {
        if self.has_video() {
            // Drop packets that were pushed before the first keyframe ever arrived.
            self.trim_before_first_keyframe();
            while self.keyframes.len() >= 2 {
                let second = self.keyframes[1];
                let over_time = self.newest_ts_us - second.ts_us >= self.max_duration_us;
                if over_time || self.bytes > self.max_bytes {
                    self.evict_gop();
                } else {
                    break;
                }
            }
            self.trim_before_first_keyframe();
            // Layer keyframes that can no longer be part of any cut.
            let oldest = self
                .keyframes
                .front()
                .map_or(i64::MIN, |k| k.ts_us - LAYER_GOP_MAX_US);
            while self
                .layer_keys
                .front()
                .is_some_and(|k| k.seq < self.base_seq || k.ts_us < oldest)
            {
                self.layer_keys.pop_front();
            }
        } else {
            let cutoff = self.newest_ts_us - self.max_duration_us;
            while self.entries.front().is_some_and(|p| p.ts_us < cutoff) {
                self.pop_front();
            }
            while self.bytes > self.max_bytes && self.entries.len() > 1 {
                self.pop_front();
            }
        }
        self.drain_ring();
    }

    /// Estimated RAM the whole buffer would occupy.
    fn projected_bytes(&self) -> u64 {
        let bps: i64 = self.streams.iter().map(|s| s.bit_rate.max(0)).sum();
        let secs = (self.max_duration_us / 1_000_000).max(0) as u64;
        (self.bytes as u64).max(bps as u64 / 8 * secs)
    }

    fn switch_to_disk(&mut self) {
        if self.ring.is_none() {
            return;
        }
        self.mode = Backend::Disk;
        self.max_bytes = DISK_MAX_BYTES;
        for e in &mut self.entries {
            if let Payload::Ram(b) = &mut e.payload
                && e.len > 0
            {
                e.payload = Payload::Queued(std::mem::take(b));
            }
        }
        self.write_seq = self.base_seq;
    }

    fn switch_to_ram(&mut self, ram_max: usize) {
        self.mode = Backend::Ram;
        self.max_bytes = ram_max;
        // Anything not yet written simply stays in RAM.
        for e in &mut self.entries {
            if let Payload::Queued(b) = &mut e.payload {
                e.payload = Payload::Ram(std::mem::take(b));
            }
        }
    }

    /// Picks the next payload for the writer: allocates its ring slot.
    fn next_job(&mut self) -> Option<Job> {
        self.drain_ring();
        let ring = self.ring.as_mut()?;
        if self.write_seq < self.base_seq {
            self.write_seq = self.base_seq;
        }
        loop {
            let idx = (self.write_seq - self.base_seq) as usize;
            let e = self.entries.get(idx)?;
            if let Payload::Queued(b) = &e.payload {
                let seq = self.write_seq;
                let off = ring.alloc(seq, e.len as u64)?;
                let bytes = b.clone();
                self.write_seq += 1;
                return Some(Job {
                    seq,
                    off,
                    bytes,
                    file: ring.file(),
                });
            }
            self.write_seq += 1;
        }
    }

    fn finish_job(&mut self, job: &Job, ok: bool) {
        let mut on_disk = false;
        if job.seq >= self.base_seq {
            let idx = (job.seq - self.base_seq) as usize;
            if let Some(e) = self.entries.get_mut(idx)
                && let Payload::Queued(b) = &mut e.payload
            {
                if ok {
                    self.ram_bytes -= e.len;
                    self.disk_bytes += e.len;
                    e.payload = Payload::Disk(job.off);
                    on_disk = true;
                } else {
                    e.payload = Payload::Ram(std::mem::take(b));
                }
            }
        }
        if let Some(r) = &mut self.ring {
            r.mark_written(job.seq);
            // Nothing refers to the slot if the write failed, the packet was evicted meanwhile or
            // the buffer switched to RAM. Keeping it would block the ring for good.
            if !on_disk {
                r.mark_evicted(job.seq);
            }
        }
        self.drain_ring();
    }
}

struct Job {
    seq: u64,
    off: u64,
    bytes: Bytes,
    file: Arc<File>,
}

struct StorageCtx {
    setup: StorageSetup,
    policy: Mutex<StoragePolicy>,
    /// Ring size floor.
    min_ring_bytes: AtomicU64,
}

struct Shared {
    inner: Mutex<Inner>,
    cv: Condvar,
    storage: Option<StorageCtx>,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock cannot leave Inner inconsistent in a harmful way.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ram_max(&self) -> usize {
        self.storage.as_ref().map_or(usize::MAX, |s| {
            usize::try_from(s.setup.ram_limit_bytes / 4 * 5).unwrap_or(usize::MAX)
        })
    }
}

fn writer_loop(sh: &Shared) {
    let mut g = sh.lock();
    loop {
        if g.stop {
            return;
        }
        if let Some(job) = g.next_job() {
            drop(g);
            let ok = write_all_at(&job.file, &job.bytes, job.off);
            if let Err(e) = &ok {
                tracing::warn!("buffer spill write failed, keeping packet in RAM: {e}");
            }
            g = sh.lock();
            g.finish_job(&job, ok.is_ok());
        } else {
            g = sh
                .cv
                .wait_timeout(g, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

fn write_all_at(file: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_write(buf, off)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

fn read_exact_at(file: &File, mut buf: &mut [u8], mut off: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_read(buf, off)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        let rest = buf;
        buf = &mut rest[n..];
        off += n as u64;
    }
    Ok(())
}

/// Fills in disk-resident payloads, coalescing adjacent regions into single reads.
fn read_disk_payloads(
    file: &File,
    packets: &mut [Packet],
    reads: &[(usize, u64, usize)],
) -> std::io::Result<()> {
    const MAX_RUN: usize = 8 << 20;
    let mut i = 0;
    while i < reads.len() {
        let start = reads[i].1;
        let mut end = start + reads[i].2 as u64;
        let mut j = i + 1;
        while j < reads.len() && reads[j].1 == end && (end - start) as usize + reads[j].2 <= MAX_RUN
        {
            end += reads[j].2 as u64;
            j += 1;
        }
        let mut buf = vec![0u8; (end - start) as usize];
        read_exact_at(file, &mut buf, start)?;
        let all = Bytes::from(buf);
        for &(pi, off, len) in &reads[i..j] {
            let rel = (off - start) as usize;
            packets[pi].data = all.slice(rel..rel + len);
        }
        i = j;
    }
    Ok(())
}

/// Shared replay buffer. Wrap in `Arc` to share between the encoder and the save path.
pub struct ReplayBuffer {
    sh: Arc<Shared>,
}

impl std::fmt::Debug for ReplayBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplayBuffer").finish_non_exhaustive()
    }
}

impl ReplayBuffer {
    /// RAM-only buffer keeping at least `max_duration` of history, bounded by `max_bytes`.
    pub fn new(max_duration: Duration, max_bytes: usize) -> Self {
        Self::build(max_duration, max_bytes, None)
    }

    /// Buffer that lives in RAM up to `setup.ram_limit_bytes` while enough system RAM is
    /// free, and spills to a ring file in `setup.buffer_dir` otherwise.
    /// Call [`maintain`](Self::maintain) every ~2 s.
    pub fn with_storage(max_duration: Duration, setup: StorageSetup) -> anyhow::Result<Self> {
        let policy = StoragePolicy::new(setup.ram_limit_bytes, setup.min_free_ram_bytes);
        Self::with_storage_policy(max_duration, setup, policy)
    }

    /// Like [`with_storage`](Self::with_storage) with a custom policy (tests).
    pub fn with_storage_policy(
        max_duration: Duration,
        setup: StorageSetup,
        policy: StoragePolicy,
    ) -> anyhow::Result<Self> {
        prepare_buffer_dir(&setup.buffer_dir)?;
        let ram_max = usize::try_from(setup.ram_limit_bytes / 4 * 5).unwrap_or(usize::MAX);
        let ctx = StorageCtx {
            setup,
            policy: Mutex::new(policy),
            min_ring_bytes: AtomicU64::new(64 << 20),
        };
        let b = Self::build(max_duration, ram_max, Some(ctx));
        let sh = b.sh.clone();
        let h = std::thread::Builder::new()
            .name("buffer-spill".into())
            .spawn(move || writer_loop(&sh))?;
        *b.sh.writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
        Ok(b)
    }

    /// Overrides the minimum ring file size (default 64 MB). Mainly for tests.
    pub fn set_min_ring_bytes(&self, bytes: u64) {
        if let Some(st) = &self.sh.storage {
            st.min_ring_bytes.store(bytes, Ordering::Relaxed);
        }
    }

    fn build(max_duration: Duration, max_bytes: usize, storage: Option<StorageCtx>) -> Self {
        Self {
            sh: Arc::new(Shared {
                inner: Mutex::new(Inner {
                    max_duration_us: duration_us(max_duration),
                    max_bytes,
                    streams: Vec::new(),
                    video_streams: Vec::new(),
                    layer_streams: Vec::new(),
                    layer_keys: VecDeque::new(),
                    entries: VecDeque::new(),
                    base_seq: 0,
                    keyframes: VecDeque::new(),
                    bytes: 0,
                    ram_bytes: 0,
                    disk_bytes: 0,
                    newest_ts_us: i64::MIN,
                    mode: Backend::Ram,
                    ring: None,
                    write_seq: 0,
                    pins: 0,
                    stop: false,
                }),
                cv: Condvar::new(),
                storage,
                writer: Mutex::new(None),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.sh.lock()
    }

    /// Declares the streams. Call before pushing packets.
    pub fn set_streams(&self, streams: Vec<StreamInfo>) {
        let mut g = self.lock();
        g.video_streams = streams
            .iter()
            .filter(|s| s.kind == MediaKind::Video && s.layer.is_none())
            .map(|s| s.index)
            .collect();
        g.layer_streams = streams
            .iter()
            .filter(|s| s.layer.is_some())
            .map(|s| s.index)
            .collect();
        g.streams = streams;
    }

    pub fn streams(&self) -> Vec<StreamInfo> {
        self.lock().streams.clone()
    }

    /// Changes the retained duration and evicts immediately if needed.
    pub fn set_max_duration(&self, max_duration: Duration) {
        let mut g = self.lock();
        g.max_duration_us = duration_us(max_duration);
        g.evict();
    }

    /// Appends a packet (amortized O(1), never does I/O) and evicts old history.
    pub fn push(&self, packet: Packet) {
        let mut g = self.lock();
        if g.is_video(packet.stream) && packet.keyframe {
            let seq = g.base_seq + g.entries.len() as u64;
            g.keyframes.push_back(KeyEntry {
                seq,
                ts_us: packet.ts_us,
            });
        }
        if packet.keyframe && g.layer_streams.contains(&packet.stream) {
            let seq = g.base_seq + g.entries.len() as u64;
            g.layer_keys.push_back(LayerKey {
                stream: packet.stream,
                seq,
                ts_us: packet.ts_us,
            });
        }
        g.newest_ts_us = g.newest_ts_us.max(packet.ts_us);
        let len = packet.data.len();
        g.bytes += len;
        g.ram_bytes += len;
        let spill = g.mode == Backend::Disk && len > 0;
        let payload = if spill {
            Payload::Queued(packet.data)
        } else {
            Payload::Ram(packet.data)
        };
        g.entries.push_back(Entry {
            stream: packet.stream,
            pts: packet.pts,
            dts: packet.dts,
            duration: packet.duration,
            ts_us: packet.ts_us,
            keyframe: packet.keyframe,
            len,
            payload,
        });
        g.evict();
        drop(g);
        if spill {
            self.sh.cv.notify_one();
        }
    }

    /// Removes all packets (streams are kept).
    pub fn clear(&self) {
        let mut g = self.lock();
        while !g.entries.is_empty() {
            g.pop_front();
        }
        g.keyframes.clear();
        g.layer_keys.clear();
        g.newest_ts_us = i64::MIN;
        g.drain_ring();
    }

    /// Cuts the last `last` of history, starting at a video keyframe.
    ///
    /// Starts at the latest keyframe at or before `newest - last`, or the oldest keyframe
    /// if there is not enough history. Returns `None` if no keyframe has been buffered
    /// (or the disk ring could not be read). Disk payloads are read on the calling thread.
    pub fn snapshot(&self, last: Duration) -> Option<ClipData> {
        self.snapshot_inner(None, None, last)
    }

    /// Like [`snapshot`](Self::snapshot) but for the time range `[start_us, end_us]`: starts at the latest
    /// keyframe at or before `start_us` (or the oldest one) and drops packets after `end_us`.
    pub fn snapshot_range(&self, start_us: i64, end_us: i64) -> Option<ClipData> {
        self.snapshot_inner(Some(start_us), Some(end_us), Duration::ZERO)
    }

    fn snapshot_inner(
        &self,
        start_us: Option<i64>,
        end_us: Option<i64>,
        last: Duration,
    ) -> Option<ClipData> {
        let mut g = self.lock();
        let first = g.keyframes.front()?;
        let target = start_us.unwrap_or_else(|| g.newest_ts_us.saturating_sub(duration_us(last)));
        let idx = g.keyframes.partition_point(|k| k.ts_us <= target);
        let kf = if idx == 0 {
            *first
        } else {
            g.keyframes[idx - 1]
        };
        let mut packets: Vec<Packet> = Vec::new();
        let mut reads: Vec<(usize, u64, usize)> = Vec::new();
        let in_range = |e: &Entry| end_us.is_none_or(|end| e.ts_us <= end);
        // A clip carries only the newest layer that has packets in it.
        let layer = g
            .entries
            .iter()
            .filter(|e| e.ts_us >= kf.ts_us && in_range(e) && g.layer_streams.contains(&e.stream))
            .map(|e| e.stream)
            .max();
        // Where that layer starts: the keyframe of the GOP running at the cut, if there is one.
        let layer_start = g
            .layer_keys
            .iter()
            .rev()
            .find(|k| Some(k.stream) == layer && k.ts_us <= kf.ts_us)
            .filter(|k| kf.ts_us - k.ts_us <= LAYER_GOP_MAX_US)
            .map_or(kf.ts_us, |k| k.ts_us);
        // Not skipped by sequence number: audio of the keyframe's instant is usually pushed before the
        // video keyframe itself (encoder latency), so select purely by timestamp.
        for e in g.entries.iter().filter(|p| {
            if g.layer_streams.contains(&p.stream) {
                Some(p.stream) == layer && p.ts_us >= layer_start && in_range(p)
            } else {
                p.ts_us >= kf.ts_us && in_range(p)
            }
        }) {
            let data = match &e.payload {
                Payload::Ram(b) | Payload::Queued(b) => b.clone(),
                Payload::Disk(off) => {
                    reads.push((packets.len(), *off, e.len));
                    Bytes::new()
                }
            };
            packets.push(Packet {
                stream: e.stream,
                pts: e.pts,
                dts: e.dts,
                duration: e.duration,
                ts_us: e.ts_us,
                keyframe: e.keyframe,
                data,
            });
        }
        let mut streams = g.streams.clone();
        streams.retain(|s| s.layer.is_none() || Some(s.index) == layer);
        if reads.is_empty() {
            return Some(ClipData { streams, packets });
        }
        let file = g.ring.as_ref()?.file();
        g.pins += 1;
        drop(g);
        let res = read_disk_payloads(&file, &mut packets, &reads);
        {
            let mut g = self.lock();
            g.pins -= 1;
            g.drain_ring();
        }
        if let Err(e) = res {
            tracing::error!("reading buffered packets from disk failed: {e}");
            return None;
        }
        Some(ClipData { streams, packets })
    }

    /// True while any packet of `stream` is still buffered.
    pub fn has_packets(&self, stream: u32) -> bool {
        self.lock().entries.iter().any(|e| e.stream == stream)
    }

    pub fn stats(&self) -> BufferStats {
        let g = self.lock();
        let duration = match g.entries.front() {
            Some(front) => Duration::from_micros((g.newest_ts_us - front.ts_us).max(0) as u64),
            None => Duration::ZERO,
        };
        BufferStats {
            duration,
            bytes: g.bytes,
            packets: g.entries.len(),
            ram_bytes: g.ram_bytes,
            disk_bytes: g.disk_bytes,
            backend: g.mode,
        }
    }

    /// Current backend for new packets.
    pub fn backend(&self) -> Backend {
        self.lock().mode
    }

    /// Evaluates the storage policy and switches backend if needed. Cheap; call every ~2 s
    /// from any thread (e.g. the app's main loop). No-op for RAM-only buffers.
    pub fn maintain(&self) {
        let Some(st) = &self.sh.storage else { return };
        let (mode, need) = {
            let g = self.lock();
            (g.mode, g.projected_bytes())
        };
        let decision =
            st.policy
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .decide(mode, need, Instant::now());
        if let Some((to, reason)) = decision {
            tracing::info!("buffer storage: {mode:?} -> {to:?} ({reason})");
            self.switch(to);
        }
    }

    /// Forces a backend (bypasses the policy). Used by `maintain`, tests and tools.
    pub fn force_backend(&self, to: Backend) {
        if self.sh.storage.is_some() {
            self.switch(to);
        }
    }

    fn switch(&self, to: Backend) {
        let Some(st) = &self.sh.storage else { return };
        match to {
            Backend::Disk => {
                let (have_ring, est) = {
                    let g = self.lock();
                    let bps: i64 = g.streams.iter().map(|s| s.bit_rate.max(0)).sum();
                    let secs = (g.max_duration_us / 1_000_000).max(1) as u64;
                    let est = (bps as u64 / 8 * secs).max(g.bytes as u64);
                    (g.ring.is_some(), est + est / 5)
                };
                let ring = if have_ring {
                    None
                } else {
                    let floor = st.min_ring_bytes.load(Ordering::Relaxed);
                    match Ring::create(&st.setup.buffer_dir, est.max(floor)) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            tracing::error!(
                                "cannot create buffer ring file, staying in RAM: {e:#}"
                            );
                            return;
                        }
                    }
                };
                let mut g = self.lock();
                if g.ring.is_none() {
                    g.ring = ring;
                }
                g.switch_to_disk();
                drop(g);
                self.sh.cv.notify_all();
            }
            Backend::Ram => {
                let ram_max = self.sh.ram_max();
                self.lock().switch_to_ram(ram_max);
            }
        }
    }

    /// Stops the spill thread and deletes the ring file; the buffer keeps working in RAM.
    /// Also done on drop. Call on clean app shutdown.
    pub fn shutdown(&self) {
        {
            let mut g = self.lock();
            g.stop = true;
        }
        self.sh.cv.notify_all();
        if let Some(h) = self
            .sh
            .writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = h.join();
        }
        let mut g = self.lock();
        // Disk-only payloads would be lost; this is only called on shutdown.
        g.mode = Backend::Ram;
        g.ring = None;
    }
}

impl Drop for ReplayBuffer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn duration_us(d: Duration) -> i64 {
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::Rational;
    use bytes::Bytes;
    use std::sync::Arc;

    fn info(index: u32, kind: MediaKind) -> StreamInfo {
        StreamInfo {
            index,
            kind,
            codec_name: "x".into(),
            time_base: Rational { num: 1, den: 1000 },
            extradata: Bytes::new(),
            bit_rate: 0,
            width: 0,
            height: 0,
            frame_rate: Rational { num: 60, den: 1 },
            sample_rate: 0,
            channels: 0,
            title: None,
            layer: None,
        }
    }

    fn pkt(stream: u32, ts_ms: i64, key: bool, size: usize) -> Packet {
        Packet {
            stream,
            pts: ts_ms,
            dts: ts_ms,
            duration: 1,
            ts_us: ts_ms * 1000,
            keyframe: key,
            data: Bytes::from(vec![0u8; size]),
        }
    }

    /// 1 video frame per 100 ms, keyframe every `gop` frames.
    fn fill_video(buf: &ReplayBuffer, frames: i64, gop: i64, size: usize) {
        for i in 0..frames {
            buf.push(pkt(0, i * 100, i % gop == 0, size));
        }
    }

    fn video_buf(dur_s: u64, max_bytes: usize) -> ReplayBuffer {
        let b = ReplayBuffer::new(Duration::from_secs(dur_s), max_bytes);
        b.set_streams(vec![info(0, MediaKind::Video), info(1, MediaKind::Audio)]);
        b
    }

    #[test]
    fn empty_and_no_keyframe() {
        let b = video_buf(10, usize::MAX);
        assert!(b.snapshot(Duration::from_secs(5)).is_none());
        assert_eq!(b.stats(), BufferStats::default());
        b.push(pkt(0, 0, false, 10));
        b.push(pkt(1, 0, false, 10));
        assert!(b.snapshot(Duration::from_secs(5)).is_none());
    }

    #[test]
    fn evicts_by_duration_in_whole_gops() {
        let b = video_buf(10, usize::MAX);
        // 60 s of video, GOP = 2 s (20 frames).
        fill_video(&b, 600, 20, 100);
        let snap = b.snapshot(Duration::from_secs(1000)).unwrap();
        assert!(snap.packets[0].keyframe);
        let st = b.stats();
        // Newest = 59.9 s; at least 10 s kept, but < 10 s + one GOP.
        assert!(st.duration >= Duration::from_secs(10), "{:?}", st.duration);
        assert!(st.duration < Duration::from_secs(12), "{:?}", st.duration);
        assert_eq!(st.packets, snap.packets.len());
        assert_eq!(st.bytes, st.packets * 100);
    }

    #[test]
    fn evicts_by_bytes() {
        let b = video_buf(600, 5_000);
        fill_video(&b, 600, 20, 100); // 2 KB per GOP
        let st = b.stats();
        assert!(st.bytes <= 5_000 + 2_000, "{}", st.bytes);
        assert!(st.bytes > 0);
        let snap = b.snapshot(Duration::from_secs(1000)).unwrap();
        assert!(snap.packets[0].keyframe);
    }

    #[test]
    fn single_gop_never_evicted() {
        let b = video_buf(10, 10);
        fill_video(&b, 5, 100, 100);
        assert_eq!(b.stats().packets, 5);
    }

    #[test]
    fn snapshot_alignment() {
        let b = video_buf(600, usize::MAX);
        fill_video(&b, 600, 20, 10); // keyframes every 2 s, newest = 59.9 s
        // last = 5 s -> target 54.9 s -> keyframe at 54 s
        let s = b.snapshot(Duration::from_secs(5)).unwrap();
        assert_eq!(s.packets[0].ts_us, 54_000_000);
        assert!(s.packets[0].keyframe);
        assert_eq!(s.packets.len(), 60);
        // exact boundary
        let s = b.snapshot(Duration::from_millis(5_900)).unwrap();
        assert_eq!(s.packets[0].ts_us, 54_000_000);
        // not enough history -> oldest keyframe
        let s = b.snapshot(Duration::from_secs(10_000)).unwrap();
        assert_eq!(s.packets[0].ts_us, 0);
        assert_eq!(s.packets.len(), 600);
        assert_eq!(s.streams.len(), 2);
    }

    #[test]
    fn snapshot_range_bounds() {
        let b = video_buf(600, usize::MAX);
        fill_video(&b, 600, 20, 10); // keyframes every 2 s
        let s = b.snapshot_range(21_000_000, 30_000_000).unwrap();
        assert_eq!(s.packets[0].ts_us, 20_000_000);
        assert!(s.packets[0].keyframe);
        assert_eq!(s.packets.last().unwrap().ts_us, 30_000_000);
        // before the oldest keyframe -> oldest keyframe
        let s = b.snapshot_range(-5_000_000, 1_000_000).unwrap();
        assert_eq!(s.packets[0].ts_us, 0);
        assert_eq!(s.packets.last().unwrap().ts_us, 1_000_000);
    }

    #[test]
    fn multi_stream_cut() {
        let b = video_buf(600, usize::MAX);
        for i in 0..100i64 {
            b.push(pkt(0, i * 100, i % 20 == 0, 10));
            // audio every 20 ms slightly before the video frame in push order
            for j in 0..5 {
                b.push(pkt(1, i * 100 + j * 20, false, 4));
            }
        }
        let s = b.snapshot(Duration::from_secs(3)).unwrap();
        // newest ts = 9.98 s, target 6.98 s -> keyframe at 6 s
        assert_eq!(s.packets[0].ts_us, 6_000_000);
        assert!(s.packets.iter().all(|p| p.ts_us >= 6_000_000));
        let audio = s.packets.iter().filter(|p| p.stream == 1).count();
        assert_eq!(audio, 5 * 40);
    }

    #[test]
    fn audio_older_than_first_keyframe_evicted() {
        let b = video_buf(10, usize::MAX);
        for i in 0..400i64 {
            b.push(pkt(1, i * 100, false, 4));
            b.push(pkt(0, i * 100 + 1, i % 20 == 0, 10));
        }
        let s = b.snapshot(Duration::from_secs(1000)).unwrap();
        let first_kf = s.packets[0].ts_us;
        assert!(s.packets.iter().all(|p| p.ts_us >= first_kf));
        let st = b.stats();
        assert_eq!(st.packets, s.packets.len());
    }

    #[test]
    fn audio_only_time_eviction() {
        let b = ReplayBuffer::new(Duration::from_secs(5), usize::MAX);
        b.set_streams(vec![info(0, MediaKind::Audio)]);
        for i in 0..1000i64 {
            b.push(pkt(0, i * 20, true, 4));
        }
        let st = b.stats();
        assert!(st.duration <= Duration::from_secs(5));
        assert!(st.duration >= Duration::from_millis(4_900));
        assert!(b.snapshot(Duration::from_secs(1)).is_none());
    }

    #[test]
    fn set_max_duration_and_clear() {
        let b = video_buf(600, usize::MAX);
        fill_video(&b, 600, 20, 10);
        b.set_max_duration(Duration::from_secs(10));
        assert!(b.stats().duration < Duration::from_secs(12));
        b.clear();
        assert_eq!(b.stats(), BufferStats::default());
        assert!(b.snapshot(Duration::from_secs(1)).is_none());
        assert_eq!(b.streams().len(), 2);
        fill_video(&b, 50, 20, 10);
        assert_eq!(b.stats().packets, 50);
    }

    #[test]
    fn concurrent_push_snapshot() {
        let b = Arc::new(video_buf(5, 1 << 20));
        let producer = {
            let b = b.clone();
            std::thread::spawn(move || fill_video(&b, 20_000, 30, 200))
        };
        let consumers: Vec<_> = (0..3)
            .map(|_| {
                let b = b.clone();
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        if let Some(s) = b.snapshot(Duration::from_secs(2)) {
                            assert!(s.packets[0].keyframe);
                        }
                        let _ = b.stats();
                    }
                })
            })
            .collect();
        producer.join().unwrap();
        for c in consumers {
            c.join().unwrap();
        }
        assert!(b.stats().bytes <= (1 << 20) + 30 * 200);
    }
    // ---- overlay layer tests ----

    fn layer_info(index: u32) -> StreamInfo {
        StreamInfo {
            layer: Some(crate::packet::LayerPlacement {
                x: 0.0,
                y: 0.0,
                w: 16.0,
                h: 16.0,
            }),
            ..info(index, MediaKind::Video)
        }
    }

    fn layer_buf(dur_s: u64) -> ReplayBuffer {
        let b = ReplayBuffer::new(Duration::from_secs(dur_s), usize::MAX);
        b.set_streams(vec![
            info(0, MediaKind::Video),
            layer_info(100),
            layer_info(101),
        ]);
        b
    }

    /// Main video (2 s GOP) plus layer `stream` (500 ms GOP, 50 ms offset) for `frames` x 100 ms.
    fn fill_with_layer(b: &ReplayBuffer, frames: std::ops::Range<i64>, stream: u32) {
        for i in frames {
            b.push(pkt(0, i * 100, i % 20 == 0, 10));
            b.push(pkt(stream, i * 100 + 50, i % 5 == 0, 10));
        }
    }

    fn layer_ts(s: &ClipData, stream: u32) -> Vec<i64> {
        s.packets
            .iter()
            .filter(|p| p.stream == stream)
            .map(|p| p.ts_us / 1000)
            .collect()
    }

    #[test]
    fn layer_keyframes_do_not_cut_or_evict() {
        let b = layer_buf(10);
        fill_with_layer(&b, 0..600, 100);
        let s = b.snapshot(Duration::from_secs(5)).unwrap();
        let first_main = s.packets.iter().find(|p| p.stream == 0).unwrap();
        // newest = 59.95 s -> main keyframe at 54 s, not a layer keyframe
        assert_eq!(first_main.ts_us, 54_000_000);
        let st = b.stats();
        assert!(st.duration >= Duration::from_secs(10), "{:?}", st.duration);
        assert!(st.duration < Duration::from_secs(13), "{:?}", st.duration);
    }

    #[test]
    fn layer_gop_running_at_the_cut_is_included() {
        let b = layer_buf(600);
        fill_with_layer(&b, 0..100, 100);
        let s = b.snapshot(Duration::from_secs(3)).unwrap();
        // cut at 6 s -> layer keyframe at 5.55 s
        let ts = layer_ts(&s, 100);
        assert_eq!(ts[0], 5550);
        assert!(
            s.packets
                .iter()
                .find(|p| p.stream == 100)
                .unwrap()
                .keyframe
        );
        assert_eq!(*ts.last().unwrap(), 9950);
        assert!(s.packets.iter().all(|p| p.stream != 0 || p.ts_us >= 6_000_000));
    }

    #[test]
    fn layer_gop_survives_eviction_at_the_oldest_keyframe() {
        let b = layer_buf(10);
        fill_with_layer(&b, 0..600, 100);
        // Whole buffer: the oldest keyframe is the cut, its layer GOP must still be there.
        let s = b.snapshot(Duration::from_secs(1000)).unwrap();
        let cut = s.packets.iter().find(|p| p.stream == 0).unwrap().ts_us / 1000;
        assert_eq!(layer_ts(&s, 100)[0], cut - 450);
    }

    #[test]
    fn only_the_newest_layer_is_in_a_clip() {
        let b = layer_buf(600);
        fill_with_layer(&b, 0..50, 100);
        fill_with_layer(&b, 50..100, 101);
        let s = b.snapshot(Duration::from_secs(1000)).unwrap();
        assert!(layer_ts(&s, 100).is_empty());
        assert_eq!(layer_ts(&s, 101)[0], 5050);
        assert_eq!(
            s.streams.iter().map(|s| s.index).collect::<Vec<_>>(),
            vec![0, 101]
        );
        // A range that ends before the new layer keeps the old one.
        let s = b.snapshot_range(0, 3_000_000).unwrap();
        assert!(!layer_ts(&s, 100).is_empty());
    }

    #[test]
    fn stale_layer_ages_out() {
        let b = layer_buf(10);
        fill_with_layer(&b, 0..100, 100);
        fill_video(&b, 600, 20, 10);
        assert!(!b.has_packets(100));
        let s = b.snapshot(Duration::from_secs(5)).unwrap();
        assert!(s.packets.iter().all(|p| p.stream == 0));
        assert_eq!(s.streams.len(), 1);
    }

    // ---- storage backend tests ----

    use crate::storage::{Backend, StoragePolicy, StorageSetup};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    fn data_pkt(stream: u32, ts_ms: i64, key: bool) -> Packet {
        let len = 50 + (ts_ms % 37) as usize * 3;
        let data: Vec<u8> = (0..len)
            .map(|i| (ts_ms as u8).wrapping_add(i as u8) ^ stream as u8)
            .collect();
        Packet {
            data: Bytes::from(data),
            ..pkt(stream, ts_ms, key, 0)
        }
    }

    fn check(p: &Packet) {
        let want = data_pkt(p.stream, p.ts_us / 1000, p.keyframe);
        assert_eq!(
            p.data,
            want.data,
            "payload mismatch at {} ms",
            p.ts_us / 1000
        );
    }

    fn disk_buf(dir: &std::path::Path, dur_s: u64, free_mb: Arc<AtomicU64>) -> ReplayBuffer {
        let f = free_mb;
        let mut policy = StoragePolicy::with_free_ram(
            1 << 30,
            3 << 30,
            Arc::new(move || Some(f.load(Ordering::Relaxed) << 20)),
        );
        policy.min_dwell = Duration::ZERO;
        let b = ReplayBuffer::with_storage_policy(
            Duration::from_secs(dur_s),
            StorageSetup {
                buffer_dir: dir.join(".buffer"),
                ram_limit_bytes: 1 << 30,
                min_free_ram_bytes: 3 << 30,
            },
            policy,
        )
        .unwrap();
        b.set_streams(vec![info(0, MediaKind::Video), info(1, MediaKind::Audio)]);
        b
    }

    fn push_range(b: &ReplayBuffer, from: i64, to: i64) {
        for i in from..to {
            b.push(data_pkt(0, i * 100, i % 20 == 0));
            b.push(data_pkt(1, i * 100 + 10, false));
        }
    }

    fn wait_migrated(b: &ReplayBuffer) {
        for _ in 0..500 {
            if b.stats().ram_bytes == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("migration did not finish: {:?}", b.stats());
    }

    #[test]
    fn ram_to_disk_to_ram_payloads_identical() {
        let dir = tempfile::tempdir().unwrap();
        let b = disk_buf(dir.path(), 600, Arc::new(AtomicU64::new(100_000)));
        push_range(&b, 0, 1500);
        let before = b.snapshot(Duration::from_secs(1000)).unwrap();
        before.packets.iter().for_each(check);
        let ring_file = dir
            .path()
            .join(".buffer")
            .join(crate::storage::RING_FILE_NAME);
        b.force_backend(Backend::Disk);
        // snapshot right after the switch, while migration may still be running
        let during = b.snapshot(Duration::from_secs(1000)).unwrap();
        assert_eq!(during.packets.len(), before.packets.len());
        during.packets.iter().for_each(check);
        wait_migrated(&b);
        let st = b.stats();
        assert_eq!(st.backend, Backend::Disk);
        assert_eq!(st.disk_bytes, st.bytes);
        let after = b.snapshot(Duration::from_secs(1000)).unwrap();
        assert_eq!(after.packets.len(), before.packets.len());
        after.packets.iter().for_each(check);
        assert!(ring_file.exists());
        // keep pushing on disk, then back to RAM
        push_range(&b, 1500, 2000);
        b.force_backend(Backend::Ram);
        push_range(&b, 2000, 2200);
        let s = b.snapshot(Duration::from_secs(1000)).unwrap();
        s.packets.iter().for_each(check);
        assert!(s.packets.len() > before.packets.len());
        drop(b);
        assert!(!ring_file.exists(), "ring file removed on drop");
    }

    #[test]
    fn ring_wraps_with_small_file() {
        let dir = tempfile::tempdir().unwrap();
        let b = disk_buf(dir.path(), 20, Arc::new(AtomicU64::new(100_000)));
        b.set_min_ring_bytes(64 * 1024);
        b.force_backend(Backend::Disk);
        // ~8 KB per second of history; 20 s kept -> ring (64 KB, grows if needed) wraps many times
        for chunk in 0..40 {
            push_range(&b, chunk * 100, chunk * 100 + 100);
            let s = b.snapshot(Duration::from_secs(15)).unwrap();
            s.packets.iter().for_each(check);
            assert!(s.packets[0].keyframe);
        }
        wait_migrated(&b);
        let st = b.stats();
        assert!(st.duration < Duration::from_secs(23), "{st:?}");
        b.snapshot(Duration::from_secs(1000))
            .unwrap()
            .packets
            .iter()
            .for_each(check);
    }

    #[test]
    fn maintain_follows_policy() {
        let dir = tempfile::tempdir().unwrap();
        let free = Arc::new(AtomicU64::new(100_000));
        let b = disk_buf(dir.path(), 600, free.clone());
        push_range(&b, 0, 100);
        b.maintain();
        assert_eq!(b.backend(), Backend::Ram);
        free.store(1000, Ordering::Relaxed);
        b.maintain();
        assert_eq!(b.backend(), Backend::Disk);
        free.store(4000, Ordering::Relaxed); // inside hysteresis band
        b.maintain();
        assert_eq!(b.backend(), Backend::Disk);
        free.store(100_000, Ordering::Relaxed);
        b.maintain();
        assert_eq!(b.backend(), Backend::Ram);
        b.snapshot(Duration::from_secs(100))
            .unwrap()
            .packets
            .iter()
            .for_each(check);
    }

    /// Switching to RAM while a packet is being written must release its ring slot: a leaked slot
    /// blocks the ring for good once it is the oldest one.
    #[test]
    fn switch_to_ram_during_write_frees_the_slot() {
        let dir = tempfile::tempdir().unwrap();
        // No storage setup, so no writer thread: the test plays its part.
        let b = ReplayBuffer::new(Duration::from_secs(600), 1 << 30);
        b.set_streams(vec![info(0, MediaKind::Video), info(1, MediaKind::Audio)]);
        push_range(&b, 0, 5);
        {
            let mut g = b.lock();
            g.ring = Some(crate::storage::Ring::create(dir.path(), 32 * 1024).unwrap());
            g.switch_to_disk();
            // An older packet on disk keeps the abandoned slot from being reclaimed right away, so
            // the same packet gets a second slot below.
            let job = g.next_job().unwrap();
            g.finish_job(&job, true);
            let job = g.next_job().unwrap();
            g.switch_to_ram(1 << 30);
            g.finish_job(&job, true);
            g.switch_to_disk();
            while let Some(job) = g.next_job() {
                g.finish_job(&job, true);
            }
            assert_eq!(g.ram_bytes, 0);
        }
        b.clear();
        assert_eq!(b.lock().ring.as_ref().unwrap().live_bytes(), 0);
    }

    #[test]
    fn concurrent_push_snapshot_migrate_stress() {
        let dir = tempfile::tempdir().unwrap();
        let b = Arc::new(disk_buf(dir.path(), 10, Arc::new(AtomicU64::new(100_000))));
        b.set_min_ring_bytes(32 * 1024);
        let done = Arc::new(AtomicBool::new(false));
        let toggler = {
            let (b, done) = (b.clone(), done.clone());
            std::thread::spawn(move || {
                let mut disk = false;
                while !done.load(Ordering::Relaxed) {
                    disk = !disk;
                    b.force_backend(if disk { Backend::Disk } else { Backend::Ram });
                    std::thread::sleep(Duration::from_millis(3));
                }
            })
        };
        let snaps: Vec<_> = (0..3)
            .map(|_| {
                let (b, done) = (b.clone(), done.clone());
                std::thread::spawn(move || {
                    let mut n = 0;
                    while !done.load(Ordering::Relaxed) {
                        if let Some(s) = b.snapshot(Duration::from_secs(5)) {
                            assert!(s.packets[0].keyframe);
                            s.packets.iter().for_each(check);
                            n += 1;
                        }
                    }
                    n
                })
            })
            .collect();
        push_range(&b, 0, 6000);
        done.store(true, Ordering::Relaxed);
        toggler.join().unwrap();
        let total: i32 = snaps.into_iter().map(|h| h.join().unwrap()).sum();
        assert!(total > 0);
        b.force_backend(Backend::Disk);
        wait_migrated(&b);
        b.snapshot(Duration::from_secs(1000))
            .unwrap()
            .packets
            .iter()
            .for_each(check);
    }
}
