//! Hands-free voice: telling speech from silence in a recording as it is
//! written (an energy detector, no audio library).
//!
//! The recorder writes a 16-bit PCM WAV file; while it grows, the samples
//! after its `data` chunk are cut into 30 ms frames and each frame's loudness
//! (RMS, 0 to 1) is compared with a threshold: the configured one
//! (`voice_silence_threshold`, default 0.02), raised to three times the
//! room's noise floor when the room is louder. Once speech was heard, a
//! quiet stretch of `voice_silence_seconds` (default 1.5) ends the
//! recording. Speech while a reply is being spoken (barge-in) must be
//! louder still, so the speakers' own sound does not count.

use std::time::Duration;

/// The length of one frame.
pub const FRAME_MS: u32 = 30;

/// What decides speech from silence.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vad {
    /// The least loudness (RMS, 0-1) that counts as speech.
    pub threshold: f32,
    /// How long a quiet stretch after speech ends the recording.
    pub silence: Duration,
    /// How much speech counts as someone talking (shorter is a click).
    pub min_speech: Duration,
}

impl Default for Vad {
    fn default() -> Self {
        Self {
            threshold: 0.02,
            silence: Duration::from_millis(1_500),
            min_speech: Duration::from_millis(240),
        }
    }
}

impl Vad {
    /// From `voice_silence_threshold` and `voice_silence_seconds`; values
    /// out of range keep the defaults.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut vad = Self::default();
        if let Some(t) = get("OSCAR_VOICE_SILENCE_THRESHOLD")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|t| *t > 0.0 && *t < 1.0)
        {
            vad.threshold = t;
        }
        if let Some(s) = get("OSCAR_VOICE_SILENCE_SECONDS")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|s| (0.3..=10.0).contains(s))
        {
            vad.silence = Duration::from_millis((s * 1000.0) as u64);
        }
        vad
    }
}

/// Where a recording stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// Nothing but quiet so far.
    Waiting,
    /// Someone is talking (or paused for less than the silence).
    Speaking,
    /// Speech, then a quiet stretch: the recording can end.
    Done,
}

/// The format and the samples of a (possibly still growing) WAV file:
/// (sample rate, channels, PCM bytes). Only 16-bit PCM is read.
pub fn pcm16(bytes: &[u8]) -> Option<(u32, u16, &[u8])> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut at = 12;
    let mut format: Option<(u16, u32, u16)> = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]])
            as usize;
        let body = at + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            let tag = u16::from_le_bytes([bytes[body], bytes[body + 1]]);
            let channels = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
            let rate = u32::from_le_bytes([
                bytes[body + 4],
                bytes[body + 5],
                bytes[body + 6],
                bytes[body + 7],
            ]);
            let bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            // 1: PCM; 0xFFFE: extensible (PCM in practice for recorders).
            if !(tag == 1 || tag == 0xFFFE) || bits != 16 || channels == 0 || rate == 0 {
                return None;
            }
            format = Some((channels, rate, bits));
        }
        if id == b"data" {
            let (channels, rate, _) = format?;
            // A recorder still writing leaves the size at 0 or the maximum:
            // everything after the header is the data so far.
            let end = if size == 0 || body + size > bytes.len() {
                bytes.len()
            } else {
                body + size
            };
            return Some((rate, channels, &bytes[body..end]));
        }
        at = body + size + (size & 1);
    }
    None
}

/// The loudness (RMS, 0-1) of each [`FRAME_MS`] frame, channels mixed.
pub fn levels(rate: u32, channels: u16, data: &[u8]) -> Vec<f32> {
    let per_frame = (rate as usize * FRAME_MS as usize / 1000) * channels as usize * 2;
    if per_frame == 0 {
        return Vec::new();
    }
    data.chunks_exact(per_frame)
        .map(|frame| {
            let (samples, _) = frame.as_chunks::<2>();
            let count = samples.len().max(1) as f64;
            let sum: f64 = samples
                .iter()
                .map(|s| {
                    let v = i16::from_le_bytes(*s) as f64 / 32768.0;
                    v * v
                })
                .sum();
            (sum / count).sqrt() as f32
        })
        .collect()
}

/// The threshold for `levels`: the configured one, or three times the
/// room's noise (its quietest fifth) when that is higher; `factor` raises
/// it further (barge-in).
fn threshold(levels: &[f32], vad: &Vad, factor: f32) -> f32 {
    let mut sorted: Vec<f32> = levels.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let floor = sorted.get(sorted.len() / 5).copied().unwrap_or(0.0);
    vad.threshold.max(floor * 3.0) * factor
}

