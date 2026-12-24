//! Eight-line feedback delay network reverb, ported from durundi's
//! `engine/reverb.rs`. Input diffusion through allpasses, a Hadamard mix in
//! the loop, damping and slow modulation per line.

use crate::dsp::{Allpass, DelayLine, Lfo, OnePole, Rng, flush};

const LINES: usize = 8;

const BASE_DELAYS: [f32; LINES] = [
    1557.0, 1617.0, 1491.0, 1422.0, 1277.0, 1356.0, 1188.0, 1116.0,
];

const DIFFUSER_DELAYS: [usize; 4] = [142, 107, 379, 277];

#[derive(Debug)]
pub struct Reverb {
    lines: Vec<DelayLine>,
    delays: [f32; LINES],
    damp: [OnePole; LINES],
    low_cut: [OnePole; LINES],
    mod_lfo: Vec<Lfo>,
    diffusers_l: Vec<Allpass>,
    diffusers_r: Vec<Allpass>,
    sr: f32,
    size: f32,
    decay: f32,
    damping: f32,
    modulation: f32,
    pre: DelayLine,
    predelay: f32,
}

const MOTION_SEED: u32 = 0x5EED_1234;

/// The slow drift of one delay line.
fn motion(i: usize, sr: f32, rng: &mut Rng) -> Lfo {
    Lfo::new(0.07 + 0.033 * i as f32, sr, rng.unit())
}

impl Reverb {
    pub fn new(sr: f32) -> Self {
        let mut rng = Rng::new(MOTION_SEED);
        let scale = sr / 44100.0;
        let max = (BASE_DELAYS[1] * scale * 4.0) as usize + 64;
        let mut r = Self {
            lines: (0..LINES).map(|_| DelayLine::new(max)).collect(),
            delays: [0.0; LINES],
            damp: [OnePole::default(); LINES],
            low_cut: [OnePole::default(); LINES],
            mod_lfo: (0..LINES).map(|i| motion(i, sr, &mut rng)).collect(),
            diffusers_l: DIFFUSER_DELAYS
                .iter()
                .map(|d| Allpass::new((*d as f32 * scale) as usize, 0.625))
                .collect(),
            diffusers_r: DIFFUSER_DELAYS
                .iter()
                .map(|d| Allpass::new((*d as f32 * scale * 1.13) as usize, 0.625))
                .collect(),
            sr,
            size: 0.6,
            decay: 0.8,
            damping: 6000.0,
            modulation: 0.3,
            pre: DelayLine::new((sr * 0.25) as usize + 64),
            predelay: sr * 0.015,
        };
        r.refresh();
        r
    }

    /// `size` 0..1 scales the room, `decay` 0..1 is the loop gain, `damp`
    /// 0..1 darkens the tail (0 is bright).
    pub fn configure(&mut self, size: f32, decay: f32, damp: f32) {
        self.size = size.clamp(0.05, 1.0);
        self.decay = (0.5 + decay.clamp(0.0, 1.0) * 0.49).min(0.995);
        self.damping = 14000.0 * (1.0 - damp.clamp(0.0, 1.0)).powi(2) + 900.0;
        self.refresh();
    }

    fn refresh(&mut self) {
        let scale = self.sr / 44100.0;
        #[expect(
            clippy::needless_range_loop,
            reason = "the index walks several parallel arrays"
        )]
        for i in 0..LINES {
            self.delays[i] = BASE_DELAYS[i] * scale * (0.35 + self.size * 3.0);
            self.damp[i].set_cutoff(self.damping, self.sr);
            self.low_cut[i].set_cutoff(120.0, self.sr);
        }
    }

    pub fn clear(&mut self) {
        self.lines.iter_mut().for_each(DelayLine::clear);
        self.diffusers_l.iter_mut().for_each(Allpass::clear);
        self.diffusers_r.iter_mut().for_each(Allpass::clear);
        self.damp.iter_mut().for_each(OnePole::clear);
        self.low_cut.iter_mut().for_each(OnePole::clear);
        self.pre.clear();
    }

    /// Empty, with its slow movement back at the start. Does not allocate.
    pub fn reset(&mut self) {
        self.clear();
        let mut rng = Rng::new(MOTION_SEED);
        for (i, lfo) in self.mod_lfo.iter_mut().enumerate() {
            *lfo = motion(i, self.sr, &mut rng);
        }
    }

    /// Wet signal only; the caller owns the dry path.
    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        self.pre.write((l + r) * 0.5);
        let input = self.pre.read_frac(self.predelay);

        let mut dl = input;
        for ap in &mut self.diffusers_l {
            dl = ap.process(dl);
        }
        let mut dr = input;
        for ap in &mut self.diffusers_r {
            dr = ap.process(dr);
        }

        let mut taps = [0.0f32; LINES];
        for (i, tap) in taps.iter_mut().enumerate() {
            let m = self.mod_lfo[i].tick() * self.modulation * 12.0;
            let mut v = self.lines[i].read_frac(self.delays[i] + m);
            v = self.damp[i].process(v);
            v -= self.low_cut[i].process(v);
            *tap = v;
        }

        hadamard(&mut taps);

        let inject = [dl, dr, dr, dl, dl, dr, dr, dl];
        for i in 0..LINES {
            let sign = if i % 3 == 0 { -1.0 } else { 1.0 };
            let v = taps[i] * self.decay * sign + inject[i] * 0.25;
            self.lines[i].write(flush(v));
        }

        let mut wl = 0.0;
        let mut wr = 0.0;
        for (i, tap) in taps.iter().enumerate() {
            if i % 2 == 0 {
                wl += tap;
            } else {
                wr += tap;
            }
        }
        (wl * 0.9, wr * 0.9)
    }
}

fn hadamard(x: &mut [f32; LINES]) {
    let mut h = 1;
    while h < LINES {
        let mut i = 0;
        while i < LINES {
            for j in i..i + h {
                let a = x[j];
                let b = x[j + h];
                x[j] = a + b;
                x[j + h] = a - b;
            }
            i += h * 2;
        }
        h *= 2;
    }
    let norm = 1.0 / (LINES as f32).sqrt();
    for v in x.iter_mut() {
        *v *= norm;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impulse_rings_and_decays() {
        let sr = 48000.0;
        let mut r = Reverb::new(sr);
        r.configure(0.6, 0.7, 0.3);
        let mut early = 0.0f32;
        let mut late = 0.0f32;
        for i in 0..(sr as usize * 12) {
            let x = if i == 0 { 1.0 } else { 0.0 };
            let (l, rr) = r.process(x, x);
            assert!(l.is_finite() && rr.is_finite());
            let e = l.abs().max(rr.abs());
            if i < sr as usize {
                early = early.max(e);
            } else if i > sr as usize * 11 {
                late = late.max(e);
            }
        }
        assert!(early > 0.01, "no tail: {early}");
        assert!(late < early * 0.01, "does not decay: {late} vs {early}");
    }
}
