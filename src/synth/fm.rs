//! Four-operator phase-modulation synth: electric pianos, bells, mallets,
//! glassy leads, growling basses.

use super::{Knob, Strike};
use crate::dsp::{Adsr, Env, Lfo, drive, midi_to_hz, sine_at};

const CONTROL: usize = 16;

/// How the operators are wired. Operator 4 is the one with feedback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algo {
    /// 4 → 3 → 2 → 1. One carrier, maximum grit.
    Chain,
    /// 4 → 3 and 2 → 1. Two carriers: the electric piano wiring.
    Stacks,
    /// 4, 3 and 2 all modulate 1.
    Join,
    /// 4 modulates 3, 2 and 1, which all sound.
    Fan,
    /// 4 → 3 sounds, 2 and 1 sound on their own.
    Mixed,
    /// All four sound: additive, organ-like.
    Parallel,
}

#[derive(Clone, Copy, Debug)]
pub struct FmOp {
    /// Frequency as a multiple of the note.
    pub ratio: f32,
    /// Output level for a carrier, modulation depth for a modulator.
    pub level: f32,
    pub env: Env,
    /// How much velocity scales this operator, 0..1.
    pub vel: f32,
    /// Fixed offset in Hz, for slow beating between operators.
    pub detune: f32,
}

impl FmOp {
    pub const fn new(ratio: f32, level: f32, env: Env) -> Self {
        Self {
            ratio,
            level,
            env,
            vel: 0.5,
            detune: 0.0,
        }
    }

    pub const fn vel(mut self, vel: f32) -> Self {
        self.vel = vel;
        self
    }

    pub const fn detune(mut self, hz: f32) -> Self {
        self.detune = hz;
        self
    }

    pub const OFF: FmOp = FmOp::new(1.0, 0.0, Env::new(0.001, 0.1, 0.0, 0.1));
}

#[derive(Clone, Debug)]
pub struct FmPatch {
    pub algo: Algo,
    /// Operators 1..4.
    pub ops: [FmOp; 4],
    pub feedback: f32,
    /// Scales every modulator: 1 is the patch as designed.
    pub bright: f32,
    /// Vibrato depth in semitones.
    pub vibrato: f32,
    pub lfo_rate: f32,
    pub tremolo: f32,
    /// Modulators get quieter as notes go up, as on a real electric piano.
    pub key_scale: f32,
    pub drive: f32,
    pub glide: f32,
    /// Multiplies carrier decay and release.
    pub length: f32,
}

impl Default for FmPatch {
    fn default() -> Self {
        Self {
            algo: Algo::Stacks,
            ops: [FmOp::OFF; 4],
            feedback: 0.0,
            bright: 1.0,
            vibrato: 0.0,
            lfo_rate: 5.0,
            tremolo: 0.0,
            key_scale: 0.3,
            drive: 0.0,
            glide: 0.0,
            length: 1.0,
        }
    }
}

impl FmPatch {
    fn is_carrier(&self, i: usize) -> bool {
        match self.algo {
            Algo::Chain | Algo::Join => i == 0,
            Algo::Stacks => i == 0 || i == 2,
            Algo::Fan | Algo::Mixed => i < 3,
            Algo::Parallel => true,
        }
    }

    pub(crate) fn knobs(&self) -> Vec<Knob> {
        vec![
            Knob::new(
                "cutoff",
                self.bright * 0.5,
                0.0,
                1.0,
                "brightness: modulation depth, 0.5 is the sound as designed",
            ),
            Knob::new(
                "decay",
                self.length,
                0.1,
                8.0,
                "length multiplier, 1 is the sound as designed",
            ),
            Knob::new(
                "feedback",
                self.feedback,
                0.0,
                1.0,
                "operator feedback: grit and noise",
            ),
            Knob::new("drive", self.drive, 0.0, 1.0, "saturation"),
            Knob::new("vibrato", self.vibrato, 0.0, 2.0, "LFO to pitch, semitones"),
            Knob::new("tremolo", self.tremolo, 0.0, 1.0, "LFO to level"),
            Knob::new("lfo", self.lfo_rate, 0.01, 30.0, "LFO rate in Hz"),
            Knob::new(
                "glide",
                self.glide,
                0.0,
                2.0,
                "seconds to slide between notes",
            ),
        ]
    }

    pub(crate) fn set(&mut self, name: &str, v: f32) {
        match name {
            "cutoff" => self.bright = v * 2.0,
            "decay" => self.length = v,
            "feedback" => self.feedback = v,
            "drive" => self.drive = v,
            "vibrato" => self.vibrato = v,
            "tremolo" => self.tremolo = v,
            "lfo" => self.lfo_rate = v,
            "glide" => self.glide = v,
            _ => {}
        }
    }

    fn op_env(&self, i: usize) -> Env {
        let mut e = self.ops[i].env;
        if self.is_carrier(i) {
            e.d *= self.length;
            e.r *= self.length;
        }
        e
    }
}

#[derive(Debug)]
pub struct FmVoice {
    phases: [f32; 4],
    incs: [f32; 4],
    envs: [Adsr; 4],
    gains: [f32; 4],
    fb: [f32; 2],
    pitch: f32,
    target: f32,
    vel: f32,
    lfo: Lfo,
    control: usize,
    trem: f32,
}

impl FmVoice {
    pub fn start(p: &FmPatch, s: Strike, sr: f32) -> Self {
        let mut envs = [Adsr::default(); 4];
        for (i, e) in envs.iter_mut().enumerate() {
            e.trigger(p.op_env(i), sr);
        }
        Self {
            phases: [0.0; 4],
            incs: [0.0; 4],
            envs,
            gains: [0.0; 4],
            fb: [0.0; 2],
            pitch: s.glide_from.unwrap_or(s.pitch),
            target: s.pitch,
            vel: s.vel,
            lfo: Lfo::new(p.lfo_rate, sr, 0.0),
            control: 0,
            trem: 1.0,
        }
    }

