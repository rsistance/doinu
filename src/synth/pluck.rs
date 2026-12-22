//! Plucked string: a burst of noise circulating in a damped delay loop.
//! Guitars, harps, kotos, muted basses.

use super::{Knob, Strike};
use crate::dsp::{DcBlock, OnePole, Rng, drive, midi_to_hz};

#[derive(Clone, Debug)]
pub struct PluckPatch {
    /// Seconds for a middle-C string to ring out.
    pub decay: f32,
    /// Brightness of the pluck itself, 0..1.
    pub bright: f32,
    /// How fast the highs die in the loop, 0..1.
    pub damp: f32,
    /// Where along the string it is plucked, 0..0.5. Near 0 is thin and
    /// nasal, 0.5 is hollow.
    pub pick: f32,
    /// Seconds to mute after the note ends.
    pub release: f32,
    pub drive: f32,
    /// Lowpass on the output, 0..1 — the body of the instrument.
    pub body: f32,
    /// A sine at the fundamental that decays with the string: the weight a
    /// bass body adds and a bare string lacks.
    pub sub: f32,
}

impl Default for PluckPatch {
    fn default() -> Self {
        Self {
            decay: 2.5,
            bright: 0.7,
            damp: 0.3,
            pick: 0.2,
            release: 0.25,
            drive: 0.0,
            body: 1.0,
            sub: 0.0,
        }
    }
}

impl PluckPatch {
    pub(crate) fn knobs(&self) -> Vec<Knob> {
        vec![
            Knob::new("cutoff", self.bright, 0.0, 1.0, "brightness of the pluck"),
            Knob::new("decay", self.decay, 0.05, 12.0, "seconds the string rings"),
            Knob::new("damp", self.damp, 0.0, 1.0, "how fast the highs die"),
            Knob::new(
                "pick",
                self.pick,
                0.0,
                0.5,
                "pluck position: 0 thin .. 0.5 hollow",
            ),
            Knob::new(
                "release",
                self.release,
                0.01,
                5.0,
                "seconds to mute after the note ends",
            ),
            Knob::new("body", self.body, 0.0, 1.0, "output lowpass, 1 is open"),
            Knob::new("drive", self.drive, 0.0, 1.0, "saturation"),
        ]
    }

