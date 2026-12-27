//! One sound of the library as an instrument for someone else's studio: the
//! plugin is a thin shell around this.

use std::sync::{Arc, LazyLock};

use crate::dsp::db_to_gain;
use crate::engine::{Channel, Engine, FxCfg, Program, Shared};
use crate::live::{LiveNote, Router};
use crate::model::{Inst, Song};
use crate::sounds::{self, CHANNEL_KNOBS};
use crate::synth::Knob;

/// Knobs of the sound itself. What each one is depends on the sound.
pub const KNOBS: usize = 24;
const FIRST_KNOB: u32 = 100;
pub const SOUND: u32 = 0;

/// The mixer knobs offered, each with an id that never changes: projects
/// remember their automation by it. New ones go at the end.
const MIXER: [(u32, &str); 23] = [
    (1, "level"),
    (2, "pan"),
    (3, "tune"),
    (4, "locut"),
    (5, "hicut"),
    (6, "eqlow"),
    (7, "eqmid"),
    (8, "eqfreq"),
    (9, "eqq"),
    (10, "eqhigh"),
    (11, "comp"),
    (12, "ratio"),
    (13, "compatt"),
    (14, "comprel"),
    (15, "makeup"),
    (16, "crush"),
    (17, "chorus"),
    (18, "reverb"),
    (19, "delay"),
    (20, "human"),
    (21, "mono"),
    (22, "oct"),
    (23, "amp"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Which sound of the library, by position.
    Sound,
    Mixer(&'static str),
    /// Knob N of the sound: 0 leaves it where the sound has it, -1 and 1
    /// are its ends.
    Knob(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct Param {
    pub id: u32,
    pub kind: Kind,
    pub min: f64,
    pub max: f64,
    pub default: f64,
}

static PARAMS: LazyLock<Vec<Param>> = LazyLock::new(|| {
    let start = (sounds::library().iter())
        .position(|s| s.name == "keys.rhodes")
        .unwrap_or(0);
    let mut all = vec![Param {
        id: SOUND,
        kind: Kind::Sound,
        min: 0.0,
        max: sounds::library().len().saturating_sub(1) as f64,
        default: start as f64,
    }];
    for (id, name) in MIXER {
        let Some((_, min, max, _)) = CHANNEL_KNOBS.iter().find(|k| k.0 == name) else {
            continue;
        };
        let (min, max) = (f64::from(*min), f64::from(*max));
        // Relative to the sound, whose own setting differs per sound.
        let (min, max, default) = match name {
            "oct" => (-3.0, 3.0, 0.0),
            "chorus" | "amp" | "mono" => (-1.0, 1.0, 0.0),
            "eqfreq" => (min, max, 1000.0),
            "eqq" => (min, max, 1.0),
            "ratio" => (min, max, 4.0),
            "compatt" => (min, max, 10.0),
            "comprel" => (min, max, 120.0),
            // A studio has its own reverb, delay and players.
            _ => (min, max, 0.0),
        };
        all.push(Param {
            id,
            kind: Kind::Mixer(name),
            min,
            max,
            default,
        });
    }
    all.extend((0..KNOBS).map(|i| Param {
        id: FIRST_KNOB + i as u32,
        kind: Kind::Knob(i),
        min: -1.0,
        max: 1.0,
        default: 0.0,
    }));
    all
});

pub fn params() -> &'static [Param] {
    &PARAMS
}

pub fn index_of(id: u32) -> Option<usize> {
    PARAMS.iter().position(|p| p.id == id)
}

impl Param {
    /// Moves in whole steps.
    pub fn stepped(&self) -> bool {
        matches!(self.kind, Kind::Sound | Kind::Mixer("mono" | "oct"))
    }

    /// `knobs` are those of the sound in use.
    pub fn name(&self, knobs: &[Knob]) -> String {
        match self.kind {
            Kind::Sound => "sound".into(),
            Kind::Mixer(name) => name.into(),
            Kind::Knob(i) => knobs
                .get(i)
                .map_or_else(|| format!("knob {}", i + 1), |k| k.name.into()),
        }
    }

    pub fn text(&self, value: f64, knobs: &[Knob]) -> String {
        let round = |v: f64| {
            let text = format!("{v:.3}");
            let text = text.trim_end_matches('0').trim_end_matches('.');
            if text == "-0" { "0" } else { text }.to_string()
        };
        match self.kind {
            Kind::Sound => sounds::library()
                .get(value.round().max(0.0) as usize)
                .map_or_else(String::new, |s| s.name.into()),
            Kind::Mixer("mono") => match value.round() as i32 {
                0 => "as the sound",
                n if n > 0 => "on",
                _ => "off",
            }
            .into(),
            Kind::Mixer(_) => round(value),
            Kind::Knob(i) => knobs
                .get(i)
                .map_or_else(|| "-".into(), |k| round(f64::from(knob_value(k, value)))),
        }
    }

    pub fn parse(&self, text: &str, knobs: &[Knob]) -> Option<f64> {
        let text = text.trim();
        let number = || text.parse::<f64>().ok().filter(|v| v.is_finite());
        let value = match self.kind {
            Kind::Sound => sounds::library().iter().position(|s| s.name == text)? as f64,
            Kind::Mixer("mono") => match text {
                "on" => 1.0,
                "off" => -1.0,
                "as the sound" => 0.0,
                _ => number()?,
            },
            Kind::Mixer(_) => number()?,
            Kind::Knob(i) => match knobs.get(i) {
                None => 0.0,
                Some(k) => {
                    let v = number()?;
                    let (at, min, max) = (f64::from(k.value), f64::from(k.min), f64::from(k.max));
                    if v >= at {
                        (v - at) / (max - at).max(1e-9)
                    } else {
                        (v - at) / (at - min).max(1e-9)
                    }
                }
            },
        };
        Some(value.clamp(self.min, self.max))
    }
}

/// What a knob is set to when its parameter stands at `turn`, -1..1.
fn knob_value(k: &Knob, turn: f64) -> f32 {
    let turn = turn.clamp(-1.0, 1.0) as f32;
    let to = if turn < 0.0 { k.min } else { k.max };
    k.value + (to - k.value) * turn.abs()
}

/// The knobs of a sound of the library.
pub fn knobs_of(sound: usize) -> Vec<Knob> {
    let mut knobs = sounds::library()
        .get(sound)
        .map_or(Vec::new(), |s| s.patch.knobs());
    knobs.truncate(KNOBS);
    knobs
}

/// A sound made ready away from the audio thread.
#[derive(Debug)]
pub struct Loaded {
    program: Arc<Program>,
    /// As the sound comes, before any parameter.
    own: Own,
    knobs: Vec<Knob>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Own {
    gain: f32,
    chorus: f32,
    amp: f32,
    mono: bool,
    human: (f32, f32),
}

impl Loaded {
    /// Takes as long as playing a note or two: it measures the sound's level.
    pub fn new(sound: usize) -> Option<Box<Self>> {
        let sound = sounds::library().get(sound)?;
        let song = Song {
            insts: vec![Inst {
                name: "doinu".into(),
                sound: sound.name.into(),
                opts: vec![("human".into(), 1.0)],
                duck_by: None,
                comments: Vec::new(),
                line: 0,
            }],
            ..Song::default()
        };
        let channel = crate::compile::build_channel(&song, 0)?;
        let mut knobs = sound.patch.knobs();
        knobs.truncate(KNOBS);
        Some(Box::new(Self {
            own: Own {
                gain: channel.gain,
                chorus: channel.chorus,
                amp: channel.amp,
                mono: channel.mono,
                human: (channel.human_ms, channel.human_vel),
            },
            knobs,
            program: Arc::new(Program {
                channels: vec![Channel {
                    duck: 0.0,
                    ..channel
                }],
                fx: FxCfg::default(),
                ..Program::empty()
            }),
        }))
    }
}

/// The playing half: everything here is safe to call from an audio thread.
#[derive(Debug)]
pub struct Instrument {
    engine: Engine,
    own: Own,
    knobs: Vec<Knob>,
    values: Vec<f64>,
    router: Router,
}

impl Instrument {
    /// Allocates; `values` go with [`params`].
    pub fn new(sample_rate: f32, loaded: Loaded, values: &[f64]) -> Self {
        // Made now, not in the middle of the first swap.
        LazyLock::force(&EMPTY);
        let mut engine = Engine::new(sample_rate, Arc::new(Shared::default()));
        engine.open_master();
        drop(engine.load(loaded.program));
        let mut i = Self {
            engine,
            own: loaded.own,
            knobs: loaded.knobs,
            values: values.to_vec(),
            router: Router::default(),
        };
        i.values.resize(PARAMS.len(), 0.0);
        i.apply_all();
        i
    }

    /// Change the sound. What comes back is the old one, to be dropped
    /// elsewhere.
    pub fn swap(&mut self, mut new: Box<Loaded>) -> Box<Loaded> {
        self.engine_silence();
        std::mem::swap(&mut self.own, &mut new.own);
        std::mem::swap(&mut self.knobs, &mut new.knobs);
        let program = std::mem::replace(&mut new.program, Arc::clone(&EMPTY));
        new.program = self.engine.load(program);
        self.apply_all();
        new
    }

    fn engine_silence(&mut self) {
        let engine = &mut self.engine;
        self.router.silence(&mut |n| play(engine, n));
    }

    /// Set a parameter by its place in [`params`].
    pub fn set(&mut self, index: usize, value: f64) {
        if let Some(v) = self.values.get_mut(index) {
            *v = value;
            self.apply(index);
        }
    }

    fn apply_all(&mut self) {
        for i in 0..self.values.len() {
            self.apply(i);
        }
    }

    fn apply(&mut self, index: usize) {
        let (Some(param), Some(value)) = (PARAMS.get(index), self.values.get(index)) else {
            return;
        };
        let (own, knobs) = (self.own, &self.knobs);
        let Some(ch) = self.engine.channel_mut(0) else {
            return;
        };
        let v = *value as f32;
        match param.kind {
            // Comes in through `swap`.
            Kind::Sound => {}
            Kind::Knob(i) => {
                if let Some(k) = knobs.get(i) {
                    ch.patch.turn(k.name, knob_value(k, *value));
                }
            }
            Kind::Mixer(name) => match name {
                "level" => ch.gain = own.gain * db_to_gain(v),
                "pan" => ch.pan = v,
                "tune" | "oct" => {
                    let at = |name| {
                        (PARAMS.iter().position(|p| p.kind == Kind::Mixer(name)))
                            .and_then(|i| self.values.get(i).copied())
                            .unwrap_or(0.0)
                    };
                    let (tune, oct) = (at("tune"), at("oct"));
                    if let Some(ch) = self.engine.channel_mut(0) {
                        ch.tune = (tune + 12.0 * oct.round()) as f32;
                    }
                }
                "locut" => ch.locut = v,
                "hicut" => ch.hicut = v,
                "eqlow" => ch.eq.low = v,
                "eqmid" => ch.eq.mid = v,
                "eqfreq" => ch.eq.mid_hz = v,
                "eqq" => ch.eq.q = v,
                "eqhigh" => ch.eq.high = v,
                "comp" => ch.comp.threshold = v,
                "ratio" => ch.comp.ratio = v,
                "compatt" => ch.comp.attack = v / 1000.0,
                "comprel" => ch.comp.release = v / 1000.0,
                "makeup" => ch.comp.makeup = v,
                "crush" => ch.crush = v,
                "chorus" => ch.chorus = (own.chorus + v).clamp(0.0, 1.0),
                "amp" => ch.amp = (own.amp + v).clamp(0.0, 1.0),
                "reverb" => ch.reverb = v,
                "delay" => ch.delay = v,
                "human" => {
                    (ch.human_ms, ch.human_vel) = (own.human.0 * v, own.human.1 * v);
                }
                "mono" => {
                    ch.mono = match v.round() as i32 {
                        0 => own.mono,
                        n => n > 0,
                    }
                }
                _ => {}
            },
        }
    }

    pub fn note_on(&mut self, key: usize, vel: f32) {
        let engine = &mut self.engine;
        self.router.down(key, vel, 0, &mut |n| play(engine, n));
    }

    pub fn note_off(&mut self, key: usize) {
        let engine = &mut self.engine;
        self.router.up(key, &mut |n| play(engine, n));
    }

    pub fn all_off(&mut self) {
        self.engine_silence();
    }

    pub fn midi(&mut self, bytes: &[u8]) {
        let engine = &mut self.engine;
        self.router.message(bytes, 0, &mut |n| play(engine, n));
    }

    pub fn set_bpm(&mut self, bpm: f32) {
        if bpm.is_finite() {
            self.engine.set_bpm(bpm.clamp(20.0, 999.0));
        }
    }

    /// Silence, as if nothing had been played.
    pub fn reset(&mut self) {
        self.router = Router::default();
        self.engine.reset();
    }

    /// Fill interleaved stereo.
    pub fn process(&mut self, out: &mut [f32]) {
        self.engine.process(out, 2);
    }
}

static EMPTY: LazyLock<Arc<Program>> = LazyLock::new(|| Arc::new(Program::empty()));

fn play(engine: &mut Engine, note: LiveNote) {
    match note {
        LiveNote::On { chan, pitch, vel } => engine.note_on(chan, f32::from(pitch), vel),
        LiveNote::Off { chan, pitch } => engine.note_off(chan, f32::from(pitch)),
    }
}

/// The settings as text, sounds and knobs by name, so that a project opens
/// the same after the library has grown.
pub fn save(values: &[f64]) -> String {
    let sound = values.first().map_or(0, |v| v.round().max(0.0) as usize);
    let knobs = knobs_of(sound);
    let mut o = String::from("doinu 1\n");
    for (p, v) in PARAMS.iter().zip(values) {
        match p.kind {
            Kind::Sound => o.push_str(&format!("sound {}\n", p.text(*v, &knobs))),
            Kind::Mixer(name) => o.push_str(&format!("mixer {name} {v}\n")),
            Kind::Knob(i) => {
                let name = knobs.get(i).map_or("-", |k| k.name);
                o.push_str(&format!("knob {i} {name} {v}\n"));
            }
        }
    }
    o
}

/// `None` when the text is not settings, or names a sound there is not.
pub fn restore(text: &str) -> Option<Vec<f64>> {
    let mut lines = text.lines();
    (lines.next()? == "doinu 1").then_some(())?;
    let mut values: Vec<f64> = PARAMS.iter().map(|p| p.default).collect();
    let mut knobs = knobs_of(values[0] as usize);
    for line in lines {
        let words: Vec<&str> = line.split(' ').collect();
        let (kind, value) = match words[..] {
            ["sound", name] => {
                let at = sounds::library().iter().position(|s| s.name == name)?;
                values[0] = at as f64;
                knobs = knobs_of(at);
                continue;
            }
            ["mixer", name, value] => {
                let known = PARAMS.iter().find(|p| p.kind == Kind::Mixer(name_of(name)));
                let Some(p) = known else { continue };
                (p.kind, value)
            }
            ["knob", i, name, value] => {
                let i = (knobs.iter().position(|k| k.name == name)).or_else(|| i.parse().ok())?;
                (Kind::Knob(i), value)
            }
            _ => continue,
        };
        let value: f64 = value.parse().ok().filter(|v: &f64| v.is_finite())?;
        if let Some(i) = PARAMS.iter().position(|p| p.kind == kind) {
            values[i] = value.clamp(PARAMS[i].min, PARAMS[i].max);
        }
    }
    Some(values)
}

/// The library's own copy of a mixer knob's name; empty when unknown.
fn name_of(name: &str) -> &'static str {
    MIXER
        .iter()
        .find(|(_, n)| *n == name)
        .map_or("", |(_, n)| n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Vec<f64> {
        params().iter().map(|p| p.default).collect()
    }

    fn at(name: &'static str) -> usize {
        (params().iter())
            .position(|p| p.kind == Kind::Mixer(name))
            .unwrap()
    }

    fn sound(name: &str) -> usize {
        sounds::library()
            .iter()
            .position(|s| s.name == name)
            .unwrap()
    }

    fn peak(i: &mut Instrument, seconds: f32) -> f32 {
        let mut out = vec![0.0; (seconds * 48_000.0) as usize * 2];
        i.process(&mut out);
        out.iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    #[test]
    fn every_sound_plays_and_falls_silent() {
        let all: Vec<usize> = (0..sounds::library().len()).collect();
        let some = |part: &[usize]| {
            let mut i = Instrument::new(48_000.0, *Loaded::new(part[0]).unwrap(), &defaults());
            for n in part {
                let s = &sounds::library()[*n];
                drop(i.swap(Loaded::new(*n).unwrap()));
                assert!(s.patch.knobs().len() <= KNOBS, "{}", s.name);
                i.note_on(60, 0.9);
                let loud = peak(&mut i, 0.5);
                assert!(loud > 0.003 && loud < 2.0, "{}: {loud}", s.name);
                i.note_off(60);
                i.reset();
                assert_eq!(peak(&mut i, 0.05), 0.0, "{}", s.name);
            }
        };
        std::thread::scope(|scope| {
            for part in all.chunks(all.len().div_ceil(4)) {
                scope.spawn(move || some(part));
            }
        });
    }

    #[test]
    fn a_reset_makes_the_same_sound_again() {
        let mut values = defaults();
        for (name, v) in [
            ("reverb", 0.5),
            ("delay", 0.5),
            ("chorus", 1.0),
            ("amp", 0.6),
            ("comp", -30.0),
        ] {
            values[at(name)] = v;
        }
        let new = || Loaded::new(sound("pad.warm")).unwrap();
        let mut i = Instrument::new(48_000.0, *new(), &values);
        let mut take = || {
            let mut out = vec![0.0; 96_000];
            i.note_on(57, 0.8);
            i.process(&mut out);
            i.reset();
            out
        };
        assert_eq!(take(), take());
    }

    #[test]
    fn parameters_reach_the_sound_at_once_and_survive_a_swap() {
        let load = |n| Loaded::new(sound(n)).unwrap();
        let mut i = Instrument::new(48_000.0, *load("keys.organ"), &defaults());
        i.note_on(60, 0.8);
        peak(&mut i, 0.3);
        let loud = peak(&mut i, 0.3);
        i.set(at("level"), -40.0);
        peak(&mut i, 0.1);
        assert!(peak(&mut i, 0.3) < loud * 0.05);
        drop(i.swap(load("keys.rhodes")));
        i.note_on(60, 0.8);
        assert!(peak(&mut i, 0.3) < loud * 0.05);
    }

    #[test]
    fn settings_and_their_text_come_back_the_same() {
        let mut values = defaults();
        values[0] = sound("bass.reese") as f64;
        for (i, p) in params().iter().enumerate().skip(1) {
            let v = p.min + (p.max - p.min) * (i as f64 * 0.37).fract();
            values[i] = if p.stepped() { v.round() } else { v };
        }
        assert_eq!(restore(&save(&values)), Some(values.clone()));
        let knobs = knobs_of(values[0] as usize);
        values[at("hicut")] = 19_294.117_647_058_825;
        for (p, v) in params().iter().zip(&values) {
            let text = p.text(*v, &knobs);
            let back = p.parse(&text, &knobs).unwrap();
            assert_eq!(p.text(back, &knobs), text, "{}", p.name(&knobs));
        }
        assert_eq!(restore("rubbish"), None);
        assert_eq!(restore("doinu 1\nsound no.such\n"), None);
    }

    #[test]
    fn the_pedal_holds_notes_whichever_way_they_come() {
        let load = Loaded::new(sound("keys.organ")).unwrap();
        let mut i = Instrument::new(48_000.0, *load, &defaults());
        i.midi(&[0xB0, 64, 127]);
        i.note_on(60, 0.8);
        i.note_off(60);
        peak(&mut i, 1.0);
        assert!(peak(&mut i, 0.2) > 0.01);
        i.midi(&[0xB0, 64, 0]);
        peak(&mut i, 1.0);
        assert!(peak(&mut i, 0.2) < 0.001);
    }

    #[test]
    fn ids_never_repeat() {
        let mut ids: Vec<u32> = params().iter().map(|p| p.id).collect();
        assert_eq!(ids.len(), 1 + MIXER.len() + KNOBS);
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 1 + MIXER.len() + KNOBS);
    }
}
