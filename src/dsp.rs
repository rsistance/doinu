//! DSP primitives. The core of this file is ported from durundi's
//! `engine/dsp.rs`; the envelope, the multi-mode filter outputs and the
//! saturators were added for a tracker that needs drums and basses as much as
//! it needs long tails.

use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug)]
pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(seed | 1)
    }

    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    pub fn unit(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / 16_777_216.0
    }

    pub fn bipolar(&mut self) -> f32 {
        self.unit() * 2.0 - 1.0
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct OnePole {
    z: f32,
    a: f32,
}

impl OnePole {
    pub fn set_cutoff(&mut self, hz: f32, sr: f32) {
        self.a = (-TAU * hz.clamp(1.0, sr * 0.49) / sr).exp();
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        self.z = x * (1.0 - self.a) + self.z * self.a;
        self.z
    }

    pub fn clear(&mut self) {
        self.z = 0.0;
    }
}

/// The three outputs of one state-variable filter step.
#[derive(Clone, Copy, Debug)]
pub struct SvfOut {
    pub low: f32,
    pub band: f32,
    pub high: f32,
}

/// TPT state-variable filter: stable under fast cutoff modulation, which a
/// filter envelope on a bass is.
#[derive(Clone, Copy, Default, Debug)]
pub struct Svf {
    ic1: f32,
    ic2: f32,
    g: f32,
    k: f32,
    a1: f32,
    a2: f32,
    a3: f32,
}

impl Svf {
    pub fn set(&mut self, cutoff: f32, q: f32, sr: f32) {
        let f = cutoff.clamp(10.0, sr * 0.45);
        self.g = (PI * f / sr).tan();
        self.k = 1.0 / q.max(0.05);
        self.a1 = 1.0 / (1.0 + self.g * (self.g + self.k));
        self.a2 = self.g * self.a1;
        self.a3 = self.g * self.a2;
    }

    #[inline]
    pub fn tick(&mut self, x: f32) -> SvfOut {
        let v3 = x - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        SvfOut {
            low: v2,
            band: v1,
            high: x - self.k * v1 - v2,
        }
    }

    #[inline]
    pub fn lowpass(&mut self, x: f32) -> f32 {
        self.tick(x).low
    }

    #[inline]
    pub fn highpass(&mut self, x: f32) -> f32 {
        self.tick(x).high
    }

    /// Band-pass with unity gain at the centre frequency. The raw state
    /// variable peaks at Q, so a resonant filter fed noise is a Q-times
    /// amplifier — which is how a drum blows past full scale.
    #[inline]
    pub fn bandpass(&mut self, x: f32) -> f32 {
        self.tick(x).band * self.k
    }

    pub fn clear(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }
}

#[derive(Debug)]
pub struct DelayLine {
    buf: Vec<f32>,
    w: usize,
}

impl DelayLine {
    pub fn new(max_samples: usize) -> Self {
        Self {
            buf: vec![0.0; max_samples.max(4).next_power_of_two()],
            w: 0,
        }
    }

    #[inline]
    pub fn write(&mut self, x: f32) {
        let mask = self.buf.len() - 1;
        if let Some(slot) = self.buf.get_mut(self.w & mask) {
            *slot = x;
        }
        self.w = (self.w + 1) & mask;
    }

    #[inline]
    pub fn read_frac(&self, delay: f32) -> f32 {
        let len = self.buf.len();
        let mask = len - 1;
        let d = delay.clamp(1.0, (len - 2) as f32);
        let i = d.floor();
        let frac = d - i;
        let r = (self.w + len - i as usize - 1) & mask;
        let r1 = (r + mask) & mask;
        self.buf[r] * (1.0 - frac) + self.buf[r1] * frac
    }

    pub fn clear(&mut self) {
        self.buf.fill(0.0);
    }
}

#[derive(Debug)]
pub struct Allpass {
    line: DelayLine,
    delay: f32,
    g: f32,
}

impl Allpass {
    pub fn new(delay: usize, g: f32) -> Self {
        Self {
            line: DelayLine::new(delay + 4),
            delay: delay as f32,
            g,
        }
    }

    pub fn process(&mut self, x: f32) -> f32 {
        let d = self.line.read_frac(self.delay);
        let v = x + self.g * d;
        self.line.write(v);
        d - self.g * v
    }

    pub fn clear(&mut self) {
        self.line.clear();
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Lfo {
    phase: f32,
    inc: f32,
}

impl Lfo {
    pub fn new(hz: f32, sr: f32, phase: f32) -> Self {
        Self {
            phase,
            inc: hz / sr,
        }
    }

    pub fn set_rate(&mut self, hz: f32, sr: f32) {
        self.inc = hz / sr;
    }

    #[inline]
    pub fn tick(&mut self) -> f32 {
        self.advance(1.0)
    }

    /// Advance by `n` samples at once, for control-rate modulation.
    #[inline]
    pub fn advance(&mut self, n: f32) -> f32 {
        self.phase += self.inc * n;
        self.phase -= self.phase.floor();
        sine_at(self.phase)
    }
}

#[inline]
pub fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

#[inline]
pub fn midi_to_hz(pitch: f32) -> f32 {
    440.0 * ((pitch - 69.0) / 12.0).exp2()
}

#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[inline]
pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-9).log10()
}

const SINE_BITS: usize = 12;
const SINE_LEN: usize = 1 << SINE_BITS;

static SINE: std::sync::LazyLock<Vec<f32>> = std::sync::LazyLock::new(|| {
    (0..=SINE_LEN)
        .map(|i| (TAU * i as f32 / SINE_LEN as f32).sin())
        .collect()
});

/// Sine of a phase measured in cycles. Any real phase is accepted.
#[inline]
pub fn sine_at(phase: f32) -> f32 {
    let t: &[f32] = &SINE;
    let p = phase - phase.floor();
    let x = p * SINE_LEN as f32;
    let i = (x as usize).min(SINE_LEN - 1);
    let frac = x - i as f32;
    t[i] * (1.0 - frac) + t[i + 1] * frac
}

/// Per-sample multiplier that decays a signal to 1/e in `seconds`.
#[inline]
pub fn decay_coef(seconds: f32, sr: f32) -> f32 {
    (-1.0 / (seconds.max(0.0005) * sr)).exp()
}

/// A one-pole DC blocker. Anything with a feedback loop or an asymmetric
/// saturator needs one.
#[derive(Clone, Copy, Default, Debug)]
pub struct DcBlock {
    x1: f32,
    y1: f32,
}

impl DcBlock {
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = x - self.x1 + 0.9975 * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }

    pub fn clear(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }
}

