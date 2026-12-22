//! Subtractive synth: two oscillators, a sub, noise, unison, a
//! state-variable filter with its own envelope, one LFO. With a wavetable in
//! oscillator one it also covers organs, vowels and digital tones.

use std::f32::consts::FRAC_PI_4;
use std::sync::Arc;

use super::{Knob, Strike};
use crate::dsp::{Adsr, Env, Lfo, Rng, Svf, drive, midi_to_hz, poly_blep, sine_at};

pub const MAX_UNISON: usize = 7;
const CONTROL: usize = 16;
const TABLE_LEN: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wave {
    Saw,
    Square,
    Tri,
    Sine,
    /// Oscillator one only: read the patch's wavetable.
    Table,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterMode {
    Low,
    Band,
    High,
    Off,
}

/// A single-cycle waveform built from harmonic amplitudes, stored at several
/// band limits so high notes do not alias.
#[derive(Debug)]
pub struct WaveTable {
    /// `levels[k]` holds harmonics up to `top >> k`.
    levels: Vec<Vec<f32>>,
    top: usize,
}

impl WaveTable {
    /// `harmonics[i]` is the amplitude of harmonic `i + 1`.
    pub fn from_harmonics(harmonics: &[f32]) -> Arc<Self> {
        let top = harmonics.len().clamp(1, 64).next_power_of_two();
        let mut levels = Vec::new();
        let mut limit = top;
        loop {
            let mut t = vec![0.0f32; TABLE_LEN + 1];
            for (h, amp) in harmonics.iter().take(limit).enumerate() {
                if *amp == 0.0 {
                    continue;
                }
                let n = (h + 1) as f32;
                for (i, s) in t.iter_mut().enumerate() {
                    *s += amp * sine_at(n * i as f32 / TABLE_LEN as f32);
                }
            }
            levels.push(t);
            if limit == 1 {
                break;
            }
            limit /= 2;
        }
        // One gain for every level, so the tone does not jump in loudness
        // as a glide crosses from one band limit to the next.
        let peak = levels[0]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()))
            .max(1e-6);
        for t in &mut levels {
            for s in t.iter_mut() {
                *s /= peak;
            }
        }
        Arc::new(Self { levels, top })
    }

    #[inline]
    fn sample(&self, phase: f32, dt: f32) -> f32 {
        let mut level = 0;
        let mut limit = self.top as f32;
        while limit * dt > 0.45 && level + 1 < self.levels.len() {
            level += 1;
            limit *= 0.5;
        }
        let t = &self.levels[level];
        let x = phase * TABLE_LEN as f32;
        let i = (x as usize).min(TABLE_LEN - 1);
        let frac = x - i as f32;
        t[i] * (1.0 - frac) + t[i + 1] * frac
    }
}

#[derive(Clone, Debug)]
pub struct VaPatch {
    pub osc1: Wave,
    pub osc1_level: f32,
    pub osc2: Wave,
    /// Level of oscillator two against oscillator one, 0..1.
    pub osc2_level: f32,
    pub osc2_semi: f32,
    pub osc2_cents: f32,
    /// Sine one octave down.
    pub sub: f32,
    pub noise: f32,
    pub pw: f32,
    pub unison: u8,
    /// Total unison spread in cents.
    pub detune: f32,
    /// Stereo spread of the unison voices, 0..1.
    pub spread: f32,
    pub filter: FilterMode,
    /// 0..1 over 20 Hz..20 kHz.
    pub cutoff: f32,
    pub res: f32,
    /// How far the filter envelope opens the cutoff, in cutoff units.
    pub env_amt: f32,
    pub keytrack: f32,
    pub fenv: Env,
    pub aenv: Env,
    pub lfo_rate: f32,
    /// Vibrato depth in semitones.
    pub lfo_pitch: f32,
    pub lfo_cutoff: f32,
    pub lfo_amp: f32,
    pub lfo_pw: f32,
    /// Seconds before the LFO reaches full depth.
    pub lfo_delay: f32,
    pub drive: f32,
    pub glide: f32,
    pub vel_cutoff: f32,
    pub vel_amp: f32,
    pub table: Option<Arc<WaveTable>>,
}

