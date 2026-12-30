//! Kill markers of an export (cut to the selection, in the time of the exported file), the
//! ffmetadata chapter file made from them, and where a stream copy really starts.

use crate::{ff, library};
use serde::Serialize;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Marker {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weapon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    pub t: f64,
}

/// The markers inside `in_s..=out_s` (source seconds), as seconds of a file that starts at source
/// time `start_s` and plays at `speed`.
pub fn cut(
    source: &[library::RawMarker],
    in_s: f64,
    out_s: f64,
    start_s: f64,
    speed: f64,
) -> Vec<Marker> {
    let mut v: Vec<Marker> = source
        .iter()
        .filter(|m| m.t >= in_s - 1e-3 && m.t <= out_s + 1e-3)
        .map(|m| Marker {
            kind: m.kind.clone(),
            weapon: m.weapon.clone(),
            count: m.count,
            t: millis(((m.t - start_s) / speed).max(0.0)),
        })
        .collect();
    v.sort_by(|a, b| a.t.total_cmp(&b.t));
    v
}

pub fn millis(s: f64) -> f64 {
    (s * 1000.0).round() / 1000.0
}

/// Chapter titles, as the recorder names them.
fn title(m: &Marker) -> String {
    match m.kind.as_str() {
        "kill" => "Kill".into(),
        "headshot" => "Headshot".into(),
        "multikill" => format!("Multikill {}", m.count.unwrap_or(1)),
        "ace" => "Ace".into(),
        "death" => "Death".into(),
        "victory" => "Victory Royale".into(),
        other => other.into(),
    }
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '=' | ';' | '#' | '\\' | '\n') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// ffmetadata text for a file of `dur_s` seconds; `None` without markers.
pub fn ffmetadata(markers: &[Marker], dur_s: f64) -> Option<String> {
    let end = ((dur_s * 1000.0).round() as i64).max(1);
    let mut items: Vec<(i64, String)> = Vec::new();
    for m in markers {
        // Strictly increasing starts, inside the file.
        let min = items.last().map_or(0, |p| p.0 + 1);
        let start = ((m.t * 1000.0).round() as i64).min(end - 1).max(min);
        items.push((start, title(m)));
    }
    // MP4 players treat the first chapter as starting at 0, so when the first marker is later, an
    // untitled chapter 0 keeps the marker at its real time.
    if items.first()?.0 > 0 {
        items.insert(0, (0, String::new()));
    }
    let mut s = String::from(";FFMETADATA1\n");
    for (i, (start, title)) in items.iter().enumerate() {
        let stop = items.get(i + 1).map_or(end, |n| n.0).max(start + 1);
        let _ = write!(
            s,
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={start}\nEND={stop}\ntitle={}\n",
            escape(title)
        );
    }
    Some(s)
}

/// The chapter input of one export; the file is removed on drop.
pub struct MetaFile(pub PathBuf);

impl MetaFile {
    pub fn write(text: &str) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let p =
            std::env::temp_dir().join(format!("streak-chapters-{}-{n}.txt", std::process::id()));
        std::fs::write(&p, text).map_err(|e| format!("cannot write chapters: {e}"))?;
        Ok(Self(p))
    }
}

impl Drop for MetaFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// First packet of each stream in `-f framecrc` output: (is video 0, dts s, pts s).
fn first_packets(text: &str) -> Vec<(u32, f64, f64)> {
    let mut tb = std::collections::HashMap::new();
    let mut out: Vec<(u32, f64, f64)> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("#tb ") {
            if let Some((i, v)) = rest.split_once(':')
                && let Some((n, d)) = v.trim().split_once('/')
                && let (Ok(i), Ok(n), Ok(d)) =
                    (i.parse::<u32>(), n.parse::<f64>(), d.parse::<f64>())
            {
                tb.insert(i, n / d);
            }
            continue;
        }
        let mut f = line.split(',').map(str::trim);
        let (Some(i), Some(dts), Some(pts)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let (Ok(i), Ok(dts), Ok(pts)) = (i.parse::<u32>(), dts.parse::<f64>(), pts.parse::<f64>())
        else {
            continue;
        };
        if let Some(q) = tb.get(&i)
            && !out.iter().any(|p| p.0 == i)
        {
            out.push((i, dts * q, pts * q));
        }
    }
    out
}