fn frames(d: Duration) -> usize {
    (d.as_millis() as usize).div_ceil(FRAME_MS as usize)
}

/// Where a recording with these frame levels stands.
pub fn heard(levels: &[f32], vad: &Vad) -> Heard {
    let limit = threshold(levels, vad, 1.0);
    let need = frames(vad.min_speech).max(1);
    let quiet = frames(vad.silence).max(1);
    // Speech: `need` loud frames within a short window.
    let mut loud_run = 0usize;
    let mut spoke_at: Option<usize> = None;
    let mut last_loud = 0usize;
    for (i, level) in levels.iter().enumerate() {
        if *level >= limit {
            loud_run += 1;
            last_loud = i;
            if loud_run >= need && spoke_at.is_none() {
                spoke_at = Some(i);
            }
        } else if loud_run > 0 && i.saturating_sub(last_loud) > 3 {
            loud_run = 0;
        }
    }
    match spoke_at {
        None => Heard::Waiting,
        Some(_) if levels.len().saturating_sub(last_loud + 1) >= quiet => Heard::Done,
        Some(_) => Heard::Speaking,
    }
}

/// Whether someone speaks over a reply being played: speech well above
/// the threshold, for at least the minimum speech.
pub fn barged(levels: &[f32], vad: &Vad) -> bool {
    let limit = threshold(levels, vad, 3.0);
    let need = frames(vad.min_speech).max(1);
    let mut run = 0usize;
    for level in levels {
        if *level >= limit {
            run += 1;
            if run >= need {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mono 16 kHz WAV of (seconds, amplitude) stretches, as a recorder
    /// still writing leaves it (data size 0).
    fn wav(parts: &[(f32, f32)]) -> Vec<u8> {
        let rate = 16_000u32;
        let mut data = Vec::new();
        let mut t = 0u64;
        for (secs, amplitude) in parts {
            let n = (secs * rate as f32) as usize;
            for _ in 0..n {
                t += 1;
                let v = (amplitude * (t as f32 * 0.3).sin() * 32767.0) as i16;
                data.extend_from_slice(&v.to_le_bytes());
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&data);
        out
    }

    fn state(parts: &[(f32, f32)]) -> Heard {
        let bytes = wav(parts);
        let (rate, channels, data) = pcm16(&bytes).unwrap();
        heard(&levels(rate, channels, data), &Vad::default())
    }

    #[test]
    fn speech_then_silence_ends_a_recording() {
        assert_eq!(state(&[(1.0, 0.001)]), Heard::Waiting);
        assert_eq!(state(&[(0.5, 0.001), (1.0, 0.3)]), Heard::Speaking);
        assert_eq!(
            state(&[(0.5, 0.001), (1.0, 0.3), (0.5, 0.001)]),
            Heard::Speaking
        );
        assert_eq!(
            state(&[(0.5, 0.001), (1.0, 0.3), (2.0, 0.001)]),
            Heard::Done
        );
        // A click is not speech.
        assert_eq!(
            state(&[(0.5, 0.001), (0.05, 0.5), (2.0, 0.001)]),
            Heard::Waiting
        );
    }

    #[test]
    fn a_noisy_room_raises_the_threshold() {
        // Steady noise at 0.05 is louder than the default threshold, but it
        // is the room, not speech.
        assert_eq!(state(&[(3.0, 0.05)]), Heard::Waiting);
        assert_eq!(state(&[(1.0, 0.05), (1.0, 0.5), (2.0, 0.05)]), Heard::Done);
    }

    #[test]
    fn barge_in_needs_a_loud_voice() {
        let quiet = wav(&[(1.0, 0.03)]);
        let (r, c, d) = pcm16(&quiet).unwrap();
        assert!(!barged(&levels(r, c, d), &Vad::default()));
        let loud = wav(&[(0.5, 0.01), (0.6, 0.5)]);
        let (r, c, d) = pcm16(&loud).unwrap();
        assert!(barged(&levels(r, c, d), &Vad::default()));
    }

    #[test]
    fn only_16_bit_pcm_wav_is_read_and_settings_are_checked() {
        assert!(pcm16(b"not a wav").is_none());
        let mut float = wav(&[(0.1, 0.1)]);
        float[34] = 32; // 32 bits per sample
        assert!(pcm16(&float).is_none());
        let vad = Vad::from_lookup(&|k| match k {
            "OSCAR_VOICE_SILENCE_SECONDS" => Some("2.5".into()),
            "OSCAR_VOICE_SILENCE_THRESHOLD" => Some("7".into()),
            _ => None,
        });
        assert_eq!(vad.silence, Duration::from_millis(2_500));
        assert_eq!(vad.threshold, Vad::default().threshold);
    }
}