impl Default for VaPatch {
    fn default() -> Self {
        Self {
            osc1: Wave::Saw,
            osc1_level: 1.0,
            osc2: Wave::Saw,
            osc2_level: 0.0,
            osc2_semi: 0.0,
            osc2_cents: 0.0,
            sub: 0.0,
            noise: 0.0,
            pw: 0.5,
            unison: 1,
            detune: 0.0,
            spread: 0.0,
            filter: FilterMode::Low,
            cutoff: 0.7,
            res: 0.1,
            env_amt: 0.0,
            keytrack: 0.3,
            fenv: Env::new(0.005, 0.3, 0.0, 0.2),
            aenv: Env::new(0.005, 0.3, 0.8, 0.2),
            lfo_rate: 5.0,
            lfo_pitch: 0.0,
            lfo_cutoff: 0.0,
            lfo_amp: 0.0,
            lfo_pw: 0.0,
            lfo_delay: 0.0,
            drive: 0.0,
            glide: 0.0,
            vel_cutoff: 0.15,
            vel_amp: 0.7,
            table: None,
        }
    }
}

impl VaPatch {
    pub(crate) fn knobs(&self) -> Vec<Knob> {
        vec![
            Knob::new(
                "cutoff",
                self.cutoff,
                0.0,
                1.0,
                "filter cutoff, 0 dark .. 1 open",
            ),
            Knob::new("res", self.res, 0.0, 1.0, "filter resonance"),
            Knob::new(
                "env",
                self.env_amt,
                -1.0,
                1.0,
                "how far the filter envelope opens the cutoff",
            ),
            Knob::new("attack", self.aenv.a, 0.0, 8.0, "seconds to full level"),
            Knob::new(
                "decay",
                self.aenv.d,
                0.0,
                10.0,
                "seconds to fall to sustain",
            ),
            Knob::new(
                "sustain",
                self.aenv.s,
                0.0,
                1.0,
                "level held while the note lasts",
            ),
            Knob::new(
                "release",
                self.aenv.r,
                0.0,
                10.0,
                "seconds to fade after the note ends",
            ),
            Knob::new("detune", self.detune, 0.0, 100.0, "unison spread in cents"),
            Knob::new(
                "width",
                self.spread,
                0.0,
                1.0,
                "stereo spread of the unison voices",
            ),
            Knob::new("sub", self.sub, 0.0, 1.0, "sine one octave down"),
            Knob::new("noise", self.noise, 0.0, 1.0, "noise level"),
            Knob::new("drive", self.drive, 0.0, 1.0, "saturation"),
            Knob::new(
                "glide",
                self.glide,
                0.0,
                2.0,
                "seconds to slide between notes",
            ),
            Knob::new(
                "vibrato",
                self.lfo_pitch,
                0.0,
                2.0,
                "LFO to pitch, semitones",
            ),
            Knob::new("wobble", self.lfo_cutoff, 0.0, 1.0, "LFO to filter cutoff"),
            Knob::new("lfo", self.lfo_rate, 0.01, 30.0, "LFO rate in Hz"),
        ]
    }

