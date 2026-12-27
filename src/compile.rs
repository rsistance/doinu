//! Turn a song into a program: calibrated channels and, for every section,
//! a sorted list of timed notes. All of the musical interpretation happens
//! here — scale degrees, chord tones, voicings, holds, swing, ratchets — so
//! the engine only ever sees pitches and times.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::dsp::db_to_gain;
use crate::engine::{Channel, Event, FxCfg, Move, MoveKnob, Program, Row};
use crate::model::{Cell, Lane, Pitch, Song, SongRow};
use crate::parse::parse_beats;
use crate::sounds::{self, CHANNEL_KNOBS, Role, Sound};
use crate::strip::{CompCfg, EqCfg};
use crate::theory::{Chord, Key, parse_any_chord};

/// Calibration renders a few seconds of audio per sound; the editor compiles
/// on every keystroke, so remember the answers.
static CALIBRATION: LazyLock<Mutex<HashMap<String, f32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn calibrated(sound: &Sound, key: String, patch: &crate::synth::Patch, pitch: f32) -> f32 {
    // A poisoned cache still holds valid gains.
    let mut cache = CALIBRATION.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.len() > 2048 {
        cache.clear();
    }
    *cache
        .entry(format!("{}|{key}|{pitch}", sound.name))
        .or_insert_with(|| sounds::calibrate(patch, pitch))
}

/// The octave an instrument plays in: its own setting, else the sound's.
pub fn inst_octave(song: &Song, inst: usize) -> i32 {
    let Some(i) = song.insts.get(inst) else {
        return 4;
    };
    i.opt("oct")
        .map(|o| o as i32)
        .or_else(|| sounds::find(&i.sound).map(|s| s.octave))
        .unwrap_or(4)
}

pub fn build_channel(song: &Song, inst: usize) -> Option<Channel> {
    let i = song.insts.get(inst)?;
    let sound = sounds::find(&i.sound).or_else(|| sounds::library().first())?;
    let mut patch = sound.patch.clone();
    let mut patch_key = String::new();
    for (k, v) in &i.opts {
        if CHANNEL_KNOBS.iter().any(|(name, ..)| name == k) {
            continue;
        }
        if patch.set(k, *v).is_ok() {
            patch_key.push_str(&format!("{k}={v};"));
        }
    }
    if let crate::synth::Patch::Sample(s) = &mut patch
        && s.bars > 0.0
    {
        // Fit the recording to whole bars of the song: faster is higher.
        let (lo, hi) = s.whole();
        let natural = (hi - lo) / f64::from(s.data.rate.max(1.0));
        let wanted =
            f64::from(s.bars) * f64::from(song.beats_per_bar) * 60.0 / f64::from(song.bpm.max(1.0));
        s.fit = (12.0 * (natural / wanted.max(1e-3)).log2()) as f32;
        patch_key.push_str(&format!("fit={:.2};", s.fit));
    }
    let role = sound.role;
    let defaults = role.defaults();
    let octave = inst_octave(song, inst);
    let pitch = if role.is_drum() || patch.is_unpitched() {
        60.0
    } else {
        (12 * (octave + 1) + 7) as f32
    };
    let trim = calibrated(sound, patch_key, &patch, pitch);
    let level = defaults.level + sound.level + i.opt("level").unwrap_or(0.0);
    let knob = |name: &str| {
        i.opt(name)
            .unwrap_or_else(|| sounds::channel_default(name, sound))
    };
    let human = i.opt("human").unwrap_or(0.5) * 2.0;
    Some(Channel {
        name: i.name.clone(),
        patch,
        role,
        gain: trim * db_to_gain(level),
        trim,
        pan: i.opt("pan").unwrap_or(0.0),
        reverb: i.opt("reverb").unwrap_or(sound.reverb),
        delay: i.opt("delay").unwrap_or(sound.delay),
        duck: i.opt("duck").unwrap_or(sound.duck),
        duck_by: (i.duck_by.as_deref())
            .and_then(|by| song.inst(by))
            .map(|i| i as u16),
        duck_release: knob("duckrel") / 1000.0,
        eq: EqCfg {
            low: knob("eqlow"),
            mid: knob("eqmid"),
            mid_hz: knob("eqfreq"),
            q: knob("eqq"),
            high: knob("eqhigh"),
        },
        comp: CompCfg {
            threshold: knob("comp"),
            ratio: knob("ratio"),
            attack: knob("compatt") / 1000.0,
            release: knob("comprel") / 1000.0,
            makeup: knob("makeup"),
        },
        locut: i.opt("locut").unwrap_or(0.0),
        hicut: i.opt("hicut").unwrap_or(0.0),
        amp: i.opt("amp").unwrap_or(sound.amp),
        crush: i.opt("crush").unwrap_or(0.0),
        chorus: i.opt("chorus").unwrap_or(sound.chorus),
        mono: i.opt("mono").map_or(sound.mono, |m| m >= 0.5),
        choke: sound.choke,
        tune: i.opt("tune").unwrap_or(0.0),
        human_ms: defaults.human_ms * human,
        human_vel: defaults.human_vel * human,
    })
}

