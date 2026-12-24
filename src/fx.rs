//! Channel-strip and master effects: tempo delay, chorus, bit crusher, glue
//! compressor, look-ahead limiter, and the band meter the mix report reads.

use crate::dsp::{DelayLine, Lfo, OnePole, Svf, flush};

/// Stereo ping-pong delay with a darkening, thinning feedback path so
/// repeats recede instead of piling up.
#[derive(Debug)]
pub struct PingPong {
    l: DelayLine,
    r: DelayLine,
    damp_l: OnePole,
    damp_r: OnePole,
    low_l: OnePole,
    low_r: OnePole,
    samples: f32,
    target: f32,
    feedback: f32,
}

impl PingPong {
    pub fn new(sr: f32) -> Self {
        let max = (sr * 2.5) as usize;
        let mut d = Self {
            l: DelayLine::new(max),
            r: DelayLine::new(max),
            damp_l: OnePole::default(),
            damp_r: OnePole::default(),
            low_l: OnePole::default(),
            low_r: OnePole::default(),
            samples: sr * 0.375,
            target: sr * 0.375,
            feedback: 0.4,
        };
        for f in [&mut d.damp_l, &mut d.damp_r] {
            f.set_cutoff(4200.0, sr);
        }
        for f in [&mut d.low_l, &mut d.low_r] {
            f.set_cutoff(180.0, sr);
        }
        d
    }

    pub fn configure(&mut self, seconds: f32, feedback: f32, sr: f32) {
        self.target = (seconds * sr).clamp(32.0, sr * 2.4);
        self.feedback = feedback.clamp(0.0, 0.9);
    }

    pub fn clear(&mut self) {
        self.l.clear();
        self.r.clear();
        for f in [
            &mut self.damp_l,
            &mut self.damp_r,
            &mut self.low_l,
            &mut self.low_r,
        ] {
            f.clear();
        }
        self.samples = self.target;
    }

    /// Wet signal only.
    #[inline]
    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        // Glide to a new time rather than jump, so a tempo change bends the
        // repeats like tape instead of clicking.
        self.samples += (self.target - self.samples) * 0.0004;
        let dl = self.l.read_frac(self.samples);
        let dr = self.r.read_frac(self.samples);
        let fl = self.damp_l.process(dl);
        let fr = self.damp_r.process(dr);
        let fl = fl - self.low_l.process(fl);
        let fr = fr - self.low_r.process(fr);
        // The left line is fed by the input and by the right line's output:
        // each repeat lands on the other side.
        self.l.write(flush((l + r) * 0.5 + fr * self.feedback));
        self.r.write(flush(fl * self.feedback));
        (dl, dr)
    }
}

/// Two modulated taps per side: thickening rather than vibrato.
#[derive(Debug)]
pub struct Chorus {
    l: DelayLine,
    r: DelayLine,
    lfo_a: Lfo,
    lfo_b: Lfo,
    base: f32,
    depth: f32,
}

impl Chorus {
    fn lfos(sr: f32) -> (Lfo, Lfo) {
        (Lfo::new(0.33, sr, 0.0), Lfo::new(0.47, sr, 0.25))
    }

    /// As new, without allocating.
    pub fn reset(&mut self, sr: f32) {
        self.clear();
        (self.lfo_a, self.lfo_b) = Self::lfos(sr);
    }

    pub fn new(sr: f32) -> Self {
        Self {
            l: DelayLine::new((sr * 0.05) as usize),
            r: DelayLine::new((sr * 0.05) as usize),
            lfo_a: Self::lfos(sr).0,
            lfo_b: Self::lfos(sr).1,
            base: sr * 0.012,
            depth: sr * 0.0035,
        }
    }

    pub fn clear(&mut self) {
        self.l.clear();
        self.r.clear();
    }

    #[inline]
    pub fn process(&mut self, l: f32, r: f32, mix: f32) -> (f32, f32) {
        let a = self.lfo_a.tick();
        let b = self.lfo_b.tick();
        self.l.write(l);
        self.r.write(r);
        let wl = self.l.read_frac(self.base + self.depth * a)
            + self.l.read_frac(self.base * 1.6 + self.depth * b);
        let wr = self.r.read_frac(self.base + self.depth * b)
            + self.r.read_frac(self.base * 1.6 - self.depth * a);
        let wet = mix * 0.6;
        (
            l * (1.0 - wet * 0.4) + wl * wet,
            r * (1.0 - wet * 0.4) + wr * wet,
        )
    }
}