    pub(crate) fn set(&mut self, name: &str, v: f32) {
        match name {
            "cutoff" => self.cutoff = v,
            "res" => self.res = v,
            "env" => self.env_amt = v,
            "attack" => self.aenv.a = v,
            "decay" => self.aenv.d = v,
            "sustain" => self.aenv.s = v,
            "release" => self.aenv.r = v,
            "detune" => self.detune = v,
            "width" => self.spread = v,
            "sub" => self.sub = v,
            "noise" => self.noise = v,
            "drive" => self.drive = v,
            "glide" => self.glide = v,
            "vibrato" => self.lfo_pitch = v,
            "wobble" => self.lfo_cutoff = v,
            "lfo" => self.lfo_rate = v,
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct VaVoice {
    phases: [f32; MAX_UNISON],
    dts: [f32; MAX_UNISON],
    phase2: f32,
    phase_sub: f32,
    dt2: f32,
    dt_sub: f32,
    pitch: f32,
    target: f32,
    vel: f32,
    aenv: Adsr,
    fenv: Adsr,
    lfo: Lfo,
    age: f32,
    filt_l: Svf,
    filt_r: Svf,
    control: usize,
    amp_mod: f32,
    pw: f32,
}

#[inline]
fn osc(wave: Wave, t: f32, dt: f32, pw: f32, table: Option<&WaveTable>) -> f32 {
    match wave {
        Wave::Saw => 2.0 * t - 1.0 - poly_blep(t, dt),
        Wave::Square => {
            let mut s = if t < pw { 1.0 } else { -1.0 };
            s += poly_blep(t, dt);
            let t2 = t + 1.0 - pw;
            // A narrow pulse sits off-centre; take the offset out so it
            // does not eat headroom below the audible range.
            s - poly_blep(t2 - t2.floor(), dt) - (2.0 * pw - 1.0)
        }
        Wave::Tri => 1.0 - 4.0 * (t - 0.5).abs(),
        Wave::Sine => sine_at(t),
        Wave::Table => table.map_or(0.0, |w| w.sample(t, dt)),
    }
}

/// Offset of unison voice `u` of `n` in -1..1, centre voice at 0.
#[inline]
fn unison_pos(u: usize, n: usize) -> f32 {
    if n <= 1 {
        0.0
    } else {
        2.0 * u as f32 / (n - 1) as f32 - 1.0
    }
}

impl VaVoice {
    pub fn start(p: &VaPatch, s: Strike, sr: f32, rng: &mut Rng) -> Self {
        let n = (p.unison as usize).clamp(1, MAX_UNISON);
        let mut phases = [0.0; MAX_UNISON];
        if n > 1 {
            for ph in phases.iter_mut().take(n) {
                *ph = rng.unit();
            }
        }
        let mut aenv = Adsr::default();
        aenv.trigger(p.aenv, sr);
        let mut fenv = Adsr::default();
        fenv.trigger(p.fenv, sr);
        Self {
            phases,
            dts: [0.0; MAX_UNISON],
            phase2: if n > 1 { rng.unit() } else { 0.0 },
            phase_sub: 0.0,
            dt2: 0.0,
            dt_sub: 0.0,
            pitch: s.glide_from.unwrap_or(s.pitch),
            target: s.pitch,
            vel: s.vel,
            aenv,
            fenv,
            lfo: Lfo::new(p.lfo_rate, sr, 0.0),
            age: 0.0,
            filt_l: Svf::default(),
            filt_r: Svf::default(),
            control: 0,
            amp_mod: 1.0,
            pw: p.pw,
        }
    }

    pub fn release(&mut self) {
        self.aenv.release();
        self.fenv.release();
    }

    pub fn slide_to(&mut self, pitch: f32, vel: f32) -> bool {
        if self.aenv.is_released() {
            return false;
        }
        self.target = pitch;
        self.vel = vel;
        true
    }

    fn update(&mut self, p: &VaPatch, sr: f32) {
        let n = (p.unison as usize).clamp(1, MAX_UNISON);
        self.aenv.configure(p.aenv, sr);
        self.fenv.configure(p.fenv, sr);
        self.lfo.set_rate(p.lfo_rate, sr);

        if p.glide > 0.0005 {
            let k = 1.0 - (-(CONTROL as f32) / (p.glide * 0.3 * sr)).exp();
            self.pitch += (self.target - self.pitch) * k;
        } else {
            self.pitch = self.target;
        }

        let fade = if p.lfo_delay > 0.0 {
            (self.age / (p.lfo_delay * sr)).min(1.0)
        } else {
            1.0
        };
        let lfo = self.lfo.advance(CONTROL as f32) * fade;
        self.age += CONTROL as f32;

        let pitch = self.pitch + lfo * p.lfo_pitch;
        let nyquist = 0.45;
        for u in 0..n {
            let cents = unison_pos(u, n) * p.detune * 0.5;
            self.dts[u] = (midi_to_hz(pitch + cents / 100.0) / sr).min(nyquist);
        }
        self.dt2 = (midi_to_hz(pitch + p.osc2_semi + p.osc2_cents / 100.0) / sr).min(nyquist);
        self.dt_sub = midi_to_hz(pitch - 12.0) / sr;

        let fenv = self.fenv.advance(CONTROL);
        let cut = p.cutoff
            + p.env_amt * fenv
            + p.lfo_cutoff * lfo * 0.5
            + p.keytrack * (self.pitch - 60.0) / 120.0
            + p.vel_cutoff * (self.vel - 0.75);
        let hz = 20.0 * 1000f32.powf(cut.clamp(0.0, 1.0));
        let q = 0.6 + p.res * p.res * 14.0;
        self.filt_l.set(hz, q, sr);
        self.filt_r.set(hz, q, sr);

        self.amp_mod =
            (1.0 - p.vel_amp + p.vel_amp * self.vel) * (1.0 - p.lfo_amp * (0.5 - 0.5 * lfo));
        self.pw = (p.pw + p.lfo_pw * lfo * 0.45).clamp(0.05, 0.95);
    }

    pub fn render(
        &mut self,
        p: &VaPatch,
        sr: f32,
        rng: &mut Rng,
        l: &mut [f32],
        r: &mut [f32],
    ) -> bool {
        let n = (p.unison as usize).clamp(1, MAX_UNISON);
        let norm = p.osc1_level / (n as f32).sqrt();
        let mut gains = [(0.0f32, 0.0f32); MAX_UNISON];
        for (u, g) in gains.iter_mut().enumerate().take(n) {
            let theta = (unison_pos(u, n) * p.spread + 1.0) * FRAC_PI_4;
            *g = (theta.cos() * norm, theta.sin() * norm);
        }
        let table = p.table.as_deref();
        let centre = std::f32::consts::FRAC_1_SQRT_2;
        // Resonance adds level; pull the input down as it rises.
        let pre = 1.0 / (1.0 + p.res * 0.8);

        for (ol, or) in l.iter_mut().zip(r.iter_mut()) {
            if self.control == 0 {
                self.update(p, sr);
                self.control = CONTROL;
            }
            self.control -= 1;

            let mut sl = 0.0;
            let mut sr_ = 0.0;
            #[expect(
                clippy::needless_range_loop,
                reason = "the index walks several parallel arrays"
            )]
            for u in 0..n {
                let dt = self.dts[u];
                let s = osc(p.osc1, self.phases[u], dt, self.pw, table);
                sl += s * gains[u].0;
                sr_ += s * gains[u].1;
                let ph = self.phases[u] + dt;
                self.phases[u] = ph - ph.floor();
            }
            let mut mid = 0.0;
            if p.osc2_level > 0.0 {
                mid += osc(p.osc2, self.phase2, self.dt2, self.pw, None) * p.osc2_level;
                let ph = self.phase2 + self.dt2;
                self.phase2 = ph - ph.floor();
            }
            if p.sub > 0.0 {
                mid += sine_at(self.phase_sub) * p.sub;
                let ph = self.phase_sub + self.dt_sub;
                self.phase_sub = ph - ph.floor();
            }
            if p.noise > 0.0 {
                mid += rng.bipolar() * p.noise;
            }
            sl = (sl + mid * centre) * pre;
            sr_ = (sr_ + mid * centre) * pre;

            let (fl, fr) = match p.filter {
                FilterMode::Low => (self.filt_l.tick(sl).low, self.filt_r.tick(sr_).low),
                FilterMode::Band => (self.filt_l.tick(sl).band, self.filt_r.tick(sr_).band),
                FilterMode::High => (self.filt_l.tick(sl).high, self.filt_r.tick(sr_).high),
                FilterMode::Off => (sl, sr_),
            };
            let amp = self.aenv.tick() * self.amp_mod;
            *ol += drive(fl, p.drive) * amp;
            *or += drive(fr, p.drive) * amp;
        }
        !self.aenv.is_idle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(p: &VaPatch, pitch: f32, secs: f32) -> (Vec<f32>, Vec<f32>, bool) {
        let sr = 48000.0;
        let mut rng = Rng::new(7);
        let mut v = VaVoice::start(
            p,
            Strike {
                pitch,
                vel: 0.8,
                glide_from: None,
            },
            sr,
            &mut rng,
        );
        let n = (sr * secs) as usize;
        let mut l = vec![0.0; n];
        let mut r = vec![0.0; n];
        let alive = v.render(p, sr, &mut rng, &mut l, &mut r);
        (l, r, alive)
    }

    #[test]
    fn every_wave_sounds_and_stays_bounded() {
        for wave in [Wave::Saw, Wave::Square, Wave::Tri, Wave::Sine] {
            let p = VaPatch {
                osc1: wave,
                ..VaPatch::default()
            };
            for pitch in [24.0, 60.0, 108.0] {
                let (l, _, alive) = run(&p, pitch, 0.2);
                let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                assert!(alive);
                assert!(peak > 0.02 && peak < 2.0, "{wave:?} at {pitch}: {peak}");
                assert!(l.iter().all(|s| s.is_finite()));
            }
        }
    }

    #[test]
    fn unison_spreads_across_the_stereo_field() {
        let p = VaPatch {
            unison: 7,
            detune: 30.0,
            spread: 1.0,
            ..VaPatch::default()
        };
        let (l, r, _) = run(&p, 57.0, 0.3);
        let diff: f32 = l.iter().zip(&r).map(|(a, b)| (a - b).abs()).sum();
        assert!(diff > 1.0);
    }

    #[test]
    fn wavetable_is_band_limited_and_normalised() {
        let saw: Vec<f32> = (1..=64).map(|n| 1.0 / n as f32).collect();
        let t = WaveTable::from_harmonics(&saw);
        let low = t.sample(0.1, 0.001);
        assert!(low.abs() <= 1.001);
        // At a high pitch only the fundamental survives: a sine.
        let high: Vec<f32> = (0..64).map(|i| t.sample(i as f32 / 64.0, 0.4)).collect();
        let peak = high.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak < 0.75, "{peak}");
    }

    #[test]
    fn a_released_note_ends() {
        let sr = 48000.0;
        let p = VaPatch::default();
        let mut rng = Rng::new(1);
        let mut v = VaVoice::start(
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
        assert!(v.render(&p, sr, &mut rng, &mut l, &mut r));
        v.release();
        let mut l = vec![0.0; 96000];
        let mut r = vec![0.0; 96000];
        assert!(!v.render(&p, sr, &mut rng, &mut l, &mut r));
    }
}
