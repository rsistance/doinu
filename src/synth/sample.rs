//! The sampler: plays a recording, whole or in slices, as it was recorded
//! or tuned across the keyboard.

use std::path::Path;
use std::sync::Arc;

use super::{Knob, Strike};

/// A decoded recording. Mono files have both channels alike.
pub struct SampleData {
    pub l: Vec<f32>,
    pub r: Vec<f32>,
    pub rate: f32,
    /// Frames where a hit begins, found when the file is loaded. Always
    /// starts with frame 0.
    pub hits: Vec<usize>,
}

impl std::fmt::Debug for SampleData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SampleData({} frames at {} Hz)", self.l.len(), self.rate)
    }
}

impl SampleData {
    pub fn seconds(&self) -> f32 {
        self.l.len() as f32 / self.rate.max(1.0)
    }
}

/// Ten minutes of stereo at 48 kHz; more than that is not an instrument.
const MAX_FRAMES: usize = 48_000 * 600;

pub fn load_wav(path: &Path) -> Result<SampleData, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    decode_wav(&bytes)
}

/// Decode PCM (8, 16, 24, 32 bit) or 32-bit float WAV data.
pub fn decode_wav(bytes: &[u8]) -> Result<SampleData, String> {
    let u16_at = |i: usize| {
        bytes
            .get(i..i + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |i: usize| {
        bytes
            .get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a WAV file".into());
    }
    let mut format = None;
    let mut data = None;
    let mut at = 12;
    while let (Some(id), Some(len)) = (bytes.get(at..at + 4), u32_at(at + 4)) {
        let body = at + 8;
        let len = len as usize;
        match id {
            b"fmt " => {
                let tag = u16_at(body).ok_or("truncated header")?;
                let channels = u16_at(body + 2).ok_or("truncated header")?;
                let rate = u32_at(body + 4).ok_or("truncated header")?;
                let bits = u16_at(body + 14).ok_or("truncated header")?;
                // 0xFFFE wraps another format; its real tag follows.
                let tag = if tag == 0xFFFE {
                    u16_at(body + 24).unwrap_or(1)
                } else {
                    tag
                };
                format = Some((tag, channels, rate, bits));
            }
            b"data" => {
                let end = (body + len).min(bytes.len());
                data = bytes.get(body..end);
            }
            _ => {}
        }
        at = body + len + (len & 1);
    }
    let (tag, channels, rate, bits) = format.ok_or("no format chunk")?;
    let data = data.ok_or("no audio data")?;
    if channels == 0 || rate == 0 {
        return Err("empty format".into());
    }
    let width = usize::from(bits / 8);
    let sample = |b: &[u8]| -> Option<f32> {
        Some(match (tag, bits) {
            (1, 8) => (f32::from(b[0]) - 128.0) / 128.0,
            (1, 16) => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0,
            (1, 24) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            (1, 32) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            (3, 32) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            _ => return None,
        })
    };
    if width == 0 || sample(&[0; 4]).is_none() {
        return Err(format!(
            "unsupported WAV encoding (format {tag}, {bits} bit); use 16 or 24 bit PCM"
        ));
    }
    let frame = width * usize::from(channels);
    let frames = (data.len() / frame).min(MAX_FRAMES);
    let mut l = Vec::with_capacity(frames);
    let mut r = Vec::with_capacity(frames);
    for f in data.chunks_exact(frame).take(frames) {
        let a = sample(&f[..width]).unwrap_or(0.0);
        let b = if channels > 1 {
            sample(&f[width..width * 2]).unwrap_or(0.0)
        } else {
            a
        };
        l.push(if a.is_finite() { a } else { 0.0 });
        r.push(if b.is_finite() { b } else { 0.0 });
    }
    if l.is_empty() {
        return Err("the file holds no audio".into());
    }
    let hits = find_hits(&l, &r, rate as f32, 64);
    Ok(SampleData {
        l,
        r,
        rate: rate as f32,
        hits,
    })
}

/// Where the hits in a recording begin: places where the level jumps well
/// above what it was a moment before. At most `max`, the strongest kept.
pub fn find_hits(l: &[f32], r: &[f32], rate: f32, max: usize) -> Vec<usize> {
    let hop = ((rate * 0.004) as usize).max(16);
    let env: Vec<f32> = l
        .chunks(hop)
        .zip(r.chunks(hop))
        .map(|(a, b)| {
            let sum: f32 = a.iter().zip(b).map(|(x, y)| x * x + y * y).sum();
            (sum / (2 * a.len().max(1)) as f32).sqrt()
        })
        .collect();
    let peak = env.iter().copied().fold(0.0f32, f32::max);
    if peak <= 1e-5 {
        return vec![0];
    }
    let floor = peak * 0.06;
    // At least 60 ms between hits: closer than that is one sound.
    let gap = ((0.06 * rate) as usize / hop).max(1);
    let mut found: Vec<(usize, f32)> = Vec::new();
    let mut slow = env[0];
    for (i, e) in env.iter().enumerate().skip(1) {
        let rise = e / slow.max(floor * 0.5);
        let since = found.last().map_or(usize::MAX, |(at, _)| i - at);
        if *e > floor && rise > 1.9 && since >= gap {
            found.push((i, rise * e));
        }
        // Follows falls quickly and rises slowly, so a hit stands out
        // against the tail of the one before.
        slow += (e - slow) * if *e < slow { 0.5 } else { 0.08 };
    }
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    found.truncate(max.saturating_sub(1));
    let mut hits: Vec<usize> = found
        .into_iter()
        .map(|(i, _)| i.saturating_sub(1) * hop)
        .collect();
    hits.push(0);
    hits.sort_unstable();
    // A hit in the first few milliseconds is the start of the file itself.
    hits.dedup_by(|b, a| *b - *a < gap * hop);
    hits
}

#[derive(Clone, Debug)]
pub struct SamplePatch {
    pub data: Arc<SampleData>,
    /// Follow the note's pitch; otherwise play as recorded.
    pub tuned: bool,
    /// The note the recording sounds at, when tuned.
    pub root: f32,
    pub start: f32,
    pub end: f32,
    pub slices: f32,
    /// Cut at the detected hits instead of evenly.
    pub at_hits: f32,
    pub reverse: f32,
    pub looped: f32,
    pub attack: f32,
    pub release: f32,
    /// Playback speed in semitones, for untuned samples.
    pub pitch: f32,
    /// Stretch the region over this many bars of the song; 0 leaves it alone.
    pub bars: f32,
    /// Semitones the fit to `bars` adds; worked out from the song's tempo.
    pub fit: f32,
}

impl SamplePatch {
    pub fn new(data: Arc<SampleData>, tuned: bool) -> Self {
        Self {
            data,
            tuned,
            root: 60.0,
            start: 0.0,
            end: 1.0,
            slices: 1.0,
            at_hits: 0.0,
            reverse: 0.0,
            looped: 0.0,
            attack: 0.0,
            release: if tuned { 0.25 } else { 0.03 },
            pitch: 0.0,
            bars: 0.0,
            fit: 0.0,
        }
    }

    pub fn knobs(&self) -> Vec<Knob> {
        let mut k = vec![
            Knob::new(
                "start",
                self.start,
                0.0,
                0.99,
                "where playback begins, as a fraction of the file",
            ),
            Knob::new(
                "end",
                self.end,
                0.01,
                1.0,
                "where playback stops, as a fraction of the file",
            ),
            Knob::new(
                "slices",
                self.slices,
                1.0,
                64.0,
                "cut the sample into equal slices; step `1` plays the first, `2` the second",
            ),
            Knob::new(
                "hits",
                self.at_hits,
                0.0,
                1.0,
                "1 cuts the sample where its hits are instead of evenly; step `1` plays the first hit",
            ),
            Knob::new(
                "pitch",
                self.pitch,
                -24.0,
                24.0,
                "semitones up or down; faster is higher",
            ),
            Knob::new("reverse", self.reverse, 0.0, 1.0, "1 plays it backwards"),
            Knob::new(
                "loop",
                self.looped,
                0.0,
                1.0,
                "1 repeats while the note is held",
            ),
            Knob::new("attack", self.attack, 0.0, 2.0, "seconds to fade in"),
            Knob::new(
                "release",
                self.release,
                0.0,
                4.0,
                "seconds to fade out when the note ends",
            ),
        ];
        if !self.tuned {
            k.push(Knob::new(
                "bars",
                self.bars,
                0.0,
                64.0,
                "make a loop last this many bars at the song's tempo; 0 plays it as recorded",
            ));
        }
        if self.tuned {
            k.push(Knob::new(
                "root",
                self.root,
                0.0,
                127.0,
                "the note the recording sounds at; 60 is C4",
            ));
        }
        k
    }

    pub fn set(&mut self, name: &str, v: f32) {
        match name {
            "start" => self.start = v,
            "end" => self.end = v,
            "slices" => self.slices = v.round(),
            "hits" => self.at_hits = v,
            "pitch" => self.pitch = v,
            "reverse" => self.reverse = v,
            "loop" => self.looped = v,
            "attack" => self.attack = v,
            "release" => self.release = v,
            "root" => self.root = v,
            "bars" => self.bars = v,
            _ => {}
        }
    }

    pub fn sliced(&self) -> bool {
        self.slices >= 1.5 || self.at_hits >= 0.5
    }

    /// Where each slice begins and ends, in frames.
    pub fn cuts(&self) -> Vec<(f64, f64)> {
        let (lo, hi) = self.whole();
        if self.at_hits >= 0.5 {
            let mut starts: Vec<f64> = self
                .data
                .hits
                .iter()
                .map(|h| *h as f64)
                .filter(|h| *h > lo && *h < hi - 1.0)
                .collect();
            starts.insert(0, lo);
            let ends = starts.iter().skip(1).copied().chain([hi]);
            return starts.iter().copied().zip(ends).collect();
        }
        let n = self.slices.round().max(1.0) as usize;
        let each = (hi - lo) / n as f64;
        (0..n)
            .map(|i| (lo + i as f64 * each, lo + (i + 1) as f64 * each))
            .collect()
    }

    /// The frames a note plays: `(first, one past the last)`.
    /// The part of the file between `start` and `end`, in frames.
    pub fn whole(&self) -> (f64, f64) {
        let frames = self.data.l.len() as f64;
        let lo = f64::from(self.start.clamp(0.0, 0.99)) * frames;
        let hi = (f64::from(self.end.clamp(0.0, 1.0)) * frames)
            .max(lo + 1.0)
            .min(frames);
        (lo, hi)
    }

    pub fn region(&self, pitch: f32) -> (f64, f64) {
        let (lo, hi) = self.whole();
        if !self.sliced() {
            return (lo, hi);
        }
        // Slices are laid out upward from middle C, one per note.
        let cuts = self.cuts();
        let index = (pitch.round() as i32 - 60).rem_euclid(cuts.len().max(1) as i32) as usize;
        cuts.get(index).copied().unwrap_or((lo, hi))
    }
}

#[derive(Debug)]
pub struct SampleVoice {
    pos: f64,
    step: f64,
    lo: f64,
    hi: f64,
    gain: f32,
    env: f32,
    releasing: bool,
}

impl SampleVoice {
    pub fn start(p: &SamplePatch, s: Strike, sr: f32) -> Self {
        let (lo, hi) = p.region(s.pitch);
        let semis = if p.tuned {
            s.pitch - p.root + p.pitch
        } else {
            p.pitch + p.fit
        };
        let step = f64::from(p.data.rate / sr.max(1.0)) * f64::from(2f32.powf(semis / 12.0));
        let reverse = p.reverse >= 0.5;
        Self {
            pos: if reverse { hi - 1.0 } else { lo },
            step: if reverse { -step } else { step },
            lo,
            hi,
            gain: 0.35 + 0.65 * s.vel.clamp(0.0, 1.0),
            env: if p.attack > 0.001 { 0.0 } else { 1.0 },
            releasing: false,
        }
    }

    pub fn release(&mut self) {
        self.releasing = true;
    }

    pub fn render(&mut self, p: &SamplePatch, sr: f32, l: &mut [f32], r: &mut [f32]) -> bool {
        let data = &*p.data;
        let last = data.l.len().saturating_sub(1);
        let up = if p.attack > 0.001 {
            1.0 / (p.attack * sr)
        } else {
            1.0
        };
        let down = 1.0 / (p.release.max(0.004) * sr);
        let looped = p.looped >= 0.5;
        // A one-shot rings out whatever the note length; anything else obeys it.
        let obeys_gate = p.tuned || looped;
        for (ol, or) in l.iter_mut().zip(r.iter_mut()) {
            if self.pos < self.lo || self.pos >= self.hi {
                if !looped {
                    return false;
                }
                let span = (self.hi - self.lo).max(1.0);
                self.pos = self.lo + (self.pos - self.lo).rem_euclid(span);
            }
            if self.releasing && obeys_gate {
                self.env -= down;
                if self.env <= 0.0 {
                    return false;
                }
            } else if self.env < 1.0 {
                self.env = (self.env + up).min(1.0);
            }
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            let (a, b) = (i.min(last), (i + 1).min(last));
            // A few frames of fade at each edge of the region stop clicks.
            let edge =
                ((self.pos - self.lo).min(self.hi - 1.0 - self.pos) / 48.0).clamp(0.0, 1.0) as f32;
            let g = self.gain * self.env * if looped { 1.0 } else { edge.max(0.02) };
            *ol += (data.l[a] + (data.l[b] - data.l[a]) * frac) * g;
            *or += (data.r[a] + (data.r[b] - data.r[a]) * frac) * g;
            self.pos += self.step;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(frames: usize) -> Arc<SampleData> {
        let l: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        Arc::new(SampleData {
            r: l.clone(),
            l,
            rate: 48000.0,
            hits: vec![0],
        })
    }

    fn wav16(samples: &[i16], channels: u16) -> Vec<u8> {
        let mut b = Vec::new();
        let data = samples.len() as u32 * 2;
        b.extend(b"RIFF");
        b.extend((36 + data).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(channels.to_le_bytes());
        b.extend(44100u32.to_le_bytes());
        b.extend((44100 * u32::from(channels) * 2).to_le_bytes());
        b.extend((channels * 2).to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        for s in samples {
            b.extend(s.to_le_bytes());
        }
        b
    }

    #[test]
    fn wav_files_decode_and_bad_ones_say_why() {
        let d = decode_wav(&wav16(&[0, 16384, -16384, 32767], 2)).unwrap();
        assert_eq!((d.l.len(), d.rate), (2, 44100.0));
        assert!((d.r[0] - 0.5).abs() < 1e-4 && (d.l[1] + 0.5).abs() < 1e-4);
        assert!(
            decode_wav(b"not audio at all")
                .unwrap_err()
                .contains("not a WAV")
        );
        assert!(decode_wav(&wav16(&[], 1)).unwrap_err().contains("no audio"));
    }

    #[test]
    fn hits_are_found_where_the_sound_starts_again() {
        // Three decaying bursts, half a second apart.
        let mut l = vec![0.0f32; 72_000];
        for start in [0usize, 24_000, 48_000] {
            for i in 0..12_000 {
                l[start + i] = (i as f32 * 0.3).sin() * (-(i as f32) / 2500.0).exp();
            }
        }
        let hits = find_hits(&l, &l, 48000.0, 64);
        assert_eq!(hits.len(), 3, "{hits:?}");
        for (found, real) in hits.iter().zip([0usize, 24_000, 48_000]) {
            assert!(found.abs_diff(real) < 600, "{hits:?}");
        }
        let data = SampleData {
            r: l.clone(),
            l,
            rate: 48000.0,
            hits,
        };
        let mut p = SamplePatch::new(Arc::new(data), false);
        p.set("hits", 1.0);
        let cuts = p.cuts();
        assert_eq!(cuts.len(), 3);
        assert_eq!(p.region(61.0), cuts[1]);
        assert_eq!(cuts[2].1, 72_000.0);
    }

    #[test]
    fn slices_cut_the_file_evenly_and_wrap() {
        let mut p = SamplePatch::new(ramp(8000), false);
        p.set("slices", 8.0);
        assert_eq!(p.region(60.0), (0.0, 1000.0));
        assert_eq!(p.region(63.0), (3000.0, 4000.0));
        assert_eq!(p.region(68.0), (0.0, 1000.0));
    }

    #[test]
    fn a_one_shot_ends_and_a_tuned_octave_plays_twice_as_fast() {
        let strike = |pitch| Strike {
            pitch,
            vel: 1.0,
            glide_from: None,
        };
        let p = SamplePatch::new(ramp(4800), false);
        let mut v = SampleVoice::start(&p, strike(60.0), 48000.0);
        let (mut l, mut r) = (vec![0.0; 4000], vec![0.0; 4000]);
        assert!(v.render(&p, 48000.0, &mut l, &mut r));
        assert!(l.iter().any(|s| s.abs() > 0.1));
        assert!(
            !v.render(&p, 48000.0, &mut l, &mut r),
            "it should stop at the end of the file"
        );

        let t = SamplePatch::new(ramp(4800), true);
        let mut high = SampleVoice::start(&t, strike(72.0), 48000.0);
        let (mut l, mut r) = (vec![0.0; 2300], vec![0.0; 2300]);
        assert!(high.render(&t, 48000.0, &mut l, &mut r));
        assert!(!high.render(&t, 48000.0, &mut l, &mut r));
    }
}