pub fn fx_config(song: &Song) -> FxCfg {
    let mut fx = FxCfg::default();
    for (word, pairs) in &song.fx {
        for (k, v) in pairs {
            let number = v.parse::<f32>().ok();
            match (word.as_str(), k.as_str()) {
                ("reverb", "size") => fx.reverb_size = number.unwrap_or(fx.reverb_size),
                ("reverb", "decay") => fx.reverb_decay = number.unwrap_or(fx.reverb_decay),
                ("reverb", "damp") => fx.reverb_damp = number.unwrap_or(fx.reverb_damp),
                ("delay", "time") => fx.delay_beats = parse_beats(v).unwrap_or(fx.delay_beats),
                ("delay", "feedback") => fx.delay_feedback = number.unwrap_or(fx.delay_feedback),
                ("master", "gain") => {
                    fx.master = FxCfg::default().master * db_to_gain(number.unwrap_or(0.0))
                }
                _ => {}
            }
        }
    }
    fx
}

/// The chords of a section laid out in beats, looping.
#[derive(Debug)]
pub struct ChordTrack {
    /// (start beat, chord), sorted.
    spans: Vec<(f64, Chord)>,
    beats: f64,
}

impl ChordTrack {
    pub fn new(song: &Song, prog: Option<&str>) -> Self {
        let bpb = f64::from(song.beats_per_bar);
        let mut spans = Vec::new();
        let mut beats = 0.0;
        if let Some(p) = prog.and_then(|name| song.prog(name)) {
            for bar in &p.bars {
                let each = bpb / bar.len().max(1) as f64;
                for (i, sym) in bar.iter().enumerate() {
                    if let Ok(chord) = parse_any_chord(sym, &song.key) {
                        spans.push((beats + i as f64 * each, chord));
                    }
                }
                beats += bpb;
            }
        }
        if spans.is_empty() {
            spans.push((0.0, song.key.tonic()));
            beats = bpb;
        }
        Self { spans, beats }
    }

    pub fn at(&self, beat: f64) -> &Chord {
        let t = beat.rem_euclid(self.beats) + 1e-6;
        let i = self.spans.partition_point(|(start, _)| *start <= t);
        &self.spans[i.saturating_sub(1)].1
    }

    pub fn bars(&self, beats_per_bar: u32) -> usize {
        (self.beats / f64::from(beats_per_bar)).round() as usize
    }
}

/// What a lane needs to turn its steps into pitches.
#[derive(Debug)]
pub struct Resolver<'a> {
    pub key: &'a Key,
    pub base: i32,
    pub transpose: i32,
    pub unpitched: bool,
    pub bass: bool,
    /// A sliced sample: numbers pick slices instead of notes.
    pub sliced: bool,
}

impl Resolver<'_> {
    pub fn pitch(&self, p: Pitch, chord: &Chord) -> i32 {
        if self.sliced {
            // `1` is the first slice, `1'` the one after the scale's last.
            return match p {
                Pitch::Degree { degree, octave, .. } => {
                    60 + (degree - 1) + self.key.scale.len() as i32 * octave
                }
                Pitch::Abs(m) => m,
                Pitch::Tone { index, .. } => 60 + index - 1,
            };
        }
        self.transpose
            + match p {
                Pitch::Abs(m) => m,
                Pitch::Degree {
                    degree,
                    alter,
                    octave,
                } => {
                    self.base
                        + self.key.root_offset()
                        + self.key.degree(degree)
                        + alter
                        + 12 * octave
                }
                Pitch::Tone { index, octave } => {
                    if index == 1 && self.bass {
                        self.base + chord.bass_offset() + 12 * octave
                    } else {
                        self.base + chord.tone(index) + 12 * octave
                    }
                }
            }
    }

    /// Every pitch a step sounds.
    pub fn cell(&self, cell: &Cell, chord: &Chord, out: &mut Vec<i32>) {
        out.clear();
        match cell {
            Cell::Rest | Cell::Hold => {}
            Cell::Hit => {
                if self.unpitched {
                    out.push(60 + self.transpose);
                } else {
                    out.push(self.pitch(
                        Pitch::Tone {
                            index: 1,
                            octave: 0,
                        },
                        chord,
                    ));
                }
            }
            Cell::Notes(ps) => out.extend(ps.iter().map(|p| self.pitch(*p, chord))),
            Cell::Chord(None) => out.extend(
                chord
                    .voice(self.base + 4)
                    .iter()
                    .map(|p| p + self.transpose),
            ),
            Cell::Chord(Some(sym)) => {
                if let Ok(c) = parse_any_chord(sym, self.key) {
                    out.extend(c.voice(self.base + 4).iter().map(|p| p + self.transpose));
                }
            }
        }
    }
}

