//! Thread-safe RAM ring buffer of encoded packets for the replay buffer.
//!
//! Eviction works on whole video GOPs so the retained history always starts at a video
//! keyframe. Audio packets older than the first retained keyframe are dropped with it.

use crate::packet::{MediaKind, Packet, StreamInfo};
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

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
    pub bytes: usize,
    pub packets: usize,
}

#[derive(Debug, Clone, Copy)]
struct KeyEntry {
    /// Absolute sequence number of the keyframe packet.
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
    packets: VecDeque<Packet>,
    /// Sequence number of `packets[0]`.
    base_seq: u64,
    keyframes: VecDeque<KeyEntry>,
    bytes: usize,
    newest_ts_us: i64,
}

impl Inner {
    fn has_video(&self) -> bool {
        !self.video_streams.is_empty()
    }

    fn is_video(&self, stream: u32) -> bool {
        self.video_streams.contains(&stream)
    }

    fn pop_front(&mut self) {
        if let Some(p) = self.packets.pop_front() {
            self.bytes -= p.data.len();
            self.base_seq += 1;
        }
    }

    /// Drops the oldest GOP: everything pushed before the second keyframe.
    /// Requires at least two keyframes; trailing older audio is trimmed afterwards.
    fn evict_gop(&mut self) {
        self.keyframes.pop_front();
        let Some(kf) = self.keyframes.front().copied() else {
            return;
        };
        while self.base_seq < kf.seq {
            self.pop_front();
        }
    }

    /// Drops audio that precedes the first retained keyframe in time.
    fn trim_before_first_keyframe(&mut self) {
        let Some(kf) = self.keyframes.front().copied() else {
            return;
        };
        while self.base_seq < kf.seq && self.packets.front().is_some_and(|p| p.ts_us < kf.ts_us) {
            self.pop_front();
        }
    }

    fn evict(&mut self) {
        if self.has_video() {
            // Drop packets that were pushed before the first keyframe ever arrived.
            if let Some(kf) = self.keyframes.front().copied() {
                while self.base_seq < kf.seq
                    && self.packets.front().is_some_and(|p| p.ts_us < kf.ts_us)
                {
                    self.pop_front();
                }
            }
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
        } else {
            let cutoff = self.newest_ts_us - self.max_duration_us;
            while self.packets.front().is_some_and(|p| p.ts_us < cutoff) {
                self.pop_front();
            }
            while self.bytes > self.max_bytes && self.packets.len() > 1 {
                self.pop_front();
            }
        }
    }
}

/// Shared replay buffer. Wrap in `Arc` to share between the encoder and the save path.
#[derive(Debug)]
pub struct ReplayBuffer {
    inner: Mutex<Inner>,
}

impl ReplayBuffer {
    /// Creates a buffer keeping at least `max_duration` of history, bounded by `max_bytes`.
    pub fn new(max_duration: Duration, max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                max_duration_us: duration_us(max_duration),
                max_bytes,
                streams: Vec::new(),
                video_streams: Vec::new(),
                packets: VecDeque::new(),
                base_seq: 0,
                keyframes: VecDeque::new(),
                bytes: 0,
                newest_ts_us: i64::MIN,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock cannot leave Inner inconsistent in a harmful way.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Declares the streams. Call before pushing packets.
    pub fn set_streams(&self, streams: Vec<StreamInfo>) {
        let mut g = self.lock();
        g.video_streams = streams
            .iter()
            .filter(|s| s.kind == MediaKind::Video)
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

    /// Appends a packet (amortized O(1)) and evicts old history.
    pub fn push(&self, packet: Packet) {
        let mut g = self.lock();
        if g.is_video(packet.stream) && packet.keyframe {
            let seq = g.base_seq + g.packets.len() as u64;
            g.keyframes.push_back(KeyEntry {
                seq,
                ts_us: packet.ts_us,
            });
        }
        g.newest_ts_us = g.newest_ts_us.max(packet.ts_us);
        g.bytes += packet.data.len();
        g.packets.push_back(packet);
        g.evict();
    }

    /// Removes all packets (streams are kept).
    pub fn clear(&self) {
        let mut g = self.lock();
        g.packets.clear();
        g.keyframes.clear();
        g.bytes = 0;
        g.base_seq = 0;
        g.newest_ts_us = i64::MIN;
    }

    /// Cuts the last `last` of history, starting at a video keyframe.
    ///
    /// Starts at the latest keyframe at or before `newest - last`, or the oldest keyframe
    /// if there is not enough history. Returns `None` if no keyframe has been buffered.
    pub fn snapshot(&self, last: Duration) -> Option<ClipData> {
        let g = self.lock();
        let first = g.keyframes.front()?;
        let target = g.newest_ts_us.saturating_sub(duration_us(last));
        let idx = g.keyframes.partition_point(|k| k.ts_us <= target);
        let kf = if idx == 0 {
            *first
        } else {
            g.keyframes[idx - 1]
        };
        let packets: Vec<Packet> = g
            .packets
            .iter()
            // Not skipped by sequence number: audio of the keyframe's instant is usually pushed before the
            // video keyframe itself (encoder latency), so select purely by timestamp.
            .filter(|p| p.ts_us >= kf.ts_us)
            .cloned()
            .collect();
        Some(ClipData {
            streams: g.streams.clone(),
            packets,
        })
    }

    pub fn stats(&self) -> BufferStats {
        let g = self.lock();
        let duration = match g.packets.front() {
            Some(front) => Duration::from_micros((g.newest_ts_us - front.ts_us).max(0) as u64),
            None => Duration::ZERO,
        };
        BufferStats {
            duration,
            bytes: g.bytes,
            packets: g.packets.len(),
        }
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
}
