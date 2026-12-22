//! Offline rendering: run the engine as fast as it will go, collect the
//! audio and the measurements, write a WAV.

use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;

use crate::engine::{Engine, PlayMode, Program, Shared};
use crate::fx::BandMeter;

pub const RENDER_RATE: u32 = 48000;

/// Measurements of one instrument, taken after its fader.
#[derive(Clone, Debug)]
pub struct ChannelStats {
    pub name: String,
    pub peak: f32,
    pub rms: f32,
    pub shares: [f32; 5],
    /// Share of the summed channel energy, 0..1.
    pub of_mix: f32,
}

#[derive(Clone, Debug)]
pub struct SectionStats {
    pub name: String,
    pub seconds: f32,
    pub rms: f32,
    pub peak: f32,
}

#[derive(Clone, Debug)]
pub struct Rendered {
    pub rate: u32,
    /// Interleaved stereo.
    pub samples: Vec<f32>,
    pub channels: Vec<ChannelStats>,
    pub sections: Vec<SectionStats>,
    pub premaster_peak: f32,
    pub master_peak: f32,
    pub master_rms: f32,
    pub master_shares: [f32; 5],
    /// Deepest gain reduction, linear: (glue compressor, limiter).
    pub gain_reduction: (f32, f32),
    /// Fraction of the time the limiter was working.
    pub limiter_activity: f32,
    pub seconds: f32,
    /// True when the render was cut at the length limit.
    pub truncated: bool,
}

/// Render a whole program once through, plus its tail.
pub fn render(program: &Arc<Program>, max_seconds: f32) -> Rendered {
    render_muted(program, max_seconds, 0)
}

/// Render with some channels silenced: bit `n` of `mutes` mutes channel `n`.
pub fn render_muted(program: &Arc<Program>, max_seconds: f32, mutes: u64) -> Rendered {
    const FRAMES: usize = 512;
    let rate = RENDER_RATE as f32;
    let mut engine = Engine::new(rate, Arc::new(Shared::default()));
    engine.enable_taps();
    drop(engine.load(Arc::clone(program)));
    engine.set_mutes(mutes);
    engine.play(0, PlayMode::Once);

    let rows = program.rows.len();
    let mut section_energy = vec![0.0f64; rows];
    let mut section_peak = vec![0.0f32; rows];
    let mut section_frames = vec![0u64; rows];
    let mut samples: Vec<f32> =
        Vec::with_capacity((program.seconds() as usize + 4) * RENDER_RATE as usize * 2);
    let mut block = [0.0f32; FRAMES * 2];
    let limit = (max_seconds * rate) as usize * 2;
    let mut quiet = 0;
    let mut tail = 0;
    let mut truncated = false;

    loop {
        let (row, _) = engine.position();
        let playing = engine.is_playing();
        engine.process(&mut block, 2);
        let mut energy = 0.0f64;
        let mut peak = 0.0f32;
        for s in &block {
            energy += f64::from(s * s);
            peak = peak.max(s.abs());
        }
        if playing && row < rows {
            section_energy[row] += energy;
            section_peak[row] = section_peak[row].max(peak);
            section_frames[row] += FRAMES as u64;
        }
        samples.extend_from_slice(&block);
        if !engine.is_playing() {
            // Let reverb and delay tails finish, but not forever.
            quiet = if peak < 0.0008 { quiet + 1 } else { 0 };
            tail += FRAMES;
            if quiet > 8 || tail > RENDER_RATE as usize * 12 {
                break;
            }
        }
        if samples.len() >= limit {
            truncated = engine.is_playing();
            break;
        }
        if program.rows.is_empty() {
            break;
        }
    }

    let frames = (samples.len() / 2) as u64;
    let default_meter = BandMeter::default();
    let taps = engine.taps();
    let meter = |i: usize| {
        taps.and_then(|t| t.channels.get(i))
            .unwrap_or(&default_meter)
    };
    let total: f64 = (0..program.channels.len()).map(|i| meter(i).total).sum();
    let channels = program
        .channels
        .iter()
        .enumerate()
        .map(|(i, ch)| {
            let m = meter(i);
            ChannelStats {
                name: ch.name.clone(),
                peak: m.peak,
                rms: m.rms(),
                shares: m.shares(),
                of_mix: if total > 0.0 {
                    (m.total / total) as f32
                } else {
                    0.0
                },
            }
        })
        .collect();
    let sections = program
        .rows
        .iter()
        .enumerate()
        .map(|(i, row)| SectionStats {
            name: row.name.clone(),
            seconds: section_frames[i] as f32 / rate,
            rms: if section_frames[i] > 0 {
                (section_energy[i] / (section_frames[i] * 2) as f64).sqrt() as f32
            } else {
                0.0
            },
            peak: section_peak[i],
        })
        .collect();
    let master = taps.map_or(default_meter, |t| t.master);
    Rendered {
        rate: RENDER_RATE,
        channels,
        sections,
        premaster_peak: taps.map_or(0.0, |t| t.premaster.peak),
        master_peak: master.peak,
        master_rms: master.rms(),
        master_shares: master.shares(),
        gain_reduction: engine.gain_reduction(),
        limiter_activity: engine.limiter_activity(frames),
        seconds: frames as f32 / rate,
        samples,
        truncated,
    }
}