/// Sample-rate and bit-depth reduction.
#[derive(Clone, Copy, Debug, Default)]
pub struct Crusher {
    hold_l: f32,
    hold_r: f32,
    count: f32,
}

impl Crusher {
    #[inline]
    pub fn process(&mut self, l: f32, r: f32, amount: f32) -> (f32, f32) {
        // amount 0..1 → hold 1..24 samples and 16..5 bits.
        let period = 1.0 + amount * amount * 23.0;
        self.count += 1.0;
        if self.count >= period {
            self.count -= period;
            let steps = (16.0 - amount * 11.0).exp2();
            self.hold_l = (l * steps).round() / steps;
            self.hold_r = (r * steps).round() / steps;
        }
        (self.hold_l, self.hold_r)
    }
}

/// Stereo-linked compressor for the master: gentle ratio, slow enough to let
/// drums through, there to make separate sounds read as one record.
#[derive(Clone, Copy, Debug)]
pub struct Glue {
    env: f32,
    attack: f32,
    release: f32,
    pub threshold: f32,
    pub ratio: f32,
    pub makeup: f32,
    /// Smallest gain applied so far; the mix report reads it.
    pub min_gain: f32,
}

impl Glue {
    pub fn new(sr: f32) -> Self {
        Self {
            env: 0.0,
            attack: (-1.0 / (0.012 * sr)).exp(),
            release: (-1.0 / (0.16 * sr)).exp(),
            threshold: 0.32,
            ratio: 2.0,
            makeup: 1.2,
            min_gain: 1.0,
        }
    }

    /// Take one frame in and give the gain for it, make-up included.
    #[inline]
    pub fn step(&mut self, l: f32, r: f32) -> f32 {
        let x = l.abs().max(r.abs());
        let c = if x > self.env {
            self.attack
        } else {
            self.release
        };
        self.env = x + (self.env - x) * c;
        let g = if self.env > self.threshold {
            (self.env / self.threshold).powf(1.0 / self.ratio - 1.0)
        } else {
            1.0
        };
        self.min_gain = self.min_gain.min(g);
        g * self.makeup
    }

    #[inline]
    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let g = self.step(l, r);
        (l * g, r * g)
    }
}

/// Frames by which the limiter's output trails its input.
pub const LOOKAHEAD: usize = 64;

/// Look-ahead brickwall limiter. The gain falls before the peak arrives, so
/// nothing clips and nothing clicks.
#[derive(Debug)]
pub struct Limiter {
    buf_l: [f32; LOOKAHEAD],
    buf_r: [f32; LOOKAHEAD],
    pos: usize,
    target: f32,
    gain: f32,
    release: f32,
    attack: f32,
    pub ceiling: f32,
    /// Smallest gain applied so far.
    pub min_gain: f32,
    /// Samples on which the limiter was reducing gain.
    pub active: u64,
}

impl Limiter {
    pub fn new(sr: f32) -> Self {
        Self {
            buf_l: [0.0; LOOKAHEAD],
            buf_r: [0.0; LOOKAHEAD],
            pos: 0,
            target: 1.0,
            gain: 1.0,
            release: (-1.0 / (0.09 * sr)).exp(),
            attack: (-1.0 / (LOOKAHEAD as f32 / 5.0)).exp(),
            ceiling: 0.89,
            min_gain: 1.0,
            active: 0,
        }
    }

    /// The gain being applied right now, 1 when idle.
    pub fn gain(&self) -> f32 {
        self.gain.min(1.0)
    }

    /// Take one frame in and give the gain for the frame that came
    /// [`LOOKAHEAD`] before it.
    #[inline]
    pub fn step(&mut self, peak: f32) -> f32 {
        let need = if peak > self.ceiling {
            self.ceiling / peak
        } else {
            1.0
        };
        self.target = need.min(1.0 + (self.target - 1.0) * self.release);
        self.gain = self.target + (self.gain - self.target) * self.attack;
        let g = self.gain.min(1.0);
        if g < 0.999 {
            self.active += 1;
            self.min_gain = self.min_gain.min(g);
        }
        g
    }

    #[inline]
    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let g = self.step(l.abs().max(r.abs()));
        let (dl, dr) = (self.buf_l[self.pos], self.buf_r[self.pos]);
        self.buf_l[self.pos] = l;
        self.buf_r[self.pos] = r;
        self.pos = (self.pos + 1) % LOOKAHEAD;
        (
            (dl * g).clamp(-self.ceiling, self.ceiling),
            (dr * g).clamp(-self.ceiling, self.ceiling),
        )
    }
}

