//! Loudness the way streaming services and mastering engineers state it:
//! integrated LUFS, loudness range and true peak (ITU-R BS.1770, EBU R128).

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loudness {
    /// Gated loudness of the whole programme, LUFS. `-inf` for silence.
    pub integrated: f32,
    /// Loudest three seconds, LUFS.
    pub short_max: f32,
    /// Difference between the loud and the quiet parts, LU.
    pub range: f32,
    /// Highest level between the samples as well as on them, dBTP.
    pub true_peak: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    #[inline]
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two filters of the K curve, for any sample rate. The standard prints
/// coefficients for 48 kHz only; these are the analogue values behind them.
fn k_weighting(rate: f64) -> [Biquad; 2] {
    let (f, q) = (1_681.974_450_955_533, 0.707_175_236_955_419_6);
    let k = (PI * f / rate).tan();
    let vh = 10f64.powf(3.999_843_853_973_347 / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad {
        b: [
            (vh + vb * k / q + k * k) / a0,
            2.0 * (k * k - vh) / a0,
            (vh - vb * k / q + k * k) / a0,
        ],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    let (f, q) = (38.135_470_876_024_44, 0.500_327_037_323_877_3);
    let k = (PI * f / rate).tan();
    let a0 = 1.0 + k / q + k * k;
    let highpass = Biquad {
        b: [1.0, -2.0, 1.0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    [shelf, highpass]
}

fn lufs(power: f64) -> f64 {
    -0.691 + 10.0 * power.log10()
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

/// Mean power of the blocks louder than `below` LU under the average of
/// everything above the absolute gate, and those blocks.
fn gated(blocks: &[f64], below: f64) -> Vec<f64> {
    let heard: Vec<f64> = blocks
        .iter()
        .copied()
        .filter(|p| lufs(*p) > -70.0)
        .collect();
    let gate = lufs(mean(&heard)) - below;
    heard.into_iter().filter(|p| lufs(*p) > gate).collect()
}

/// Measure interleaved stereo.
pub fn measure(samples: &[f32], rate: u32) -> Loudness {
    let mut filters = [k_weighting(f64::from(rate)); 2];
    // Powers of successive tenths of a second; both windows are built of them.
    let hop = (rate as usize / 10).max(1);
    let tenths: Vec<f64> = samples
        .chunks_exact(hop * 2)
        .map(|chunk| {
            let mut sum = 0.0;
            for frame in chunk.chunks_exact(2) {
                for (x, stages) in frame.iter().zip(&mut filters) {
                    let y = stages.iter_mut().fold(f64::from(*x), |v, f| f.tick(v));
                    sum += y * y;
                }
            }
            sum / hop as f64
        })
        .collect();
    let momentary: Vec<f64> = tenths.windows(4).map(mean).collect();
    let short: Vec<f64> = tenths.windows(30).map(mean).collect();
    // Shorter than one window: take what there is.
    let whole = [mean(&tenths)];
    let momentary = if momentary.is_empty() {
        &whole[..]
    } else {
        &momentary
    };

    let mut spread = gated(&short, 20.0);
    spread.sort_by(f64::total_cmp);
    let at = |q: f64| {
        spread
            .get(((spread.len().max(1) - 1) as f64 * q).round() as usize)
            .map_or(0.0, |p| lufs(*p))
    };
    let loudest = short.iter().copied().fold(0.0, f64::max);
    Loudness {
        integrated: lufs(mean(&gated(momentary, 10.0))) as f32,
        short_max: lufs(if short.is_empty() { whole[0] } else { loudest }) as f32,
        range: (at(0.95) - at(0.10)) as f32,
        true_peak: 20.0 * true_peak(samples).log10(),
    }
}

const TAPS: usize = 24;

/// Highest absolute level of the reconstructed waveform, linear: four times
/// oversampled with a windowed sinc.
pub fn true_peak(samples: &[f32]) -> f32 {
    let mut phases = [[0.0f32; TAPS]; 3];
    for (p, taps) in phases.iter_mut().enumerate() {
        let shift = (p + 1) as f64 / 4.0;
        for (i, t) in taps.iter_mut().enumerate() {
            let x = i as f64 - (TAPS / 2 - 1) as f64 - shift;
            let window = (PI * x / TAPS as f64).cos().powi(2);
            *t = ((PI * x).sin() / (PI * x) * window) as f32;
        }
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
    }
    let mut peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    for side in 0..2 {
        // Silence on both ends, so a peak at the edge is reconstructed too.
        let mut x = vec![0.0f32; TAPS];
        x.extend(samples.iter().skip(side).step_by(2));
        x.resize(x.len() + TAPS, 0.0);
        for w in x.windows(TAPS) {
            for taps in &phases {
                let y: f32 = w.iter().zip(taps).map(|(a, b)| a * b).sum();
                peak = peak.max(y.abs());
            }
        }
    }
    peak
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, amp: f64, seconds: f64, rate: u32, phase: f64) -> Vec<f32> {
        (0..(seconds * f64::from(rate)) as usize)
            .flat_map(|i| {
                let x = (amp * (2.0 * PI * hz * i as f64 / f64::from(rate) + phase).sin()) as f32;
                [x, x]
            })
            .collect()
    }

    /// EBU Tech 3341, case 1 and 2: a stereo 1 kHz sine at -23 dBFS reads
    /// -23 LUFS, at every sample rate.
    #[test]
    fn a_reference_tone_reads_its_own_level() {
        for rate in [44_100, 48_000, 96_000] {
            for db in [-23.0, -33.0] {
                let m = measure(&tone(1000.0, 10f64.powf(db / 20.0), 20.0, rate, 0.0), rate);
                assert!((f64::from(m.integrated) - db).abs() < 0.1, "{rate} {m:?}");
                assert!((f64::from(m.short_max) - db).abs() < 0.1, "{rate} {m:?}");
                assert!(m.range < 0.1, "{m:?}");
            }
        }
    }

    /// EBU Tech 3341, case 3: quiet passages fall below the relative gate.
    #[test]
    fn quiet_passages_do_not_drag_the_loudness_down() {
        let mut x = tone(1000.0, 10f64.powf(-36.0 / 20.0), 10.0, 48_000, 0.0);
        x.extend(tone(1000.0, 10f64.powf(-23.0 / 20.0), 60.0, 48_000, 0.0));
        x.extend(tone(1000.0, 10f64.powf(-36.0 / 20.0), 10.0, 48_000, 0.0));
        let m = measure(&x, 48_000);
        assert!((m.integrated + 23.0).abs() < 0.1, "{m:?}");
    }

    /// EBU Tech 3342, case 1: 20 s at -20 then 20 s at -30 is 10 LU.
    #[test]
    fn range_is_the_step_between_two_levels() {
        let mut x = tone(1000.0, 0.1, 20.0, 48_000, 0.0);
        x.extend(tone(1000.0, 10f64.powf(-30.0 / 20.0), 20.0, 48_000, 0.0));
        let m = measure(&x, 48_000);
        assert!((m.range - 10.0).abs() < 1.0, "{m:?}");
    }

    #[test]
    fn true_peak_finds_what_falls_between_samples() {
        // A quarter-rate sine sampled 45° off its crest: samples say -3 dB.
        let x = tone(12_000.0, 0.5, 0.5, 48_000, PI / 4.0);
        let sample = x.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((sample - 0.3536).abs() < 0.001);
        assert!((true_peak(&x[..]) - 0.5).abs() < 0.03, "{}", true_peak(&x));
    }

    #[test]
    fn silence_is_silent() {
        let m = measure(&vec![0.0; 96_000], 48_000);
        assert!(!m.integrated.is_finite() || m.integrated < -100.0, "{m:?}");
        assert!(!m.integrated.is_nan() && m.range == 0.0, "{m:?}");
    }
}
