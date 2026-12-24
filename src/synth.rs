//! The four sound engines and the patch type that picks between them.
//!
//! A patch is plain data; a voice is the running state for one note. Voices
//! read their patch on every block, so a knob moved while a note sounds is
//! heard on that note.

pub mod drum;
pub mod fm;
pub mod pluck;
pub mod sample;
pub mod va;

pub use drum::{DrumPatch, DrumVoice};
pub use fm::{Algo, FmOp, FmPatch, FmVoice};
pub use pluck::{PluckPatch, PluckVoice};
pub use sample::{SampleData, SamplePatch, SampleVoice};
pub use va::{FilterMode, VaPatch, VaVoice, Wave, WaveTable};

use crate::dsp::Rng;

#[derive(Clone, Debug)]
pub enum Patch {
    Va(VaPatch),
    Fm(FmPatch),
    Pluck(PluckPatch),
    Drum(DrumPatch),
    Sample(SamplePatch),
}

/// One knob a song file can set on an instrument: `name=value`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knob {
    pub name: &'static str,
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub help: &'static str,
}

impl Knob {
    pub(crate) const fn new(
        name: &'static str,
        value: f32,
        min: f32,
        max: f32,
        help: &'static str,
    ) -> Self {
        Self {
            name,
            value,
            min,
            max,
            help,
        }
    }
}

impl Patch {
    pub fn engine(&self) -> &'static str {
        match self {
            Patch::Va(_) => "va",
            Patch::Fm(_) => "fm",
            Patch::Pluck(_) => "pluck",
            Patch::Drum(_) => "drum",
            Patch::Sample(_) => "sample",
        }
    }

    /// An untuned drum plays the same pitch whatever note it is given.
    pub fn is_unpitched(&self) -> bool {
        match self {
            Patch::Drum(d) => !d.tuned,
            Patch::Sample(s) => !s.tuned,
            _ => false,
        }
    }

    pub fn knobs(&self) -> Vec<Knob> {
        match self {
            Patch::Va(p) => p.knobs(),
            Patch::Fm(p) => p.knobs(),
            Patch::Pluck(p) => p.knobs(),
            Patch::Drum(p) => p.knobs(),
            Patch::Sample(p) => p.knobs(),
        }
    }

    /// Set a knob by name. `Err` carries the valid names for this engine.
    pub fn set(&mut self, name: &str, value: f32) -> Result<(), String> {
        let knobs = self.knobs();
        let Some(k) = knobs.iter().find(|k| k.name == name) else {
            let names: Vec<&str> = knobs.iter().map(|k| k.name).collect();
            return Err(format!(
                "`{name}` is not a knob of this {} sound — it has: {}",
                self.engine(),
                names.join(", ")
            ));
        };
        if !value.is_finite() || value < k.min || value > k.max {
            return Err(format!(
                "`{name}={value}` is out of range {}..{}",
                k.min, k.max
            ));
        }
        self.turn(name, value);
        Ok(())
    }

    /// Set a knob already known to exist, to a value already known to fit.
    /// Neither allocates nor fails, so the audio thread may call it.
    pub(crate) fn turn(&mut self, name: &str, value: f32) {
        match self {
            Patch::Va(p) => p.set(name, value),
            Patch::Fm(p) => p.set(name, value),
            Patch::Pluck(p) => p.set(name, value),
            Patch::Drum(p) => p.set(name, value),
            Patch::Sample(p) => p.set(name, value),
        }
    }
}

/// What a voice needs to start a note.
#[derive(Clone, Copy, Debug)]
pub struct Strike {
    /// MIDI pitch, fractional allowed.
    pub pitch: f32,
    /// 0..1.
    pub vel: f32,
    /// Start from this pitch and slide to `pitch`.
    pub glide_from: Option<f32>,
}

#[derive(Debug, Default)]
pub enum Core {
    #[default]
    Idle,
    Va(VaVoice),
    Fm(FmVoice),
    Pluck(PluckVoice),
    Drum(DrumVoice),
    Sample(SampleVoice),
}

impl Core {
    /// Start a note. `string` is scratch memory owned by the voice slot, used
    /// by the plucked-string engine as its delay loop.
    pub fn start(patch: &Patch, s: Strike, sr: f32, rng: &mut Rng, string: &mut [f32]) -> Core {
        match patch {
            Patch::Va(p) => Core::Va(VaVoice::start(p, s, sr, rng)),
            Patch::Fm(p) => Core::Fm(FmVoice::start(p, s, sr)),
            Patch::Pluck(p) => Core::Pluck(PluckVoice::start(p, s, sr, rng, string)),
            Patch::Drum(p) => Core::Drum(DrumVoice::start(p, s, sr, rng)),
            Patch::Sample(p) => Core::Sample(SampleVoice::start(p, s, sr)),
        }
    }

    pub fn matches(&self, patch: &Patch) -> bool {
        matches!(
            (self, patch),
            (Core::Va(_), Patch::Va(_))
                | (Core::Fm(_), Patch::Fm(_))
                | (Core::Pluck(_), Patch::Pluck(_))
                | (Core::Drum(_), Patch::Drum(_))
                | (Core::Sample(_), Patch::Sample(_))
        )
    }

    pub fn release(&mut self) {
        match self {
            Core::Idle => {}
            Core::Va(v) => v.release(),
            Core::Fm(v) => v.release(),
            Core::Pluck(v) => v.release(),
            Core::Drum(v) => v.release(),
            Core::Sample(v) => v.release(),
        }
    }

    /// Legato: move a sounding note to a new pitch without restarting it.
    /// Returns false when the engine cannot, and the caller starts a new
    /// note instead.
    pub fn slide_to(&mut self, pitch: f32, vel: f32) -> bool {
        match self {
            Core::Va(v) => v.slide_to(pitch, vel),
            Core::Fm(v) => v.slide_to(pitch),
            _ => false,
        }
    }

    /// Add this voice into `l` and `r`. Returns false once it has finished.
    pub fn render(
        &mut self,
        patch: &Patch,
        sr: f32,
        rng: &mut Rng,
        string: &mut [f32],
        l: &mut [f32],
        r: &mut [f32],
    ) -> bool {
        match (self, patch) {
            (Core::Va(v), Patch::Va(p)) => v.render(p, sr, rng, l, r),
            (Core::Fm(v), Patch::Fm(p)) => v.render(p, sr, l, r),
            (Core::Pluck(v), Patch::Pluck(p)) => v.render(p, sr, string, l, r),
            (Core::Drum(v), Patch::Drum(p)) => v.render(p, sr, rng, l, r),
            (Core::Sample(v), Patch::Sample(p)) => v.render(p, sr, l, r),
            _ => false,
        }
    }
}