/// Runs ffmpeg over `input` args and `file`, copying the packets of `map` to text. Returns the first
/// one of each stream.
fn framecrc(input: &[&str], file: &Path, map: &[&str]) -> Result<Vec<(u32, f64, f64)>, String> {
    let o = ff::command()
        .args(["-v", "error"])
        .args(input)
        .args(["-protocol_whitelist", "file", "-f", "mov", "-i"])
        .arg(file)
        .args(map)
        .args([
            "-c",
            "copy",
            "-avoid_negative_ts",
            "disabled",
            "-f",
            "framecrc",
            "pipe:1",
        ])
        .output()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
    let packets = first_packets(&String::from_utf8_lossy(&o.stdout));
    if !o.status.success() || packets.is_empty() {
        return Err(format!(
            "cannot find the keyframe: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(packets)
}

/// What a stream copy with these `-ss`/`-to` values will produce.
#[derive(Debug, Clone, Copy)]
pub struct CopyStart {
    /// Source time of the first copied video frame (the keyframe at or before In).
    pub keyframe_s: f64,
    /// Source time that becomes 0 in the output: `make_zero` shifts by the earliest packet, which
    /// can be a little before the keyframe (audio).
    pub zero_s: f64,
}

/// Asks ffmpeg itself, with the input options of the export, so the seek is the same one. Only a short
/// piece after In is read. `-frames` limits are no alternative: with six audio streams ffmpeg can finish
/// before the video packet is written.
pub fn copy_start(clip: &Path, ss: &str, to: &str) -> Result<CopyStart, String> {
    let parse = |v: &str| {
        v.parse::<f64>()
            .map_err(|_| "invalid selection".to_string())
    };
    let (at, to) = (parse(ss)?, parse(to)?);
    let to = format!("{:.6}", to.min(at + 0.1));
    let packets = framecrc(
        &["-ss", ss, "-to", &to],
        clip,
        &["-map", "0", "-map", "-0:d"],
    )?;
    let video = packets
        .iter()
        .find(|p| p.0 == 0)
        .ok_or("no video packet at the selection")?;
    let zero = packets.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    Ok(CopyStart {
        keyframe_s: at + video.2,
        zero_s: at + zero,
    })
}

/// Presentation time (edit lists applied) of the first video frame of an exported file.
pub fn first_video_time(file: &Path) -> Result<f64, String> {
    Ok(framecrc(&["-copyts"], file, &["-map", "0:v:0", "-frames:v", "1"])?[0].2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(kind: &str, t: f64) -> library::RawMarker {
        library::RawMarker {
            kind: kind.into(),
            count: (kind == "multikill").then_some(3),
            t,
            weapon: None,
        }
    }

    fn times(v: &[Marker]) -> Vec<f64> {
        v.iter().map(|m| m.t).collect()
    }

    #[test]
    fn markers_are_cut_and_retimed() {
        let m = [
            raw("death", 9.0),
            raw("kill", 1.0),
            raw("headshot", 4.0),
            raw("multikill", 6.0),
        ];
        assert_eq!(times(&cut(&m, 2.0, 8.0, 2.0, 1.0)), [2.0, 4.0]);
        assert_eq!(times(&cut(&m, 2.0, 8.0, 2.0, 2.0)), [1.0, 2.0]);
        assert_eq!(times(&cut(&m, 2.0, 8.0, 2.0, 0.5)), [4.0, 8.0]);
        // A stream copy starts earlier than In; what lies before In stays out.
        assert_eq!(times(&cut(&m, 2.0, 8.0, 0.0, 1.0)), [4.0, 6.0]);
        assert!(cut(&m, 6.5, 8.0, 6.5, 1.0).is_empty());
        assert!(cut(&[], 0.0, 8.0, 0.0, 1.0).is_empty());
    }

    #[test]
    fn chapter_text() {
        assert_eq!(ffmetadata(&[], 5.0), None);
        let m = cut(
            &[raw("multikill", 3.0), raw("a=b;#\\", 3.0)],
            1.0,
            5.0,
            1.0,
            1.0,
        );
        assert_eq!(
            ffmetadata(&m, 4.0).unwrap(),
            ";FFMETADATA1\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=2001\ntitle=Multikill 3\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=2001\nEND=4000\ntitle=a\\=b\\;\\#\\\\\n"
        );
        // A marker at 0 needs no untitled chapter; one at the very end stays inside the file.
        let m = cut(&[raw("kill", 0.0), raw("ace", 4.0)], 0.0, 4.0, 0.0, 1.0);
        let s = ffmetadata(&m, 4.0).unwrap();
        assert!(!s.contains("title=\n") && s.contains("START=3999\nEND=4000\ntitle=Ace"));
    }

    #[test]
    fn framecrc_first_packets() {
        let text = "#software: x\n#tb 0: 1/90000\n#tb 1: 1/48000\n\
                    0,     -45000,     -45000,     1500,  9, 0x1\n\
                    1,     -24576,     -24576,     1024,  9, 0x1\n\
                    0,     -43500,     -43500,     1500,  9, 0x1\n";
        assert_eq!(first_packets(text), [(0, -0.5, -0.5), (1, -0.512, -0.512)]);
    }
}