/// Cheap tanh-shaped saturator: exact at 0, bounded to ±1, monotonic.
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    let x = x.clamp(-3.0, 3.0);
    x * (27.0 + x * x) / (27.0 + 9.0 * x * x)
}

/// Saturation with a drive amount in 0..1 that keeps quiet signals at about
/// the same level, so turning drive up adds harmonics rather than volume.
#[inline]
pub fn drive(x: f32, amount: f32) -> f32 {
    if amount <= 0.0 {
        return x;
    }
    let pre = 1.0 + amount * 9.0;
    soft_clip(x * pre) / soft_clip(pre).max(0.3) * (1.0 - amount * 0.35)
}

#[inline]
pub fn flush(x: f32) -> f32 {
    if x.abs() < 1e-18 || !x.is_finite() {
        0.0
    } else {
        x
    }
}

/// Seconds for each stage of an envelope, and the level it holds at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Env {
    pub a: f32,
    pub d: f32,
    pub s: f32,
    pub r: f32,
}

impl Env {
    pub const fn new(a: f32, d: f32, s: f32, r: f32) -> Self {
        Self { a, d, s, r }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Stage {
    #[default]
    Idle,
    Attack,
    Decay,
    Release,
}

/// ADSR with a linear attack and exponential decay and release — the shape
/// analogue envelopes have, and the reason a short decay sounds plucked
/// rather than gated.
#[derive(Clone, Copy, Debug, Default)]
pub struct Adsr {
    stage: Stage,
    level: f32,
    attack_inc: f32,
    decay_coef: f32,
    release_coef: f32,
    sustain: f32,
}

impl Adsr {
    pub fn trigger(&mut self, env: Env, sr: f32) {
        self.configure(env, sr);
        self.stage = Stage::Attack;
    }

    /// Re-read the envelope times without restarting, so a knob moved while
    /// a note sounds is heard.
    pub fn configure(&mut self, env: Env, sr: f32) {
        self.attack_inc = 1.0 / (env.a.max(0.0005) * sr);
        self.decay_coef = decay_coef(env.d * 0.35, sr);
        self.release_coef = decay_coef(env.r * 0.3, sr);
        self.sustain = env.s.clamp(0.0, 1.0);
    }

    pub fn release(&mut self) {
        if self.stage != Stage::Idle {
            self.stage = Stage::Release;
        }
    }

    pub fn is_idle(&self) -> bool {
        self.stage == Stage::Idle
    }

    pub fn is_released(&self) -> bool {
        matches!(self.stage, Stage::Release | Stage::Idle)
    }

    pub fn level(&self) -> f32 {
        self.level
    }

    #[inline]
    pub fn tick(&mut self) -> f32 {
        match self.stage {
            Stage::Idle => {}
            Stage::Attack => {
                self.level += self.attack_inc;
                if self.level >= 1.0 {
                    self.level = 1.0;
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => {
                self.level = self.sustain + (self.level - self.sustain) * self.decay_coef;
            }
            Stage::Release => {
                self.level *= self.release_coef;
                if self.level < 1e-4 {
                    self.level = 0.0;
                    self.stage = Stage::Idle;
                }
            }
        }
        self.level
    }

    /// Advance `n` samples and return the last level; for control-rate use.
    pub fn advance(&mut self, n: usize) -> f32 {
        for _ in 0..n {
            self.tick();
        }
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_table_matches_std() {
        for i in 0..200 {
            let p = i as f32 / 200.0;
            assert!((sine_at(p) - (p * TAU).sin()).abs() < 1e-3);
        }
        assert!(sine_at(-0.25) < -0.99);
        assert!(sine_at(7.25) > 0.99);
    }

    #[test]
    fn adsr_reaches_sustain_then_silence() {
        let mut e = Adsr::default();
        e.trigger(Env::new(0.01, 0.05, 0.5, 0.05), 48000.0);
        let mut peak = 0.0f32;
        for _ in 0..24000 {
            peak = peak.max(e.tick());
        }
        assert!((peak - 1.0).abs() < 1e-3);
        assert!((e.level() - 0.5).abs() < 0.01);
        e.release();
        for _ in 0..48000 {
            e.tick();
        }
        assert!(e.is_idle());
    }

    #[test]
    fn svf_lowpass_attenuates_highs() {
        let sr = 48000.0;
        let mut f = Svf::default();
        f.set(500.0, 0.707, sr);
        let (mut lo, mut hi) = (0.0f32, 0.0f32);
        for i in 0..48000 {
            let t = i as f32 / sr;
            lo = lo.max(f.lowpass((TAU * 100.0 * t).sin()).abs());
        }
        f.clear();
        for i in 0..48000 {
            let t = i as f32 / sr;
            let y = f.lowpass((TAU * 8000.0 * t).sin()).abs();
            if i > 4800 {
                hi = hi.max(y);
            }
        }
        assert!(lo > 0.9 && hi < 0.02, "lo {lo} hi {hi}");
    }

    #[test]
    fn soft_clip_is_bounded() {
        for i in -100..100 {
            let y = soft_clip(i as f32);
            assert!(y.abs() <= 1.0001);
        }
        assert!(soft_clip(0.01) > 0.0099);
    }
}
