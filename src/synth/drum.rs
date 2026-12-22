//! Drum synth. Every drum is some mix of four things: a pitched tone that
//! sweeps down, filtered noise, a cluster of detuned squares (hats, cymbals,
//! cowbells) and a click.

use super::{FilterMode, Knob, Strike};
use crate::dsp::{Rng, Svf, decay_coef, drive, midi_to_hz, sine_at};

/// The six square-wave ratios of the classic analogue hi-hat.
const METAL_RATIOS: [f32; 6] = [1.0, 1.4829, 1.8002, 2.5461, 2.6303, 3.8969];
const CONTROL: usize = 8;

#[derive(Clone, Debug)]
pub struct DrumPatch {
    /// Follow the note's pitch (an 808 bass) instead of a fixed tuning.
    pub tuned: bool,

    pub tone: f32,
    /// Resting frequency of the tone in Hz.
    pub freq: f32,
    /// Semitones above `freq` the tone starts at.
    pub sweep: f32,
    pub sweep_time: f32,
    /// Seconds the tone holds at full level before it decays.
    pub tone_hold: f32,
    pub tone_decay: f32,
    /// 0 is a sine, 1 adds odd harmonics.
    pub tone_shape: f32,
    /// Level and ratio of a second partial, for the hollow ring of a snare
    /// or the body of a tom.
    pub tone2: f32,
    pub tone2_ratio: f32,

    pub noise: f32,
    pub noise_mode: FilterMode,
    pub noise_freq: f32,
    pub noise_q: f32,
    pub noise_attack: f32,
    pub noise_decay: f32,
    /// Extra noise onsets before the main one: a hand clap.
    pub bursts: u8,
    pub burst_gap: f32,

    pub metal: f32,
    pub metal_freq: f32,
    /// How many of the six squares sound; two is a cowbell.
    pub metal_voices: u8,
    pub metal_decay: f32,
    /// Highpass on the metal, Hz.
    pub metal_hp: f32,
    /// Bandpass centre instead of a highpass when above zero.
    pub metal_bp: f32,

    pub click: f32,
    pub drive: f32,

    /// Multiplies every decay.
    pub length: f32,
    /// Brightness trim around 0.5.
    pub color: f32,
}

impl Default for DrumPatch {
    fn default() -> Self {
        Self {
            tuned: false,
            tone: 0.0,
            freq: 50.0,
            sweep: 0.0,
            sweep_time: 0.03,
            tone_hold: 0.0,
            tone_decay: 0.3,
            tone_shape: 0.0,
            tone2: 0.0,
            tone2_ratio: 1.5,
            noise: 0.0,
            noise_mode: FilterMode::High,
            noise_freq: 4000.0,
            noise_q: 0.7,
            noise_attack: 0.0,
            noise_decay: 0.1,
            bursts: 0,
            burst_gap: 0.011,
            metal: 0.0,
            metal_freq: 400.0,
            metal_voices: 6,
            metal_decay: 0.05,
            metal_hp: 7000.0,
            metal_bp: 0.0,
            click: 0.0,
            drive: 0.0,
            length: 1.0,
            color: 0.5,
        }
    }
}

impl DrumPatch {
    pub(crate) fn knobs(&self) -> Vec<Knob> {
        vec![
            Knob::new(
                "decay",
                self.length,
                0.1,
                6.0,
                "length multiplier, 1 is the sound as designed",
            ),
            Knob::new(
                "cutoff",
                self.color,
                0.0,
                1.0,
                "brightness, 0.5 is the sound as designed",
            ),
            Knob::new(
                "sweep",
                self.sweep,
                0.0,
                72.0,
                "semitones the pitch drops at the start",
            ),
            Knob::new("click", self.click, 0.0, 1.0, "attack click"),
            Knob::new("noise", self.noise, 0.0, 2.0, "noise level"),
            Knob::new("drive", self.drive, 0.0, 1.0, "saturation"),
        ]
    }

