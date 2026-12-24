//! The equaliser and compressor of one channel.

use std::f32::consts::PI;

use crate::dsp::db_to_gain;

/// Corner of the low shelf, Hz.
pub const LOW_HZ: f32 = 110.0;
/// Corner of the high shelf, Hz.
pub const HIGH_HZ: f32 = 7000.0;
/// Width of the bend around the compressor's threshold, dB.
const KNEE: f32 = 6.0;

/// Gains in dB; 0 leaves a band alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqCfg {
    pub low: f32,
    pub mid: f32,
    pub mid_hz: f32,
    pub q: f32,
    pub high: f32,
}

impl EqCfg {
    pub const FLAT: Self = Self {
        low: 0.0,
        mid: 0.0,
        mid_hz: 1000.0,
        q: 1.0,
        high: 0.0,
    };

    pub fn is_flat(&self) -> bool {
        self.low == 0.0 && self.mid == 0.0 && self.high == 0.0
    }

    fn sections(&self, sr: f32) -> [Section; 3] {
        [
            Section::shelf(LOW_HZ, self.low, false, sr),
            Section::bell(self.mid_hz, self.q, self.mid, sr),
            Section::shelf(HIGH_HZ, self.high, true, sr),
        ]
    }

    /// Gain at a frequency, dB: what the tracker draws.
    pub fn response(&self, hz: f32, sr: f32) -> f32 {
        self.sections(sr).iter().map(|s| s.db_at(hz, sr)).sum()
    }
}

/// Coefficients of one second-order filter.
#[derive(Clone, Copy, Debug)]
struct Section {
    b: [f32; 3],
    a: [f32; 2],
}

impl Section {
    fn new(b: [f32; 3], a: [f32; 3]) -> Self {
        Self {
            b: b.map(|x| x / a[0]),
            a: [a[1] / a[0], a[2] / a[0]],
        }
    }

    fn bell(hz: f32, q: f32, db: f32, sr: f32) -> Self {
        let w = 2.0 * PI * hz.clamp(20.0, sr * 0.45) / sr;
        let (a, alpha, c) = (db_to_gain(db / 2.0), w.sin() / (2.0 * q.max(0.1)), w.cos());
        Self::new(
            [1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a],
        )
    }

    fn shelf(hz: f32, db: f32, high: bool, sr: f32) -> Self {
        let w = 2.0 * PI * hz.clamp(20.0, sr * 0.45) / sr;
        let a = db_to_gain(db / 2.0);
        // The high shelf is the low one mirrored.
        let c = if high { -w.cos() } else { w.cos() };
        let m = if high { -1.0 } else { 1.0 };
        let k = 2.0 * a.sqrt() * w.sin() / 2.0 * std::f32::consts::SQRT_2;
        let (p, n) = (a + 1.0, a - 1.0);
        Self::new(
            [
                a * (p - n * c + k),
                m * 2.0 * a * (n - p * c),
                a * (p - n * c - k),
            ],
            [p + n * c + k, m * -2.0 * (n + p * c), p + n * c - k],
        )
    }