/// Edges of the five bands the mix report speaks in.
pub const BAND_EDGES: [f32; 4] = [60.0, 250.0, 2000.0, 6000.0];
pub const BAND_NAMES: [&str; 5] = ["sub", "bass", "mid", "high", "air"];

/// Energy in five bands, measured by cascaded crossovers.
#[derive(Clone, Copy, Debug, Default)]
pub struct BandMeter {
    low: [[Svf; 2]; 4],
    high: [[Svf; 2]; 4],
    pub energy: [f64; 5],
    pub total: f64,
    pub peak: f32,
    pub samples: u64,
}

impl BandMeter {
    pub fn new(sr: f32) -> Self {
        let mut m = Self::default();
        for (i, edge) in BAND_EDGES.iter().enumerate() {
            for k in 0..2 {
                m.low[i][k].set(*edge, 0.707, sr);
                m.high[i][k].set(*edge, 0.707, sr);
            }
        }
        m
    }

    #[inline]
    pub fn push(&mut self, l: f32, r: f32) {
        let x = (l + r) * 0.5;
        self.peak = self.peak.max(l.abs()).max(r.abs());
        self.total += f64::from(l * l + r * r) * 0.5;
        self.samples += 1;
        let mut rest = x;
        for i in 0..4 {
            let lo = self.low[i][0].lowpass(rest);
            let lo = self.low[i][1].lowpass(lo);
            let hi = self.high[i][0].highpass(rest);
            rest = self.high[i][1].highpass(hi);
            self.energy[i] += f64::from(lo * lo);
        }
        self.energy[4] += f64::from(rest * rest);
    }

    /// Share of the energy in each band, summing to one.
    pub fn shares(&self) -> [f32; 5] {
        let sum: f64 = self.energy.iter().sum();
        let mut out = [0.0; 5];
        if sum > 0.0 {
            for (o, e) in out.iter_mut().zip(self.energy) {
                *o = (e / sum) as f32;
            }
        }
        out
    }

    pub fn rms(&self) -> f32 {
        if self.samples == 0 {
            0.0
        } else {
            (self.total / self.samples as f64).sqrt() as f32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn limiter_never_exceeds_its_ceiling() {
        let sr = 48000.0;
        let mut lim = Limiter::new(sr);
        let mut peak = 0.0f32;
        for i in 0..48000 {
            let x = (TAU * 110.0 * i as f32 / sr).sin() * if i > 10000 { 4.0 } else { 0.3 };
            let (l, r) = lim.process(x, -x);
            peak = peak.max(l.abs()).max(r.abs());
        }
        assert!(peak <= 0.8901, "{peak}");
        assert!(lim.min_gain < 0.3);
    }

    #[test]
    fn band_meter_puts_tones_in_the_right_band() {
        let sr = 48000.0;
        for (hz, want) in [(40.0, 0), (120.0, 1), (800.0, 2), (3500.0, 3), (11000.0, 4)] {
            let mut m = BandMeter::new(sr);
            for i in 0..48000 {
                let x = (TAU * hz * i as f32 / sr).sin();
                m.push(x, x);
            }
            let s = m.shares();
            let best = (0..5).max_by(|a, b| s[*a].total_cmp(&s[*b])).unwrap();
            assert_eq!(best, want, "{hz} Hz → {s:?}");
            assert!(s[want] > 0.7, "{hz} Hz → {s:?}");
        }
    }

    #[test]
    fn ping_pong_alternates_sides() {
        let sr = 48000.0;
        let mut d = PingPong::new(sr);
        d.configure(0.1, 0.5, sr);
        d.clear();
        let mut first = (0.0f32, 0.0f32);
        let mut second = (0.0f32, 0.0f32);
        for i in 0..(sr as usize / 2) {
            let x = if i == 0 { 1.0 } else { 0.0 };
            let (l, r) = d.process(x, x);
            if (4700..4900).contains(&i) {
                first = (first.0.max(l.abs()), first.1.max(r.abs()));
            }
            if (9500..9700).contains(&i) {
                second = (second.0.max(l.abs()), second.1.max(r.abs()));
            }
        }
        assert!(first.0 > 0.3 && first.1 < 0.01, "{first:?}");
        assert!(second.1 > 0.05 && second.0 < 0.01, "{second:?}");
    }
}