    pub(crate) fn set(&mut self, name: &str, v: f32) {
        match name {
            "cutoff" => self.bright = v,
            "decay" => self.decay = v,
            "damp" => self.damp = v,
            "pick" => self.pick = v,
            "release" => self.release = v,
            "body" => self.body = v,
            "drive" => self.drive = v,
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct PluckVoice {
    /// Loop length in samples, fractional.
    period: f32,
    w: usize,
    hz: f32,
    prev: f32,
    released: bool,
    level: f32,
    quiet: u32,
    dc: DcBlock,
    body: OnePole,
    vel: f32,
    sub_phase: f32,
    sub_env: f32,
}

impl PluckVoice {
    pub fn start(p: &PluckPatch, s: Strike, sr: f32, rng: &mut Rng, string: &mut [f32]) -> Self {
        let hz = midi_to_hz(s.pitch).clamp(20.0, sr * 0.4);
        // The loop filter delays by `damp/2` samples and the fractional read
        // by up to one; fold the first into the length so strings stay in tune.
        let period = (sr / hz - p.damp * 0.5).clamp(2.0, (string.len() - 4) as f32);
        let n = period.ceil() as usize + 2;

        let mut tone = OnePole::default();
        // Softer strikes are duller, as on a real string.
        let bright = (p.bright * (0.55 + 0.45 * s.vel)).clamp(0.0, 1.0);
        tone.set_cutoff(200.0 * 100f32.powf(bright), sr);
        for slot in string.iter_mut().take(n) {
            *slot = tone.process(rng.bipolar());
        }
        // Plucking at a fraction of the length cancels the harmonics with a
        // node there: a comb across the excitation.
        let offset = (p.pick.clamp(0.0, 0.5) * period) as usize;
        if offset > 0 {
            for i in (offset..n).rev() {
                string[i] -= string[i - offset];
            }
        }
        let peak = string
            .iter()
            .take(n)
            .fold(0.0f32, |m, x| m.max(x.abs()))
            .max(1e-6);
        for slot in string.iter_mut().take(n) {
            *slot /= peak;
        }
        for slot in string.iter_mut().skip(n) {
            *slot = 0.0;
        }

        Self {
            period,
            w: n % string.len(),
            hz,
            prev: 0.0,
            released: false,
            level: 1.0,
            quiet: 0,
            dc: DcBlock::default(),
            body: OnePole::default(),
            vel: s.vel,
            sub_phase: 0.0,
            sub_env: 1.0,
        }
    }

    pub fn release(&mut self) {
        self.released = true;
    }

    pub fn render(
        &mut self,
        p: &PluckPatch,
        sr: f32,
        string: &mut [f32],
        l: &mut [f32],
        r: &mut [f32],
    ) -> bool {
        let len = string.len();
        if len < 8 || !len.is_power_of_two() {
            return false;
        }
        let mask = len - 1;
        // Loop gain for the ring time: -60 dB after `decay` seconds, with
        // higher strings dying sooner as they do on an instrument.
        let seconds = if self.released {
            p.release.min(p.decay)
        } else {
            p.decay
        } * (261.6 / self.hz).powf(0.35);
        let g = 0.001f32
            .powf(1.0 / (self.hz * seconds.max(0.01)))
            .min(0.9999);
        let d = p.damp.clamp(0.0, 1.0) * 0.5;
        self.body
            .set_cutoff(300.0 * 66f32.powf(p.body.clamp(0.0, 1.0)), sr);
        let amp = 0.25 + 0.75 * self.vel;
        let whole = self.period.floor();
        let frac = self.period - whole;
        let whole = whole as usize;
        // -60 dB over the same time as the string.
        let sub_coef = 0.001f32.powf(1.0 / (seconds.max(0.01) * sr));
        let sub_inc = self.hz / sr;

        for (ol, or) in l.iter_mut().zip(r.iter_mut()) {
            let a = string[(self.w + len - whole) & mask];
            let b = string[(self.w + len - whole - 1) & mask];
            let x = a * (1.0 - frac) + b * frac;
            let y = (x * (1.0 - d) + self.prev * d) * g;
            self.prev = x;
            string[self.w] = self.dc.process(y);
            self.w = (self.w + 1) & mask;

            let mut x = self.body.process(x);
            if p.sub > 0.0 {
                x += crate::dsp::sine_at(self.sub_phase) * self.sub_env * p.sub * 0.5;
                self.sub_phase += sub_inc;
                self.sub_phase -= self.sub_phase.floor();
                self.sub_env *= sub_coef;
            }
            let s = drive(x, p.drive) * amp * 0.7;
            *ol += s;
            *or += s;
            self.level = self.level * 0.999 + x.abs() * 0.001;
        }
        if self.level < 2e-4 {
            self.quiet += 1;
        } else {
            self.quiet = 0;
        }
        self.quiet < 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fundamental(samples: &[f32], sr: f32) -> f32 {
        // Autocorrelation peak: enough to check tuning within a few cents.
        let mut best = (0, 0.0f32);
        for lag in 20..2000 {
            let c: f32 = samples
                .iter()
                .zip(&samples[lag..])
                .map(|(a, b)| a * b)
                .sum();
            if c > best.1 {
                best = (lag, c);
            }
        }
        sr / best.0 as f32
    }

    #[test]
    fn string_is_in_tune_and_dies() {
        let sr = 48000.0;
        let p = PluckPatch::default();
        let mut rng = Rng::new(3);
        let mut string = vec![0.0; 4096];
        for pitch in [40.0, 57.0, 69.0] {
            let mut v = PluckVoice::start(
                &p,
                Strike {
                    pitch,
                    vel: 1.0,
                    glide_from: None,
                },
                sr,
                &mut rng,
                &mut string,
            );
            let mut l = vec![0.0; 24000];
            let mut r = vec![0.0; 24000];
            assert!(v.render(&p, sr, &mut string, &mut l, &mut r));
            let hz = fundamental(&l[4000..], sr);
            let want = midi_to_hz(pitch);
            assert!(
                (hz / want - 1.0).abs() < 0.02,
                "pitch {pitch}: {hz} vs {want}"
            );
            v.release();
            let mut alive = true;
            for _ in 0..400 {
                let mut l = vec![0.0; 480];
                let mut r = vec![0.0; 480];
                alive = v.render(&p, sr, &mut string, &mut l, &mut r);
                if !alive {
                    break;
                }
            }
            assert!(!alive, "string at {pitch} never dies");
        }
    }
}