    fn db_at(&self, hz: f32, sr: f32) -> f32 {
        let w = 2.0 * PI * hz / sr;
        let at = |c0: f32, c1: f32, c2: f32| {
            let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
            let im = c1 * w.sin() + c2 * (2.0 * w).sin();
            re * re + im * im
        };
        10.0 * (at(self.b[0], self.b[1], self.b[2]) / at(1.0, self.a[0], self.a[1])).log10()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Eq {
    cfg: EqCfg,
    sections: [Section; 3],
    /// State per section and side.
    z: [[[f32; 2]; 2]; 3],
    on: bool,
}

impl Eq {
    pub fn new(sr: f32) -> Self {
        Self {
            cfg: EqCfg::FLAT,
            sections: EqCfg::FLAT.sections(sr),
            z: [[[0.0; 2]; 2]; 3],
            on: false,
        }
    }

    /// Cheap when nothing changed.
    pub fn set(&mut self, cfg: EqCfg, sr: f32) {
        if cfg != self.cfg {
            self.cfg = cfg;
            self.sections = cfg.sections(sr);
            if !self.on {
                self.z = [[[0.0; 2]; 2]; 3];
            }
            self.on = !cfg.is_flat();
        }
    }

    #[inline]
    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        if !self.on {
            return (l, r);
        }
        let mut x = [l, r];
        for (s, z) in self.sections.iter().zip(&mut self.z) {
            for (x, z) in x.iter_mut().zip(z) {
                let y = s.b[0] * *x + z[0];
                z[0] = crate::dsp::flush(s.b[1] * *x - s.a[0] * y + z[1]);
                z[1] = crate::dsp::flush(s.b[2] * *x - s.a[1] * y);
                *x = y;
            }
        }
        (x[0], x[1])
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompCfg {
    /// dB; 0 is off.
    pub threshold: f32,
    pub ratio: f32,
    /// Seconds.
    pub attack: f32,
    pub release: f32,
    /// dB.
    pub makeup: f32,
}

/// Feed-forward, stereo-linked, with a soft knee. Works in decibels, so
/// attack and release take the same time however hard it works.
#[derive(Clone, Copy, Debug)]
pub struct Comp {
    /// Gain reduction now, dB, positive.
    reduction: f32,
    /// Most reduction so far, dB; the mix report reads it.
    pub deepest: f32,
}

impl Comp {
    pub const fn new() -> Self {
        Self {
            reduction: 0.0,
            deepest: 0.0,
        }
    }

    /// How far a level is turned down once the compressor has settled, dB.
    pub fn curve(cfg: &CompCfg, level: f32) -> f32 {
        let over = level - cfg.threshold;
        let slope = 1.0 - 1.0 / cfg.ratio.max(1.0);
        if over <= -KNEE / 2.0 {
            0.0
        } else if over >= KNEE / 2.0 {
            over * slope
        } else {
            slope * (over + KNEE / 2.0).powi(2) / (2.0 * KNEE)
        }
    }

    pub fn reduction(&self) -> f32 {
        self.reduction
    }

    /// Compress `n` frames. `reference` scales the signal to the level the
    /// threshold is measured against.
    pub fn process(
        &mut self,
        cfg: &CompCfg,
        reference: f32,
        sr: f32,
        l: &mut [f32],
        r: &mut [f32],
    ) {
        if cfg.threshold >= 0.0 {
            self.reduction = 0.0;
            return;
        }
        let coef = |seconds: f32| (-1.0 / (seconds.max(1e-5) * sr)).exp();
        let (attack, release) = (coef(cfg.attack), coef(cfg.release));
        let makeup = db_to_gain(cfg.makeup);
        for (l, r) in l.iter_mut().zip(r.iter_mut()) {
            let level = 20.0 * (l.abs().max(r.abs()) * reference).max(1e-6).log10();
            let want = Self::curve(cfg, level);
            let c = if want > self.reduction {
                attack
            } else {
                release
            };
            self.reduction = want + (self.reduction - want) * c;
            let g = db_to_gain(-self.reduction) * makeup;
            *l *= g;
            *r *= g;
        }
        self.deepest = self.deepest.max(self.reduction);
    }
}

impl Default for Comp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::gain_to_db;

    const SR: f32 = 48_000.0;

    fn tone(hz: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * PI * hz * i as f32 / SR).sin())
            .collect()
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    /// The filter does what its drawn curve says, and the curve is the one
    /// the knobs ask for.
    #[test]
    fn the_equaliser_matches_its_curve() {
        let cfg = EqCfg {
            low: -9.0,
            mid: 6.0,
            mid_hz: 1000.0,
            q: 2.0,
            high: 12.0,
        };
        assert!((cfg.response(20.0, SR) + 9.0).abs() < 0.5);
        assert!((cfg.response(18_000.0, SR) - 12.0).abs() < 0.7);
        assert!((cfg.response(1000.0, SR) - 6.0).abs() < 0.7);
        for hz in [40.0, 110.0, 400.0, 1000.0, 3000.0, 7000.0, 15_000.0] {
            let mut eq = Eq::new(SR);
            eq.set(cfg, SR);
            let out: Vec<f32> = tone(hz, 0.1, 48_000)
                .into_iter()
                .map(|x| eq.process(x, -x).0)
                .collect();
            let got = gain_to_db(peak(&out[24_000..]) / 0.1);
            let want = cfg.response(hz, SR);
            assert!((got - want).abs() < 0.3, "{hz}: {got} not {want}");
        }
    }

    #[test]
    fn a_flat_equaliser_changes_nothing() {
        let mut eq = Eq::new(SR);
        eq.set(
            EqCfg {
                mid_hz: 300.0,
                ..EqCfg::FLAT
            },
            SR,
        );
        assert_eq!(eq.process(0.3, -0.2), (0.3, -0.2));
    }

    #[test]
    fn the_compressor_settles_on_its_ratio() {
        let cfg = CompCfg {
            threshold: -20.0,
            ratio: 4.0,
            attack: 0.001,
            release: 0.5,
            makeup: 3.0,
        };
        let mut comp = Comp::new();
        let mut l = tone(1000.0, 1.0, 48_000);
        let mut r = l.clone();
        comp.process(&cfg, 1.0, SR, &mut l, &mut r);
        // 20 dB over at 4:1 comes out 5 dB over; 3 dB are added back.
        let out = gain_to_db(peak(&l[24_000..]));
        assert!((out + 12.0).abs() < 0.7, "{out}");
        assert!((comp.deepest - 15.0).abs() < 0.7, "{}", comp.deepest);

        let mut quiet = tone(1000.0, 0.01, 4800);
        let mut comp = Comp::new();
        comp.process(&cfg, 1.0, SR, &mut quiet.clone(), &mut quiet);
        assert_eq!(comp.deepest, 0.0);
    }

    #[test]
    fn attack_takes_the_time_it_says() {
        let cfg = CompCfg {
            threshold: -20.0,
            ratio: 20.0,
            attack: 0.05,
            release: 0.1,
            makeup: 0.0,
        };
        let mut comp = Comp::new();
        let mut x = vec![1.0f32; (0.05 * SR) as usize];
        comp.process(&cfg, 1.0, SR, &mut x.clone(), &mut x);
        // One time constant: 63% of the way to 19 dB.
        assert!(
            (comp.reduction() - 12.0).abs() < 0.2,
            "{}",
            comp.reduction()
        );
    }
}