pub fn resolver<'a>(song: &'a Song, inst: usize, lane: &Lane) -> Resolver<'a> {
    let sound = song.insts.get(inst).and_then(|i| sounds::find(&i.sound));
    let octave = lane
        .opt("oct")
        .map_or_else(|| inst_octave(song, inst), |o| o as i32);
    Resolver {
        key: &song.key,
        base: 12 * (octave + 1),
        transpose: lane.opt("transpose").map_or(0, |t| t as i32),
        unpitched: sound.is_some_and(|s| s.patch.is_unpitched()),
        bass: sound.is_some_and(|s| s.role == Role::Bass),
        sliced: sound.is_some_and(|s| matches!(s.patch, crate::synth::Patch::Sample(_)))
            && song.insts.get(inst).is_some_and(|i| {
                i.opt("slices").is_some_and(|n| n >= 1.5) || i.opt("hits").is_some_and(|h| h >= 0.5)
            }),
    }
}

/// Bars in one pass of a section: its longest pattern, or one full turn of
/// its progression when that is longer, so short loops still hear every chord.
pub fn pass_bars(song: &Song, row: &SongRow) -> usize {
    let longest = row
        .patterns
        .iter()
        .filter_map(|name| song.pattern(name))
        .map(crate::model::Pattern::bars)
        .max()
        .unwrap_or(1);
    let prog = row
        .prog
        .as_deref()
        .and_then(|name| song.prog(name))
        .map_or(0, |p| p.bars.len());
    longest.max(prog)
}

/// Bars a section lasts: one pass, times its repeat count.
pub fn row_bars(song: &Song, row: &SongRow) -> usize {
    pass_bars(song, row) * row.repeat.max(1) as usize
}

/// Move a time in beats onto the swung grid: the second sixteenth of each
/// eighth lands at `swing` of the way through instead of halfway.
fn swing_warp(t: f64, swing: f64) -> f64 {
    let pair = (t / 0.5).floor();
    let f = t / 0.5 - pair;
    let warped = if f < 0.5 {
        f * swing / 0.5
    } else {
        swing + (f - 0.5) * (1.0 - swing) / 0.5
    };
    (pair + warped) * 0.5
}