    pub fn release(&mut self) {
        for e in &mut self.envs {
            e.release();
        }
    }

    pub fn slide_to(&mut self, pitch: f32) -> bool {
        if self.envs[0].is_released() {
            return false;
        }
        self.target = pitch;
        true
    }

    fn update(&mut self, p: &FmPatch, sr: f32) {
        if p.glide > 0.0005 {
            let k = 1.0 - (-(CONTROL as f32) / (p.glide * 0.3 * sr)).exp();
            self.pitch += (self.target - self.pitch) * k;
        } else {
            self.pitch = self.target;
        }
        self.lfo.set_rate(p.lfo_rate, sr);
        let lfo = self.lfo.advance(CONTROL as f32);
        let hz = midi_to_hz(self.pitch + lfo * p.vibrato);
        self.trem = 1.0 - p.tremolo * (0.5 - 0.5 * lfo);
        // Above C4 the modulators back off so high notes stay sweet.
        let scale = (1.0 - p.key_scale * (self.pitch - 60.0) / 36.0).clamp(0.15, 1.5);
        for i in 0..4 {
            let op = &p.ops[i];
            self.envs[i].configure(p.op_env(i), sr);
            self.incs[i] = ((hz * op.ratio + op.detune) / sr).min(0.45);
            let vel = 1.0 - op.vel + op.vel * self.vel;
            self.gains[i] = if p.is_carrier(i) {
                op.level * vel
            } else {
                // Level 1 is a modulation index of two cycles.
                op.level * vel * p.bright * scale * 2.0
            };
        }
    }

    pub fn render(&mut self, p: &FmPatch, sr: f32, l: &mut [f32], r: &mut [f32]) -> bool {
        for (ol, or) in l.iter_mut().zip(r.iter_mut()) {
            if self.control == 0 {
                self.update(p, sr);
                self.control = CONTROL;
            }
            self.control -= 1;

            let mut e = [0.0f32; 4];
            #[expect(
                clippy::needless_range_loop,
                reason = "the index walks several parallel arrays"
            )]
            for i in 0..4 {
                e[i] = self.envs[i].tick() * self.gains[i];
                let ph = self.phases[i] + self.incs[i];
                self.phases[i] = ph - ph.floor();
            }
            let ph = self.phases;
            let fb = (self.fb[0] + self.fb[1]) * 0.5 * p.feedback * 0.6;
            let raw4 = sine_at(ph[3] + fb);
            self.fb[1] = self.fb[0];
            self.fb[0] = raw4;
            let o4 = raw4 * e[3];

            let out = match p.algo {
                Algo::Chain => {
                    let o3 = sine_at(ph[2] + o4) * e[2];
                    let o2 = sine_at(ph[1] + o3) * e[1];
                    sine_at(ph[0] + o2) * e[0]
                }
                Algo::Stacks => {
                    let o3 = sine_at(ph[2] + o4) * e[2];
                    let o2 = sine_at(ph[1]) * e[1];
                    o3 + sine_at(ph[0] + o2) * e[0]
                }
                Algo::Join => {
                    let o3 = sine_at(ph[2]) * e[2];
                    let o2 = sine_at(ph[1]) * e[1];
                    sine_at(ph[0] + o4 + o3 + o2) * e[0]
                }
                Algo::Fan => {
                    sine_at(ph[2] + o4) * e[2]
                        + sine_at(ph[1] + o4) * e[1]
                        + sine_at(ph[0] + o4) * e[0]
                }
                Algo::Mixed => {
                    sine_at(ph[2] + o4) * e[2] + sine_at(ph[1]) * e[1] + sine_at(ph[0]) * e[0]
                }
                Algo::Parallel => {
                    o4 + sine_at(ph[2]) * e[2] + sine_at(ph[1]) * e[1] + sine_at(ph[0]) * e[0]
                }
            };
            let s = drive(out * self.trem, p.drive) * std::f32::consts::FRAC_1_SQRT_2;
            *ol += s;
            *or += s;
        }
        (0..4).any(|i| p.is_carrier(i) && p.ops[i].level > 0.0 && !self.envs[i].is_idle())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_algorithm_sounds_and_ends() {
        let sr = 48000.0;
        for algo in [
            Algo::Chain,
            Algo::Stacks,
            Algo::Join,
            Algo::Fan,
            Algo::Mixed,
            Algo::Parallel,
        ] {
            let env = Env::new(0.002, 0.4, 0.3, 0.2);
            let p = FmPatch {
                algo,
                ops: [
                    FmOp::new(1.0, 0.8, env),
                    FmOp::new(2.0, 0.5, env),
                    FmOp::new(1.0, 0.5, env),
                    FmOp::new(3.0, 0.4, env),
                ],
                feedback: 0.5,
                ..FmPatch::default()
            };
            let mut v = FmVoice::start(
                &p,
                Strike {
                    pitch: 57.0,
                    vel: 0.9,
                    glide_from: None,
                },
                sr,
            );
            let mut l = vec![0.0; 9600];
            let mut r = vec![0.0; 9600];
            assert!(v.render(&p, sr, &mut l, &mut r));
            let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.05 && peak < 3.0, "{algo:?}: {peak}");
            v.release();
            let mut l = vec![0.0; 96000];
            let mut r = vec![0.0; 96000];
            assert!(!v.render(&p, sr, &mut l, &mut r), "{algo:?} never ends");
        }
    }
}
