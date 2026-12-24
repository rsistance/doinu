//! Writing WAV files a studio can take: 16 or 24 bit PCM, or 32 bit float.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::dsp::Rng;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    /// Dithered, for a final copy.
    Pcm16,
    Pcm24,
    /// Holds levels over full scale, so nothing before the master can clip.
    Float32,
}

impl Depth {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "16" => Some(Self::Pcm16),
            "24" => Some(Self::Pcm24),
            "32" | "32f" => Some(Self::Float32),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Pcm16 => "16 bit",
            Self::Pcm24 => "24 bit",
            Self::Float32 => "32 bit float",
        }
    }

    fn bytes(self) -> u16 {
        match self {
            Self::Pcm16 => 2,
            Self::Pcm24 => 3,
            Self::Float32 => 4,
        }
    }
}

/// Writes interleaved stereo as it comes.
#[derive(Debug)]
pub struct WavWriter {
    out: BufWriter<File>,
    depth: Depth,
    dither: Rng,
    promised: u64,
    written: u64,
    clipped: u64,
}

impl WavWriter {
    /// `frames` goes into the header, so it has to be known up front.
    pub fn create(path: &Path, frames: usize, rate: u32, depth: Depth) -> io::Result<Self> {
        let width = depth.bytes();
        let data = (frames as u64) * 2 * u64::from(width);
        let len = u32::try_from(data)
            .ok()
            .filter(|n| *n < u32::MAX - 64)
            .ok_or_else(|| io::Error::other("render too long for a WAV file"))?;
        let mut out = BufWriter::new(File::create(path)?);
        let float = depth == Depth::Float32;
        // Float data carries an extended format chunk and a frame count.
        let (fmt, fact) = if float { (18u32, 12u32) } else { (16, 0) };
        out.write_all(b"RIFF")?;
        out.write_all(&(4 + 8 + fmt + fact + 8 + len + (len & 1)).to_le_bytes())?;
        out.write_all(b"WAVEfmt ")?;
        out.write_all(&fmt.to_le_bytes())?;
        out.write_all(&(if float { 3u16 } else { 1 }).to_le_bytes())?;
        out.write_all(&2u16.to_le_bytes())?;
        out.write_all(&rate.to_le_bytes())?;
        out.write_all(&(rate * 2 * u32::from(width)).to_le_bytes())?;
        out.write_all(&(2 * width).to_le_bytes())?;
        out.write_all(&(8 * width).to_le_bytes())?;
        if float {
            out.write_all(&0u16.to_le_bytes())?;
            out.write_all(b"fact")?;
            out.write_all(&4u32.to_le_bytes())?;
            out.write_all(&(frames as u32).to_le_bytes())?;
        }
        out.write_all(b"data")?;
        out.write_all(&len.to_le_bytes())?;
        Ok(Self {
            out,
            depth,
            dither: Rng::new(0xD17_4E12),
            promised: frames as u64 * 2,
            written: 0,
            clipped: 0,
        })
    }

    pub fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        self.written += samples.len() as u64;
        for s in samples {
            if self.depth == Depth::Float32 {
                self.out.write_all(&s.to_le_bytes())?;
                continue;
            }
            self.clipped += u64::from(s.abs() > 1.0);
            if self.depth == Depth::Pcm16 {
                // Triangular dither turns rounding error into plain faint
                // noise; digital silence stays silent.
                let noise = if *s == 0.0 {
                    0.0
                } else {
                    self.dither.unit() - self.dither.unit()
                };
                let v = (s * 32_768.0 + noise).round().clamp(-32_768.0, 32_767.0) as i16;
                self.out.write_all(&v.to_le_bytes())?;
            } else {
                let v = (f64::from(*s) * 8_388_608.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                self.out.write_all(&v.to_le_bytes()[..3])?;
            }
        }
        Ok(())
    }

    /// Finish the file. Returns how many samples were over full scale.
    pub fn finish(mut self) -> io::Result<u64> {
        if self.written != self.promised {
            return Err(io::Error::other(format!(
                "wrote {} samples where the header says {}",
                self.written, self.promised
            )));
        }
        if self.written * u64::from(self.depth.bytes()) % 2 == 1 {
            self.out.write_all(&[0])?;
        }
        self.out.flush()?;
        Ok(self.clipped)
    }
}

/// Write a whole file at once. Returns how many samples were over full scale.
pub fn write_wav(path: &Path, samples: &[f32], rate: u32, depth: Depth) -> io::Result<u64> {
    let mut w = WavWriter::create(path, samples.len() / 2, rate, depth)?;
    w.write(samples)?;
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::sample::load_wav;

    #[test]
    fn every_depth_reads_back_what_was_written() {
        let samples: Vec<f32> = (0..2000).map(|i| (i as f32 * 0.05).sin() * 0.7).collect();
        for (depth, error) in [
            (Depth::Pcm16, 2.1 / 32_768.0),
            (Depth::Pcm24, 1.0 / 8_388_608.0),
            (Depth::Float32, 0.0),
        ] {
            let path =
                std::env::temp_dir().join(format!("doinu-wav-{}-{depth:?}", std::process::id()));
            assert_eq!(write_wav(&path, &samples, 44_100, depth).unwrap(), 0);
            let bytes = std::fs::read(&path).unwrap();
            let riff = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            assert_eq!(riff as usize + 8, bytes.len());
            let back = load_wav(&path).unwrap();
            std::fs::remove_file(&path).ok();
            assert_eq!((back.rate, back.l.len()), (44_100.0, 1000));
            for (i, frame) in samples.chunks(2).enumerate() {
                assert!((back.l[i] - frame[0]).abs() <= error, "{depth:?}");
                assert!((back.r[i] - frame[1]).abs() <= error, "{depth:?}");
            }
        }
    }

    #[test]
    fn levels_over_full_scale_are_counted_and_do_not_wrap() {
        let path = std::env::temp_dir().join(format!("doinu-over-{}", std::process::id()));
        assert_eq!(
            write_wav(&path, &[1.5, -1.5], 48_000, Depth::Pcm24).unwrap(),
            2
        );
        let back = load_wav(&path).unwrap();
        assert!(back.l[0] > 0.99 && back.r[0] < -0.99);
        write_wav(&path, &[1.5, -1.5], 48_000, Depth::Float32).unwrap();
        assert_eq!(load_wav(&path).unwrap().l[0], 1.5);
        std::fs::remove_file(&path).ok();
    }
}