/// 16-bit stereo WAV.
pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> io::Result<()> {
    let data_len = u32::try_from(samples.len() * 2)
        .map_err(|_| io::Error::other("render too long for a WAV file"))?;
    let mut w = BufWriter::new(std::fs::File::create(path)?);
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_len).to_le_bytes())?;
    w.write_all(b"WAVEfmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?;
    w.write_all(&2u16.to_le_bytes())?;
    w.write_all(&rate.to_le_bytes())?;
    w.write_all(&(rate * 4).to_le_bytes())?;
    w.write_all(&4u16.to_le_bytes())?;
    w.write_all(&16u16.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_len.to_le_bytes())?;
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        w.write_all(&v.to_le_bytes())?;
    }
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::compile;
    use crate::parse::load;

    fn rendered(src: &str) -> Rendered {
        let song = load(src).unwrap_or_else(|d| panic!("{d:?}"));
        render(&Arc::new(compile(&song)), 120.0)
    }

    #[test]
    fn a_beat_renders_to_bounded_audio_of_the_right_length() {
        let r = rendered(
            "bpm 120\ninst k kick.808\ninst h hat.closed\npattern a\n  k x . x .\n  h xxxx xxxx xxxx xxxx\n",
        );
        // One bar at 120 bpm is two seconds, plus a tail.
        assert!(r.seconds > 2.0 && r.seconds < 6.0, "{}", r.seconds);
        assert!(
            r.master_peak > 0.1 && r.master_peak <= 0.8901,
            "{}",
            r.master_peak
        );
        assert!(r.samples.iter().all(|s| s.is_finite()));
        assert_eq!(r.channels.len(), 2);
        assert!(r.channels[0].peak > r.channels[1].peak);
        // The kick is the low end, the hat the top.
        assert!(
            r.channels[0].shares[0] + r.channels[0].shares[1] > 0.8,
            "{:?}",
            r.channels[0].shares
        );
        assert!(
            r.channels[1].shares[3] + r.channels[1].shares[4] > 0.8,
            "{:?}",
            r.channels[1].shares
        );
        assert_eq!(r.sections.len(), 1);
        assert!((r.sections[0].seconds - 2.0).abs() < 0.05);
    }

    #[test]
    fn rendering_is_deterministic() {
        let src = "inst k kick.909\ninst b bass.acid\npattern a\n  k x . x?50 .\n  b 1 3~ 5 1'\n";
        assert_eq!(rendered(src).samples, rendered(src).samples);
    }

    #[test]
    fn an_empty_song_renders_nothing_and_does_not_hang() {
        let r = render(&Arc::new(Program::empty()), 10.0);
        assert!(r.seconds < 1.0);
    }

    #[test]
    fn every_sound_in_the_library_plays_in_a_song() {
        for s in crate::sounds::library() {
            let src = format!("bpm 140\ninst a {}\npattern p\n  a x . x .\n", s.name);
            let r = rendered(&src);
            assert!(
                r.channels[0].peak > 0.003,
                "{} is silent: {}",
                s.name,
                r.channels[0].peak
            );
            assert!(r.master_peak <= 0.8901, "{} clips", s.name);
            assert!(
                r.samples.iter().all(|x| x.is_finite()),
                "{} is not finite",
                s.name
            );
        }
    }
}