    pub(crate) fn set(&mut self, name: &str, v: f32) {
        match name {
            "decay" => self.length = v,
            "cutoff" => self.color = v,
            "sweep" => self.sweep = v,
            "click" => self.click = v,
            "noise" => self.noise = v,
            "drive" => self.drive = v,
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct DrumVoice {
    hz: f32,
    vel: f32,
    t: f32,
    phase: f32,
    phase2: f32,
    tone_env: f32,
    sweep_env: f32,
    noise_env: f32,
    noise_rise: f32,
    rising: bool,
    bursts_left: u8,
    burst_timer: f32,
    metal_env: f32,
    metal_phases: [f32; 6],
    click_env: f32,
    noise_filt: Svf,
    metal_filt: Svf,
    metal_filt2: Svf,
    released: bool,
    control: usize,
    // Control-rate values.
    c_tone: f32,
    c_sweep: f32,
    c_noise: f32,
    c_metal: f32,
}

impl DrumVoice {
    pub fn start(p: &DrumPatch, s: Strike, sr: f32, rng: &mut Rng) -> Self {
        let hz = if p.tuned {
            midi_to_hz(s.pitch)
        } else {
            p.freq * ((s.pitch - 60.0) / 12.0).exp2()
        };
        let mut metal_phases = [0.0; 6];
        for ph in &mut metal_phases {
            *ph = rng.unit();
        }
        let mut v = Self {
            hz,
            vel: s.vel,
            t: 0.0,
            // Start the tone at its peak slope so a kick has a front edge.
            phase: 0.0,
            phase2: 0.0,
            tone_env: 1.0,
            sweep_env: 1.0,
            noise_env: if p.noise_attack > 0.0 { 0.0 } else { 1.0 },
            noise_rise: 0.0,
            rising: p.noise_attack > 0.0,
            bursts_left: p.bursts,
            burst_timer: p.burst_gap * sr,
            metal_env: 1.0,
            metal_phases,
            click_env: 1.0,
            noise_filt: Svf::default(),
            metal_filt: Svf::default(),
            metal_filt2: Svf::default(),
            released: false,
            control: 0,
            c_tone: 1.0,
            c_sweep: 1.0,
            c_noise: 1.0,
            c_metal: 1.0,
        };
        v.update(p, sr);
        v
    }

    pub fn release(&mut self) {
        self.released = true;
    }

    fn update(&mut self, p: &DrumPatch, sr: f32) {
        let color = 4f32.powf(p.color - 0.5);
        let len = p.length.max(0.05);
        let n = CONTROL as f32;
        // A tuned drum is a bass note: it stops when the note does.
        let cut = if self.released && p.tuned {
            0.06
        } else {
            f32::MAX
        };
        self.c_tone = decay_coef((p.tone_decay * len).min(cut), sr).powf(n);
        self.c_sweep = decay_coef(p.sweep_time, sr).powf(n);
        self.c_noise = decay_coef((p.noise_decay * len).min(cut), sr).powf(n);
        self.c_metal = decay_coef((p.metal_decay * len).min(cut), sr).powf(n);
        self.noise_rise = if p.noise_attack > 0.0 {
            n / (p.noise_attack * sr)
        } else {
            0.0
        };
        self.noise_filt.set(p.noise_freq * color, p.noise_q, sr);
        if p.metal_bp > 0.0 {
            self.metal_filt.set(p.metal_bp * color, 2.5, sr);
        } else {
            self.metal_filt.set(p.metal_hp * color, 0.8, sr);
        }
        self.metal_filt2.set(p.metal_hp * color, 0.8, sr);
    }

    pub fn render(
        &mut self,
        p: &DrumPatch,
        sr: f32,
        rng: &mut Rng,
        l: &mut [f32],
        r: &mut [f32],
    ) -> bool {
        let amp = self.vel * (0.4 + 0.6 * self.vel);
        let hold = p.tone_hold * p.length * sr;
        let click_coef = decay_coef(0.0012, sr);
        let burst_coef = decay_coef(0.004, sr).powf(CONTROL as f32);
        let voices = (p.metal_voices as usize).clamp(1, 6);
        let metal_norm = 1.0 / (voices as f32).sqrt();
        // Softer hits sweep less: the drum head is displaced less.
        let sweep = p.sweep * (0.6 + 0.4 * self.vel);

        for (ol, or) in l.iter_mut().zip(r.iter_mut()) {
            if self.control == 0 {
                self.control = CONTROL;
                self.update(p, sr);
                if self.t >= hold {
                    self.tone_env *= self.c_tone;
                }
                self.sweep_env *= self.c_sweep;
                if self.rising {
                    self.noise_env += self.noise_rise;
                    if self.noise_env >= 1.0 {
                        self.noise_env = 1.0;
                        self.rising = false;
                    }
                } else if self.bursts_left > 0 {
                    // Between the onsets of a clap the noise dies fast, so
                    // each one is heard as its own hand.
                    self.noise_env *= burst_coef;
                } else {
                    self.noise_env *= self.c_noise;
                }
                self.metal_env *= self.c_metal;
            }
            self.control -= 1;
            self.t += 1.0;

            if self.bursts_left > 0 {
                self.burst_timer -= 1.0;
                if self.burst_timer <= 0.0 {
                    self.bursts_left -= 1;
                    self.burst_timer = p.burst_gap * sr;
                    self.noise_env = 1.0;
                }
            }

            let mut s = 0.0;
            if p.tone > 0.0 {
                let f = self.hz * (sweep * self.sweep_env / 12.0).exp2();
                let inc = (f / sr).min(0.45);
                let mut x = sine_at(self.phase);
                if p.tone_shape > 0.0 {
                    x = drive(x, p.tone_shape) * (1.0 + p.tone_shape * 0.3);
                }
                if p.tone2 > 0.0 {
                    x += sine_at(self.phase2) * p.tone2;
                    let ph = self.phase2 + inc * p.tone2_ratio;
                    self.phase2 = ph - ph.floor();
                }
                let ph = self.phase + inc;
                self.phase = ph - ph.floor();
                s += x * self.tone_env * p.tone;
            }
            if p.noise > 0.0 {
                let o = self.noise_filt.tick(rng.bipolar());
                let x = match p.noise_mode {
                    FilterMode::Low => o.low,
                    FilterMode::Band => o.band * (1.0 / p.noise_q.max(0.05)).min(2.0) * 1.5,
                    FilterMode::High => o.high,
                    FilterMode::Off => o.low + o.high,
                };
                s += x * self.noise_env * p.noise;
            }
            if p.metal > 0.0 {
                let mut x = 0.0;
                for (i, ph) in self.metal_phases.iter_mut().enumerate().take(voices) {
                    x += if *ph < 0.5 { 1.0 } else { -1.0 };
                    let next = *ph + (p.metal_freq * METAL_RATIOS[i] / sr).min(0.45);
                    *ph = next - next.floor();
                }
                x *= metal_norm;
                let x = if p.metal_bp > 0.0 {
                    self.metal_filt.bandpass(x)
                } else {
                    self.metal_filt2.highpass(self.metal_filt.highpass(x))
                };
                s += x * self.metal_env * p.metal;
            }
            if p.click > 0.0 {
                s += (rng.bipolar() * 0.5 + 0.5) * self.click_env * p.click;
                self.click_env *= click_coef;
            }
            let s = drive(s, p.drive) * amp;
            *ol += s;
            *or += s;
        }

        let tone = if p.tone > 0.0 { self.tone_env } else { 0.0 };
        let noise = if p.noise > 0.0 {
            if self.rising || self.bursts_left > 0 {
                1.0
            } else {
                self.noise_env
            }
        } else {
            0.0
        };
        let metal = if p.metal > 0.0 { self.metal_env } else { 0.0 };
        tone.max(noise).max(metal) > 2e-4 || self.t < 0.004 * sr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kick_is_low_loud_and_finite() {
        let sr = 48000.0;
        let p = DrumPatch {
            tone: 1.0,
            freq: 50.0,
            sweep: 30.0,
            tone_decay: 0.3,
            click: 0.3,
            ..DrumPatch::default()
        };
        let mut rng = Rng::new(5);
        let mut v = DrumVoice::start(
            &p,
            Strike {
                pitch: 60.0,
                vel: 1.0,
                glide_from: None,
            },
            sr,
            &mut rng,
        );
        let mut l = vec![0.0; 48000 * 4];
        let mut r = vec![0.0; 48000 * 4];
        let alive = v.render(&p, sr, &mut rng, &mut l, &mut r);
        assert!(!alive, "kick never ends");
        let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.5 && peak < 2.0, "{peak}");
        // Zero crossings in the tail give the resting pitch.
        let tail = &l[9600..19200];
        let crossings = tail
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count();
        let hz = crossings as f32 / 0.2;
        assert!((40.0..=65.0).contains(&hz), "{hz}");
    }

    #[test]
    fn a_clap_has_several_onsets() {
        let sr = 48000.0;
        let p = DrumPatch {
            noise: 1.0,
            noise_mode: FilterMode::Band,
            noise_freq: 1200.0,
            noise_q: 1.2,
            noise_decay: 0.1,
            bursts: 3,
            burst_gap: 0.012,
            ..DrumPatch::default()
        };
        let mut rng = Rng::new(5);
        let mut v = DrumVoice::start(
            &p,
            Strike {
                pitch: 60.0,
                vel: 1.0,
                glide_from: None,
            },
            sr,
            &mut rng,
        );
        let mut l = vec![0.0; 4800];
        let mut r = vec![0.0; 4800];
        v.render(&p, sr, &mut rng, &mut l, &mut r);
        let window = |a: usize, b: usize| l[a..b].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        // Energy returns after each gap.
        assert!(window(0, 200) > 0.05);
        assert!(window(600, 900) > 0.05);
        assert!(window(1180, 1500) > 0.05);
        assert!(window(1760, 2100) > 0.05);
    }
}
