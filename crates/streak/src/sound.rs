//! Synthesized save chime played from memory.

use std::sync::OnceLock;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

const RATE: u32 = 44_100;

/// Two soft rising notes (E6 -> B6) with exponential decay, 16-bit mono WAV.
fn synth() -> Vec<u8> {
    let notes = [(0.0f32, 1318.5f32), (0.09, 1975.5)];
    let total = (RATE as f32 * 0.38) as usize;
    let mut pcm = Vec::with_capacity(total * 2);
    for i in 0..total {
        let t = i as f32 / RATE as f32;
        let mut s = 0.0;
        for (start, f) in notes {
            if t >= start {
                let dt = t - start;
                let env = (-dt * 11.0).exp() * (dt * 400.0).min(1.0);
                s += env * (std::f32::consts::TAU * f * dt).sin()
                    + 0.25 * env * (std::f32::consts::TAU * f * 2.0 * dt).sin();
            }
        }
        let v = (s * 0.22 * f32::from(i16::MAX)) as i16;
        pcm.extend_from_slice(&v.to_le_bytes());
    }
    let mut w = Vec::with_capacity(44 + pcm.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    w.extend_from_slice(&pcm);
    w
}

/// Plays the chime asynchronously.
pub fn play_save() {
    static WAV: OnceLock<Vec<u8>> = OnceLock::new();
    let wav = WAV.get_or_init(synth);
    // SAFETY: the buffer lives in a static for the whole process lifetime (required by SND_ASYNC|SND_MEMORY).
    let ok = unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if !ok.as_bool() {
        tracing::warn!("PlaySoundW failed");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wav_header() {
        let w = super::synth();
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(
            w.len() as u32 - 8,
            u32::from_le_bytes(w[4..8].try_into().unwrap())
        );
    }
}