fn compile_row(song: &Song, row: &SongRow) -> Row {
    let bpb = f64::from(song.beats_per_bar);
    let bars = row_bars(song, row);
    let chords = ChordTrack::new(song, row.prog.as_deref());
    let song_swing = f64::from(song.swing);
    let mut events: Vec<Event> = Vec::new();
    let mut pitches = Vec::new();

    // Each pattern with where it goes: first bar, bars played, first bar read.
    let named = |names: &'_ [String]| {
        names
            .iter()
            .filter_map(|name| song.pattern(name))
            .collect::<Vec<_>>()
    };
    let mut placed: Vec<(&crate::model::Pattern, usize, usize, usize)> = Vec::new();
    placed.extend(named(&row.patterns).into_iter().map(|p| (p, 0, bars, 0)));
    for p in named(&row.starts) {
        placed.push((p, 0, p.bars().min(bars), 0));
    }
    for p in named(&row.ends) {
        let n = p.bars().min(bars);
        placed.push((p, bars - n, n, p.bars() - n));
    }

    for (pattern, first_bar, count, source) in placed {
        let pattern_bars = pattern.bars();
        for lane in &pattern.lanes {
            let Some(inst) = song.inst(&lane.inst) else {
                continue;
            };
            if row.mutes.contains(&lane.inst) || lane.bars.is_empty() {
                continue;
            }
            let r = resolver(song, inst, lane);
            // An instrument may swing harder or straighter than the song.
            let swing = song.insts[inst]
                .opt("swing")
                .filter(|s| *s >= 0.5)
                .map_or(song_swing, f64::from);
            let gate = f64::from(
                lane.opt("gate")
                    .or_else(|| song.insts[inst].opt("gate"))
                    .unwrap_or(1.0),
            );
            let default_vel = lane.opt("vel").unwrap_or(100.0);
            // `vel=60>110` swells across the lane's own bars, then starts again.
            let vel_to = lane.opt("vel_to").unwrap_or(default_vel);
            let arp = lane.opt("arp").map(|a| a as usize).filter(|_| !r.unpitched);
            let octaves = lane.opt("octaves").map_or(1, |o| o as i32);
            let mut arp_at = 0usize;
            let strum = f64::from(lane.opt("strum").unwrap_or(0.0));
            // Notes still sounding, as (index into `events`, unswung end).
            let mut open: Vec<(usize, f64)> = Vec::new();
            let first = events.len();

            for k in 0..count {
                let bar = first_bar + k;
                let steps = &lane.bars[((source + k) % pattern_bars) % lane.bars.len()];
                let n = steps.len();
                let len = bpb / n as f64;
                let swung = swing > 0.501 && n % (song.beats_per_bar as usize * 2) == 0;
                let warp = |t: f64| if swung { swing_warp(t, swing) } else { t };
                for (i, step) in steps.iter().enumerate() {
                    let start = bar as f64 * bpb + i as f64 * len;
                    match step.cell {
                        Cell::Rest => open.clear(),
                        Cell::Hold => {
                            for (index, end) in &mut open {
                                *end += len;
                                let e = &mut events[*index];
                                e.beats = (warp(*end) - e.beat) as f32;
                            }
                        }
                        // A step for every Nth pass waits its turn in silence.
                        _ if step.every > 1
                            && ((source + k) / lane.bars.len() + 1) % usize::from(step.every)
                                != 0 =>
                        {
                            open.clear();
                        }
                        _ => {
                            open.clear();
                            r.cell(&step.cell, chords.at(start), &mut pitches);
                            if let Some(mode) =
                                arp.filter(|_| matches!(step.cell, Cell::Hit | Cell::Chord(_)))
                            {
                                // One chord tone a step, walking the voiced chord.
                                r.cell(&Cell::Chord(None), chords.at(start), &mut pitches);
                                if let Cell::Chord(Some(_)) = step.cell {
                                    r.cell(&step.cell, chords.at(start), &mut pitches);
                                }
                                pitches.sort_unstable();
                                let one = pitches.clone();
                                for o in 1..octaves {
                                    pitches.extend(one.iter().map(|p| p + 12 * o));
                                }
                                let n = pitches.len().max(1);
                                let at = match mode {
                                    2 => n - 1 - arp_at % n,
                                    3 if n > 1 => {
                                        let k = arp_at % (2 * n - 2);
                                        if k < n { k } else { 2 * n - 2 - k }
                                    }
                                    4 => (arp_at.wrapping_mul(2_654_435_761) >> 7) % n,
                                    // Outside in: lowest, highest, second lowest…
                                    5 => {
                                        let k = arp_at % n;
                                        if k % 2 == 0 { k / 2 } else { n - 1 - k / 2 }
                                    }
                                    _ => arp_at % n,
                                };
                                let pick = pitches.get(at).copied();
                                pitches.clear();
                                pitches.extend(pick);
                                arp_at += 1;
                            }
                            let along = ((source + k) % pattern_bars % lane.bars.len()) as f32
                                + i as f32 / n as f32;
                            let lane_vel = default_vel
                                + (vel_to - default_vel) * along / lane.bars.len() as f32;
                            let vel = step.vel.map_or(lane_vel, f32::from) / 127.0;
                            let hits = step.ratchet.max(1) as usize;
                            let each = len / hits as f64;
                            let shift = f64::from(step.nudge) / 100.0 * len;
                            for h in 0..hits {
                                let t0 = start + h as f64 * each;
                                let beat = (warp(t0) + shift).max(0.0);
                                for (voice, p) in pitches.iter().enumerate() {
                                    // A strummed chord: each note a little after the one below.
                                    let beat = beat
                                        + strum * len * voice as f64 / pitches.len().max(1) as f64;
                                    if h + 1 == hits {
                                        open.push((events.len(), t0 + each));
                                    }
                                    events.push(Event {
                                        beat,
                                        chan: inst as u16,
                                        pitch: (*p).clamp(0, 127) as f32,
                                        vel,
                                        beats: (warp(t0 + each) - warp(t0)) as f32,
                                        chance: step.chance,
                                        glide: step.glide,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            if (gate - 1.0).abs() > 1e-6 {
                for e in &mut events[first..] {
                    e.beats = (f64::from(e.beats) * gate) as f32;
                }
            }
        }
    }
    let total = bars as f64 * bpb;
    for e in &mut events {
        e.beats = e.beats.max(0.01);
        e.beat = e.beat.clamp(0.0, total);
    }
    events.sort_by(|a, b| a.beat.total_cmp(&b.beat));
    let moves = row
        .sweeps
        .iter()
        .filter_map(|s| {
            let chan = song.inst(&s.inst)?;
            let knob = match s.knob.as_str() {
                "level" => MoveKnob::Level,
                "hicut" => MoveKnob::Hicut,
                "locut" => MoveKnob::Locut,
                "reverb" => MoveKnob::Reverb,
                "delay" => MoveKnob::Delay,
                "pan" => MoveKnob::Pan,
                "duck" => MoveKnob::Duck,
                "eqlow" => MoveKnob::EqLow,
                "eqmid" => MoveKnob::EqMid,
                "eqfreq" => MoveKnob::EqFreq,
                "eqhigh" => MoveKnob::EqHigh,
                "comp" => MoveKnob::Comp,
                "amp" => MoveKnob::Amp,
                "crush" => MoveKnob::Crush,
                "chorus" => MoveKnob::Chorus,
                own => {
                    let knobs = sounds::find(&song.insts[chan].sound)?.patch.knobs();
                    MoveKnob::Sound(knobs.iter().find(|k| k.name == own)?.name)
                }
            };
            // A level is written as the fader would show it; the engine
            // wants the distance from where the fader already sits.
            let base = if knob == MoveKnob::Level {
                song.insts[chan].opt("level").unwrap_or(0.0)
            } else {
                0.0
            };
            Some(Move {
                chan: chan as u16,
                knob,
                points: s.points.iter().map(|p| p - base).collect(),
                curve: s.curve,
            })
        })
        .collect();
    Row {
        name: row.name.clone(),
        bpm: row.bpm.unwrap_or(song.bpm),
        moves,
        beats: total,
        events,
    }
}

pub fn compile(song: &Song) -> Program {
    let channels: Vec<Channel> = (0..song.insts.len())
        .filter_map(|i| build_channel(song, i))
        .collect();
    let rows = song
        .effective_rows()
        .iter()
        .map(|r| compile_row(song, r))
        .collect();
    Program {
        bpm: song.bpm,
        beats_per_bar: song.beats_per_bar,
        channels,
        rows,
        fx: fx_config(song),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::load;

    fn program(src: &str) -> Program {
        compile(&load(src).unwrap_or_else(|d| panic!("{d:?}")))
    }

    #[test]
    fn steps_divide_the_bar_evenly() {
        let p = program("inst k kick.808\npattern a\n  k x x x x | x x x\n");
        let beats: Vec<f64> = p.rows[0].events.iter().map(|e| e.beat).collect();
        assert_eq!(p.rows[0].beats, 8.0);
        assert_eq!(beats.len(), 7);
        assert_eq!(&beats[..4], &[0.0, 1.0, 2.0, 3.0]);
        assert!((beats[5] - (4.0 + 4.0 / 3.0)).abs() < 1e-9);
    }

    #[test]
    fn holds_extend_and_rests_cut() {
        let p = program("inst b bass.sub\npattern a\n  b 1 _ _ . 5 . . .\n");
        let e = &p.rows[0].events;
        assert_eq!(e.len(), 2);
        assert!((e[0].beats - 1.5).abs() < 1e-6);
        assert!((e[1].beats - 0.5).abs() < 1e-6);
    }

    #[test]
    fn degrees_follow_the_key_and_octave() {
        let p = program(
            "key D minor\ninst b bass.sub\ninst l lead.saw\npattern a\n  b 1 3 5 1'\n  l 1 b2 7, .\n",
        );
        let pitch = |chan: u16| -> Vec<f32> {
            p.rows[0]
                .events
                .iter()
                .filter(|e| e.chan == chan)
                .map(|e| e.pitch)
                .collect()
        };
        // D2, F2, A2, D3.
        assert_eq!(pitch(0), vec![38.0, 41.0, 45.0, 50.0]);
        // D4, Eb4, C4.
        assert_eq!(pitch(1), vec![62.0, 63.0, 60.0]);
    }

    #[test]
    fn chord_tones_and_voicings_follow_the_progression() {
        let p = program(
            "key C\ninst b bass.sub\ninst k keys.rhodes\nprog p C | Am | F/A | G7\npattern a\n  b @1 | @1 | @1 | @1\n  k @ | @ | @ | @\nsong\n  s: a prog=p\n",
        );
        let bass: Vec<f32> = p.rows[0]
            .events
            .iter()
            .filter(|e| e.chan == 0)
            .map(|e| e.pitch)
            .collect();
        // C2, A1, A1 (slash bass), G1.
        assert_eq!(bass, vec![36.0, 33.0, 33.0, 31.0]);
        let g7: Vec<f32> = p.rows[0]
            .events
            .iter()
            .filter(|e| e.chan == 1 && e.beat >= 12.0)
            .map(|e| e.pitch)
            .collect();
        assert_eq!(g7.len(), 4);
        let mut classes: Vec<i32> = g7.iter().map(|p| *p as i32 % 12).collect();
        classes.sort_unstable();
        assert_eq!(classes, vec![2, 5, 7, 11]);
        assert!(g7.iter().all(|p| (57.0..=70.0).contains(p)), "{g7:?}");
    }

    #[test]
    fn a_progression_loops_under_a_longer_section() {
        let p = program(
            "key C\ninst b bass.sub\nprog p C | G\npattern a\n  b @1\nsong\n  s: a prog=p x2\n",
        );
        let bass: Vec<f32> = p.rows[0].events.iter().map(|e| e.pitch).collect();
        // One bar of pattern under a two-bar progression: a pass is two bars.
        assert_eq!(bass, vec![36.0, 31.0, 36.0, 31.0]);
    }

    #[test]
    fn start_and_end_patterns_play_once_at_the_edges() {
        let src = "inst k kick.808\ninst c crash\ninst s snare.808\npattern beat\n  k x x x x\npattern hit\n  c x . . .\npattern fill\n  s . . x x\nsong\n  a: beat x4 start=hit end=fill\n";
        let p = program(src);
        let beats = |chan: u16| -> Vec<f64> {
            p.rows[0]
                .events
                .iter()
                .filter(|e| e.chan == chan)
                .map(|e| e.beat)
                .collect()
        };
        assert_eq!(p.rows[0].beats, 16.0);
        assert_eq!(beats(0).len(), 16);
        assert_eq!(beats(1), vec![0.0]);
        assert_eq!(beats(2), vec![14.0, 15.0]);
        let song = load(src).unwrap();
        let again = load(&crate::write::write(&song)).unwrap();
        assert_eq!(
            (&again.rows[0].starts, &again.rows[0].ends),
            (&song.rows[0].starts, &song.rows[0].ends)
        );
    }

    #[test]
    fn swing_moves_only_the_off_sixteenths() {
        let p = program("swing 0.66\ninst h hat.closed\npattern a\n  h xxxx xxxx xxxx xxxx\n");
        let e = &p.rows[0].events;
        assert!((e[0].beat - 0.0).abs() < 1e-9);
        assert!((e[1].beat - 0.33).abs() < 1e-6);
        assert!((e[2].beat - 0.5).abs() < 1e-9);
        let straight =
            program("swing 0.66\ninst h hat.closed\npattern a\n  h x x x  x x x  x x x  x x x\n");
        assert!((straight.rows[0].events[1].beat - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn ratchets_and_mutes() {
        let p = program(
            "inst h hat.closed\ninst k kick.808\npattern a\n  h x*4 . . .\n  k x . . .\nsong\n  s: a -k\n",
        );
        let e = &p.rows[0].events;
        assert_eq!(e.len(), 4);
        assert!(e.iter().all(|x| x.chan == 0));
        assert!((e[1].beat - 0.25).abs() < 1e-9);
    }

    #[test]
    fn patterns_of_different_lengths_loop_inside_a_section() {
        let p = program(
            "inst h hat.closed\ninst k kick.808\npattern a\n  k x . . . | x . x .\npattern b\n  h x x\nsong\n  s: a b x2\n",
        );
        assert_eq!(p.rows[0].beats, 16.0);
        assert_eq!(p.rows[0].events.iter().filter(|e| e.chan == 0).count(), 8);
        assert_eq!(p.rows[0].events.iter().filter(|e| e.chan == 1).count(), 6);
    }
}
