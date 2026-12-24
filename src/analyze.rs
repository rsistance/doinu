//! Two kinds of feedback for an author who cannot hear the result: `lint`
//! reads the song and says what looks like a mistake, `mix_report` reads a
//! render and says what the mix measures as.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::compile::{ChordTrack, pass_bars, resolver};
use crate::dsp::gain_to_db;
use crate::engine::Program;
use crate::fx::BAND_NAMES;
use crate::model::{Cell, Diag, Pitch, Song};
use crate::render::Rendered;
use crate::sounds::{self, Role};
use crate::theory::midi_name;

const USUAL_STEPS: [usize; 10] = [1, 2, 3, 4, 6, 8, 12, 16, 24, 32];

/// Things that parse but are probably not what was meant.
pub fn lint(song: &Song) -> Vec<Diag> {
    let mut out = Vec::new();
    let rows = song.effective_rows();
    let bpb = song.beats_per_bar as usize;

    if song.insts.is_empty() {
        out.push(Diag::warning(
            0,
            "the song has no instruments — add `inst NAME SOUND` lines",
        ));
    }
    if song.patterns.is_empty() {
        out.push(Diag::warning(
            0,
            "the song has no patterns — add a `pattern NAME` block",
        ));
    }
    if song.rows.is_empty() && !song.patterns.is_empty() {
        out.push(Diag::hint(
            0,
            "no `song` block: every pattern plays at once, looped. Add `song` with one `SECTION: patterns…` line per section to arrange it",
        ));
    }

    let used_patterns: BTreeSet<&str> = rows
        .iter()
        .flat_map(|r| {
            r.patterns
                .iter()
                .chain(&r.starts)
                .chain(&r.ends)
                .map(String::as_str)
        })
        .collect();
    let mut used_insts: BTreeSet<&str> = BTreeSet::new();

    for pattern in &song.patterns {
        if !used_patterns.contains(pattern.name.as_str()) {
            out.push(Diag::warning(
                pattern.line,
                format!("pattern `{}` is never played by a section", pattern.name),
            ));
        }
        // The chords this pattern most likely sounds over.
        let prog = rows
            .iter()
            .find(|r| r.patterns.contains(&pattern.name))
            .and_then(|r| r.prog.clone());
        let chords = ChordTrack::new(song, prog.as_deref());
        let longest = pattern.bars();

        for lane in &pattern.lanes {
            let Some(inst) = song.inst(&lane.inst) else {
                continue;
            };
            used_insts.insert(lane.inst.as_str());
            let Some(sound) = sounds::find(&song.insts[inst].sound) else {
                continue;
            };
            let r = resolver(song, inst, lane);
            let range = sound.role.defaults().range;
            let mono = song.insts[inst]
                .opt("mono")
                .map_or(sound.mono, |m| m >= 0.5);
            let mut off_key: BTreeSet<String> = BTreeSet::new();
            let mut low: Option<i32> = None;
            let mut high: Option<i32> = None;
            let mut pitched_on_drum = false;
            let mut chord_on_mono = false;
            let mut pitches = Vec::new();
            let mut sounding = false;
            let mut dangling_hold = false;

            for (b, bar) in lane.bars.iter().enumerate() {
                let n = bar.len();
                let odd = !USUAL_STEPS.contains(&n) && n != bpb && n != bpb * 2 && n != bpb * 4;
                if odd {
                    out.push(Diag::warning(
                        lane.line,
                        format!(
                            "`{}` bar {} of pattern `{}` has {n} steps — a bar is split evenly among its steps, so {n} is an unusual rhythm. Miscounted? Usual counts: 4, 8, 16 (or 3, 6, 12 for triplets)",
                            lane.inst,
                            b + 1,
                            pattern.name
                        ),
                    ));
                }
                for (i, step) in bar.iter().enumerate() {
                    match &step.cell {
                        Cell::Rest => sounding = false,
                        Cell::Hold => {
                            if !sounding && b == 0 && i == 0 {
                                dangling_hold = true;
                            }
                        }
                        cell => {
                            sounding = true;
                            let beat = (b * bpb) as f64 + i as f64 * bpb as f64 / n as f64;
                            r.cell(cell, chords.at(beat), &mut pitches);
                            if r.unpitched && !r.sliced && !matches!(cell, Cell::Hit) {
                                pitched_on_drum = true;
                            }
                            if mono && pitches.len() > 1 {
                                chord_on_mono = true;
                            }
                            if let Cell::Notes(ps) = cell {
                                for (p, midi) in ps.iter().zip(&pitches) {
                                    if matches!(p, Pitch::Abs(_))
                                        && !r.unpitched
                                        && !song.key.contains(*midi)
                                    {
                                        off_key.insert(midi_name(*midi));
                                    }
                                }
                            }
                            for p in &pitches {
                                low = Some(low.map_or(*p, |l| l.min(*p)));
                                high = Some(high.map_or(*p, |h| h.max(*p)));
                            }
                        }
                    }
                }
            }
            if lane.bars.len() < longest && longest % lane.bars.len() != 0 {
                out.push(Diag::warning(
                    lane.line,
                    format!(
                        "`{}` has {} bars in pattern `{}` whose longest lane has {longest}: it will loop out of step with the others",
                        lane.inst,
                        lane.bars.len(),
                        pattern.name
                    ),
                ));
            }
            if dangling_hold {
                out.push(Diag::hint(
                    lane.line,
                    format!(
                        "`{}` starts with `_` but nothing is sounding yet; use `.` for silence",
                        lane.inst
                    ),
                ));
            }
            if pitched_on_drum {
                out.push(Diag::warning(
                    lane.line,
                    format!("`{}` is a drum ({}): write `x` for a hit, `X` for an accent, `o` for a ghost note. Notes only retune it", lane.inst, sound.name),
                ));
            }
            if chord_on_mono {
                out.push(Diag::warning(
                    lane.line,
                    format!(
                        "`{}` plays one note at a time ({}), so only one note of each chord sounds. Add `mono=0` to its `inst` line, or use a pad/keys sound",
                        lane.inst, sound.name
                    ),
                ));
            }
            if !off_key.is_empty() {
                let notes: Vec<String> = off_key.into_iter().collect();
                out.push(Diag::hint(
                    lane.line,
                    format!(
                        "`{}` plays {} outside {} {} — fine if intended; scale degrees (1-7) always stay in key",
                        lane.inst,
                        notes.join(", "),
                        crate::theory::pc_name(song.key.root),
                        song.key.scale_name
                    ),
                ));
            }
            if let (Some(lo), Some(hi)) = (low, high) {
                if !r.unpitched && (lo < range.0 || hi > range.1) {
                    let advice = if lo < range.0 { "raise" } else { "lower" };
                    out.push(Diag::warning(
                        lane.line,
                        format!(
                            "`{}` ({}) spans {}–{}, outside the range where a {} sits well ({}–{}): {advice} it with `oct=` on the lane, or `'` and `,` on the notes",
                            lane.inst,
                            sound.name,
                            midi_name(lo),
                            midi_name(hi),
                            sound.role.name(),
                            midi_name(range.0),
                            midi_name(range.1)
                        ),
                    ));
                }
            }
        }
    }

    for inst in &song.insts {
        if !used_insts.contains(inst.name.as_str()) && !song.patterns.is_empty() {
            out.push(Diag::warning(
                inst.line,
                format!("instrument `{}` is never used in a pattern", inst.name),
            ));
        }
    }
    let used_progs: BTreeSet<&str> = rows.iter().filter_map(|r| r.prog.as_deref()).collect();
    for prog in &song.progs {
        if !used_progs.contains(prog.name.as_str()) {
            out.push(Diag::warning(
                prog.line,
                format!(
                    "progression `{}` is never used — add `prog={}` to a section line",
                    prog.name, prog.name
                ),
            ));
        }
    }
    for lane in song.patterns.iter().flat_map(|p| &p.lanes) {
        let high_tone = lane.bars.iter().flatten().any(|s| match &s.cell {
            Cell::Notes(ps) => ps
                .iter()
                .any(|p| matches!(p, Pitch::Tone { index, .. } if *index > 4)),
            _ => false,
        });
        if high_tone {
            out.push(Diag::warning(
                lane.line,
                format!(
                    "`{}` uses `@5` or higher: `@N` counts chord tones, so `@3` is the fifth and `@4` the seventh; past the top it starts again an octave up. For the fifth write `@3`, for an octave `@1'`",
                    lane.inst
                ),
            ));
        }
    }
    let uses_chords = |row: &crate::model::SongRow| {
        row.patterns
            .iter()
            .chain(&row.starts)
            .chain(&row.ends)
            .filter_map(|name| song.pattern(name))
            .flat_map(|p| &p.lanes)
            .flat_map(|l| l.bars.iter().flatten())
            .any(|s| match &s.cell {
                Cell::Chord(None) => true,
                Cell::Notes(ps) => ps.iter().any(|p| matches!(p, Pitch::Tone { .. })),
                _ => false,
            })
    };
    for row in &song.rows {
        let bars = pass_bars(song, row);
        match row.prog.as_deref().and_then(|p| song.prog(p)) {
            Some(prog) => {
                let n = prog.bars.len();
                if n > 0 && bars % n != 0 {
                    out.push(Diag::warning(
                        row.line,
                        format!(
                            "one pass of section `{}` is {bars} bars but progression `{}` is {n}, so the chords drift against the patterns. Make its longest pattern {n} bars or a multiple",
                            row.name, prog.name
                        ),
                    ));
                }
            }
            None if !song.progs.is_empty() && uses_chords(row) => {
                out.push(Diag::hint(
                    row.line,
                    format!("section `{}` names no progression, so `@` and `@1` play the tonic chord throughout; add `prog=NAME`", row.name),
                ));
            }
            None => {}
        }
    }
    if song.rows.len() >= 3 {
        let first = &song.rows[0];
        if song
            .rows
            .iter()
            .all(|r| r.patterns == first.patterns && r.mutes == first.mutes)
        {
            out.push(Diag::hint(0, "every section plays the same patterns: vary the arrangement — drop instruments with `-name`, or bring patterns in one at a time"));
        }
    }
    let seconds = song.seconds();
    if !song.rows.is_empty() && seconds < 30.0 {
        out.push(Diag::hint(0, format!("the song is {seconds:.0} seconds long; repeat sections with `xN` or add more to make a full track")));
    }
    out.sort_by_key(|d| (d.line, d.severity));
    out
}

fn db(x: f32) -> String {
    if x <= 1e-6 {
        "  -inf".into()
    } else {
        format!("{:6.1}", gain_to_db(x))
    }
}

fn bars(shares: &[f32; 5]) -> String {
    const LEVELS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    shares
        .iter()
        .map(|s| LEVELS[((s.sqrt() * 8.0).round() as usize).min(8)])
        .collect()
}

/// What the song resolves to: each progression spelled out, and the notes
/// each instrument actually plays. For a writer who cannot hear it.
pub fn harmony_report(song: &Song, program: &Program) -> String {
    use std::fmt::Write as _;
    let mut o = String::new();
    for prog in &song.progs {
        let bars: Vec<String> = prog
            .bars
            .iter()
            .map(|bar| {
                bar.iter()
                    .map(|sym| match crate::theory::parse_any_chord(sym, &song.key) {
                        Ok(c) => {
                            let notes: Vec<&str> = c
                                .tones
                                .iter()
                                .map(|t| crate::theory::pc_name(c.root + t))
                                .collect();
                            format!("{sym} = {}", notes.join(" "))
                        }
                        Err(_) => format!("{sym} = ?"),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .collect();
        writeln!(o, "prog {}: {}", prog.name, bars.join(" | ")).ok();
    }
    let mut ranges: Vec<Option<(f32, f32, usize)>> = vec![None; program.channels.len()];
    for e in program.rows.iter().flat_map(|r| &r.events) {
        if let Some(slot) = ranges.get_mut(usize::from(e.chan)) {
            let (lo, hi, n) = slot.unwrap_or((e.pitch, e.pitch, 0));
            *slot = Some((lo.min(e.pitch), hi.max(e.pitch), n + 1));
        }
    }
    writeln!(o, "notes played over the whole song:").ok();
    for (chan, range) in program.channels.iter().zip(&ranges) {
        match range {
            None => {
                writeln!(o, "  {:<12} never plays", chan.name).ok();
            }
            Some((_, _, n)) if chan.patch.is_unpitched() => {
                writeln!(o, "  {:<12} {n} hits", chan.name).ok();
            }
            Some((lo, hi, n)) => {
                writeln!(
                    o,
                    "  {:<12} {n} notes, {} to {}",
                    chan.name,
                    midi_name(*lo as i32),
                    midi_name(*hi as i32)
                )
                .ok();
            }
        }
    }
    o
}

/// Warnings drawn from the measurements of a render.
/// What a music teacher would say about the notes themselves: how the
/// melody moves, whether it agrees with the chords, where the parts sit.
pub fn music_notes(song: &Song, program: &Program) -> Vec<String> {
    use crate::sounds::Role;
    let mut notes = Vec::new();
    let mut flat: Vec<&str> = Vec::new();
    let rows = song.effective_rows();
    let bpb = f64::from(song.beats_per_bar);
    let role = |chan: usize| {
        song.insts
            .get(chan)
            .and_then(|i| sounds::find(&i.sound))
            .map(|s| s.role)
    };
    for (chan, inst) in song.insts.iter().enumerate() {
        let Some(role) = role(chan) else { continue };
        let name = &inst.name;
        // Every note of this instrument, section by section.
        let per_row: Vec<Vec<&crate::engine::Event>> = program
            .rows
            .iter()
            .map(|row| {
                row.events
                    .iter()
                    .filter(|e| usize::from(e.chan) == chan)
                    .collect()
            })
            .collect();
        let total: usize = per_row.iter().map(Vec::len).sum();
        if total == 0 {
            continue;
        }
        if matches!(role, Role::Lead | Role::Pluck | Role::Bell) {
            let (mut strong, mut agree) = (0, 0);
            let mut chordal = 0;
            let (mut leaps, mut recovered, mut moves, mut steps) = (0, 0, 0, 0);
            let (mut low, mut high) = (127.0f32, 0.0f32);
            let mut vels = BTreeSet::new();
            for (row, events) in rows.iter().zip(&per_row) {
                let chords = crate::compile::ChordTrack::new(song, row.prog.as_deref());
                // The top note at each moment is the tune.
                let mut line: Vec<&crate::engine::Event> = Vec::new();
                for e in events {
                    match line.last_mut() {
                        Some(last) if (last.beat - e.beat).abs() < 1e-3 => {
                            if e.pitch > last.pitch {
                                *last = e;
                            }
                        }
                        _ => line.push(e),
                    }
                }
                for e in &line {
                    low = low.min(e.pitch);
                    high = high.max(e.pitch);
                    vels.insert((e.vel * 127.0) as i32);
                    let chord = chords.at(e.beat);
                    let pc = (e.pitch as i32).rem_euclid(12);
                    let fits = chord
                        .tones
                        .iter()
                        .any(|t| (chord.root + t).rem_euclid(12) == pc);
                    chordal += usize::from(fits);
                    if (e.beat.rem_euclid(bpb) % 2.0) < 0.05 {
                        strong += 1;
                        agree += usize::from(fits);
                    }
                }
                for w in line.windows(3) {
                    let (a, b) = (
                        (w[1].pitch - w[0].pitch) as i32,
                        (w[2].pitch - w[1].pitch) as i32,
                    );
                    moves += 1;
                    if a.abs() <= 2 {
                        steps += 1;
                    }
                    if a.abs() >= 7 {
                        leaps += 1;
                        if b != 0 && b.signum() != a.signum() && b.abs() <= 4 {
                            recovered += 1;
                        }
                    }
                }
            }
            if strong >= 8 && agree * 100 < strong * 45 {
                notes.push(format!(
                    "`{name}`: only {agree} of its {strong} notes on strong beats belong to the chord under them, so the tune fights the harmony: land beats 1 and 3 on `@1`, `@2` or `@3` and keep the other notes for the way between"
                ));
            }
            // A part made of chord tones is an arpeggio: jumping is its job.
            let tune = chordal * 100 < total * 75;
            if tune && leaps >= 4 && recovered * 100 < leaps * 35 {
                notes.push(format!(
                    "`{name}`: {leaps} leaps of a fifth or more and only {recovered} followed by a step back: after a jump, move one or two scale steps the other way so the line sings"
                ));
            }
            if tune && moves >= 16 && steps * 100 < moves * 25 {
                notes.push(format!(
                    "`{name}`: {}% of its moves are by step; a melody that mostly jumps sounds like an arpeggio — join the chord tones with neighbouring scale degrees",
                    steps * 100 / moves
                ));
            }
            if total >= 16 && high - low <= 4.0 {
                notes.push(format!("`{name}` stays within {} semitones: let the tune reach a high point once, near two thirds of the way through", (high - low) as i32));
            }
            if high - low > 26.0 {
                notes.push(format!("`{name}` covers {} semitones: more than two octaves is hard to follow as one voice", (high - low) as i32));
            }
            if total >= 24 && vels.len() == 1 {
                flat.push(name);
            }
        }
        if matches!(role, Role::Pad | Role::Keys) {
            let all = per_row.iter().flatten();
            let deep = all.clone().filter(|e| e.pitch < 45.0).count();
            if deep * 100 > total * 30 {
                notes.push(format!(
                    "`{name}`: {}% of its notes are below A2, where the bass lives: raise it with `oct=` so the low end stays clear",
                    deep * 100 / total
                ));
            }
        }
        if matches!(role, Role::Snare | Role::Hat) {
            // Does any bar of this drum differ from the others?
            let mut shapes = BTreeSet::new();
            let mut bars = 0usize;
            for (row, events) in program.rows.iter().zip(&per_row) {
                if events.is_empty() {
                    continue;
                }
                let n = (row.beats / bpb).round() as usize;
                bars += n;
                for bar in 0..n {
                    let mut shape = 0u32;
                    for e in events.iter().filter(|e| (e.beat / bpb) as usize == bar) {
                        shape |= 1 << ((e.beat.rem_euclid(bpb) / bpb * 16.0).round() as u32 % 16);
                    }
                    shapes.insert(shape);
                }
            }
            if bars >= 24 && shapes.len() == 1 {
                notes.push(format!(
                    "`{name}` plays the same bar {bars} times: add a fill that comes round (`x/4` sounds on every fourth pass), a ghost note with `?40`, or an `end=` pattern before a new section"
                ));
            }
        }
    }
    if !flat.is_empty() {
        notes.push(format!(
            "every note of `{}` is equally loud: shape phrases with `vel=70>110` on a lane (a swell across its bars), `!` on the note a phrase aims at and `:60` on passing notes",
            flat.join("`, `")
        ));
    }
    // Does it come home?
    if let (Some(row), Some(last)) = (rows.last(), program.rows.last()) {
        if row.prog.is_some() && rows.len() >= 4 {
            let chords = crate::compile::ChordTrack::new(song, row.prog.as_deref());
            let end = chords.at(last.beats - 0.01);
            if end.root.rem_euclid(12) != song.key.root.rem_euclid(12) {
                notes.push(format!(
                    "the song stops on {}, away from home: give the last section a progression that ends on the tonic, or a final bar holding `@` over `i`/`I`",
                    end.symbol
                ));
            }
        }
    }
    notes
}

/// What a producer would say about the shape of the song, as opposed to
/// its mistakes: advice for one more pass, not faults.
pub fn craft_notes(song: &Song, r: &Rendered) -> Vec<String> {
    let mut notes = Vec::new();
    let rows = song.effective_rows();
    let role_of = |inst: &str| {
        song.inst(inst)
            .and_then(|i| sounds::find(&song.insts[i].sound))
            .map(|s| s.role)
    };
    // The instruments a section sounds, by name.
    let playing = |row: &crate::model::SongRow| -> BTreeSet<String> {
        row.patterns
            .iter()
            .chain(&row.starts)
            .chain(&row.ends)
            .filter_map(|name| song.patterns.iter().find(|p| p.name == *name))
            .flat_map(|p| p.lanes.iter().map(|l| l.inst.clone()))
            .filter(|inst| !row.mutes.contains(inst))
            .collect()
    };
    if song.rows.len() >= 4 {
        let sets: Vec<BTreeSet<String>> = rows.iter().map(&playing).collect();
        let has_kick = |set: &BTreeSet<String>| {
            set.iter()
                .any(|i| role_of(i) == Some(crate::sounds::Role::Kick))
        };
        if sets.iter().any(has_kick) && sets.iter().all(has_kick) {
            notes.push("the kick plays in every section: take the drums out of the intro or a break, so that their return is an event".into());
        }
        let fullest = sets.iter().map(BTreeSet::len).max().unwrap_or(0);
        if let (Some(first), Some(last)) = (sets.first(), sets.last()) {
            if first.len() >= fullest && fullest > 3 {
                notes.push("the first section already has every instrument: start with two or three and let the others arrive".into());
            }
            if last.len() >= fullest && fullest > 3 {
                notes.push("the last section is as full as the fullest: end by taking parts away, or with one held chord".into());
            }
        }
        if !song
            .rows
            .iter()
            .any(|row| row.sweeps.iter().any(crate::model::Sweep::moves))
        {
            notes.push("nothing moves over time: open a sound into the peak (`bass.cutoff=0.2>0.7:slow` on the build) or fade a pad in (`pad.level=-18>0`)".into());
        }
    }
    // A melody that never changes.
    for (i, inst) in song.insts.iter().enumerate() {
        let lead = matches!(
            sounds::find(&inst.sound).map(|s| s.role),
            Some(
                crate::sounds::Role::Lead | crate::sounds::Role::Pluck | crate::sounds::Role::Bell
            )
        );
        if !lead {
            continue;
        }
        let lines: BTreeSet<String> = song
            .rows
            .iter()
            .flat_map(|row| row.patterns.iter())
            .filter_map(|name| song.patterns.iter().find(|p| p.name == *name))
            .flat_map(|p| p.lanes.iter().filter(|l| song.inst(&l.inst) == Some(i)))
            .map(crate::write::lane_body)
            .collect();
        let sections = song
            .rows
            .iter()
            .filter(|row| playing(row).contains(&inst.name))
            .count();
        if lines.len() == 1 && sections >= 3 {
            notes.push(format!(
                "`{}` plays one identical line in all {sections} of its sections: give it a second pattern that answers or varies the first",
                inst.name
            ));
        }
    }
    if !song.rows.is_empty() && r.seconds < 75.0 {
        notes.push(format!(
            "the song is {:.0} seconds long: a full track runs two minutes or more",
            r.seconds
        ));
    }
    notes
}

pub fn mix_warnings(program: &Program, r: &Rendered) -> Vec<String> {
    let mut w = Vec::new();
    let limiter_db = gain_to_db(r.gain_reduction.1);
    if r.truncated {
        w.push(
            "the render was cut at the length limit; the numbers cover only the part rendered"
                .into(),
        );
    }
    if r.master_peak < 1e-4 {
        w.push("the mix is silent — no notes reach the output".into());
        return w;
    }
    if limiter_db < -6.0 || r.limiter_activity > 0.25 {
        let loudest = r
            .channels
            .iter()
            .max_by(|a, b| a.of_mix.total_cmp(&b.of_mix));
        let culprit = loudest.map_or(String::new(), |c| {
            format!(
                " `{}` is the loudest part at {:.0}% of the mix: try `level=-3` on it first.",
                c.name,
                c.of_mix * 100.0
            )
        });
        w.push(format!(
            "the mix is too hot: the limiter cuts up to {:.1} dB and works {:.0}% of the time, which flattens the drums.{culprit} Or add `master gain=-3`",
            -limiter_db,
            r.limiter_activity * 100.0
        ));
    }
    let rms_db = gain_to_db(r.master_rms);
    if rms_db < -26.0 {
        w.push(format!("the mix is quiet ({rms_db:.1} dB RMS): raise `master gain`, or the `level` of the main instruments"));
    }
    let s = r.master_shares;
    let lows = s[0] + s[1];
    let has_low = program
        .channels
        .iter()
        .any(|c| matches!(c.role, Role::Kick | Role::Bass));
    if lows > 0.8 {
        w.push(format!("the mix is boomy: {:.0}% of its energy is below 250 Hz. Lower the bass or kick `level`, or give the bass `locut=40`", lows * 100.0));
    } else if lows < 0.12 {
        if has_low {
            w.push(format!("the mix is thin: only {:.0}% of its energy is below 250 Hz. Raise the bass or kick `level`, or play the bass an octave lower", lows * 100.0));
        } else {
            w.push("the mix has no low end: add a kick and a bass instrument".into());
        }
    }
    let highs = s[3] + s[4];
    if highs < 0.006 {
        w.push("the mix is dull: almost nothing above 2 kHz. Add hats or a brighter sound, or raise `cutoff` on the main instruments".into());
    } else if highs > 0.45 {
        w.push(format!("the mix is harsh: {:.0}% of its energy is above 2 kHz. Lower hat and lead `level`, or lower their `cutoff`", highs * 100.0));
    }

    let loudest = r.channels.iter().map(|c| c.rms).fold(0.0f32, f32::max);
    for (c, ch) in r.channels.iter().zip(&program.channels) {
        let played = program.rows.iter().any(|row| {
            row.events.iter().any(|e| {
                program
                    .channels
                    .get(e.chan as usize)
                    .is_some_and(|x| x.name == c.name)
            })
        });
        if !played {
            continue;
        }
        if c.peak < 1e-5 {
            w.push(format!("`{}` is written but silent in the render", c.name));
            continue;
        }
        let under = gain_to_db(c.rms) - gain_to_db(loudest);
        // Short sounds carry little RMS; judge them by peak as well.
        let peak_under = gain_to_db(c.peak) - gain_to_db(r.premaster_peak);
        if under < -34.0 && peak_under < -26.0 {
            w.push(format!("`{}` is buried: {:.0} dB under the loudest instrument. Raise its `level` by 6 or so", c.name, -under));
        }
        if c.compressed > 15.0 {
            w.push(format!("the compressor on `{}` takes off up to {:.0} dB, which flattens it: raise `comp` or lower `ratio`", c.name, c.compressed));
        }
        if ch.comp.threshold < 0.0 && c.compressed < 0.05 {
            w.push(format!(
                "the compressor on `{}` never works: lower `comp`",
                c.name
            ));
        }
        if c.of_mix > 0.75 && r.channels.len() > 2 {
            w.push(format!("`{}` carries {:.0}% of the energy and masks everything else: lower its `level` by 3–6", c.name, c.of_mix * 100.0));
        }
        if matches!(ch.role, Role::Bass) && c.shares[0] + c.shares[1] < 0.35 {
            w.push(format!("bass `{}` has little low end ({:.0}% below 250 Hz): play it lower, or pick a rounder sound like bass.sub", c.name, (c.shares[0] + c.shares[1]) * 100.0));
        }
    }
    let low_heavy = |role: Role| -> Option<&str> {
        r.channels
            .iter()
            .zip(&program.channels)
            .find(|(c, ch)| ch.role == role && c.shares[0] + c.shares[1] > 0.6 && c.of_mix > 0.1)
            .map(|(c, _)| c.name.as_str())
    };
    if let (Some(kick), Some(bass)) = (low_heavy(Role::Kick), low_heavy(Role::Bass)) {
        let ducked = program
            .channels
            .iter()
            .any(|c| c.name == bass && c.duck >= 0.2);
        if !ducked {
            w.push(format!("`{kick}` and `{bass}` share the low end and `{bass}` does not duck: give it `duck=0.5` so each kick makes room for itself"));
        }
    }
    if r.sections.len() >= 3 {
        let levels: Vec<f32> = r
            .sections
            .iter()
            .filter(|s| s.rms > 1e-5)
            .map(|s| gain_to_db(s.rms))
            .collect();
        let (lo, hi) = levels
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
        if levels.len() >= 3 && hi - lo < 1.5 {
            w.push("every section is the same loudness: the track has no arc. Thin out the intro and breakdown (`-instrument`), and save the full stack for the chorus or drop".into());
        }
    }
    w
}

/// The report `doinu analyze` prints.
pub fn mix_report(program: &Program, r: &Rendered) -> String {
    let mut o = String::new();
    writeln!(
        o,
        "length {:.1}s · {} bpm · master peak {} dB · RMS {} dB · crest {:.1} dB",
        r.seconds,
        program.bpm,
        db(r.master_peak).trim(),
        db(r.master_rms).trim(),
        gain_to_db(r.master_peak) - gain_to_db(r.master_rms)
    )
    .ok();
    writeln!(
        o,
        "loudness {}",
        crate::export::loudness_text(&crate::meter::measure(&r.samples, r.rate))
    )
    .ok();
    writeln!(
        o,
        "master chain: compressor up to {:.1} dB, limiter up to {:.1} dB ({:.0}% of the time)",
        -gain_to_db(r.gain_reduction.0),
        -gain_to_db(r.gain_reduction.1),
        r.limiter_activity * 100.0
    )
    .ok();
    writeln!(
        o,
        "\nspectrum (share of energy)      {}",
        BAND_NAMES.map(|n| format!("{n:>5}")).join("")
    )
    .ok();
    let pct = |s: &[f32; 5]| s.map(|x| format!("{:4.0}%", x * 100.0)).join("");
    writeln!(
        o,
        "  {:<22} {}  {}",
        "MASTER",
        bars(&r.master_shares),
        pct(&r.master_shares)
    )
    .ok();

    writeln!(
        o,
        "\ninstruments            peak dB  RMS dB  of mix  spectrum"
    )
    .ok();
    for (c, ch) in r.channels.iter().zip(&program.channels) {
        writeln!(
            o,
            "  {:<12} {:<7} {}  {}   {:4.0}%  {}  {}",
            c.name,
            ch.role.name(),
            db(c.peak),
            db(c.rms),
            c.of_mix * 100.0,
            bars(&c.shares),
            pct(&c.shares)
        )
        .ok();
    }
    let squeezed: Vec<String> = (r.channels.iter())
        .filter(|c| c.compressed > 0.05)
        .map(|c| format!("{} {:.1} dB", c.name, c.compressed))
        .collect();
    if !squeezed.is_empty() {
        writeln!(o, "\ncompressors take off up to: {}", squeezed.join(", ")).ok();
    }
    if !r.sections.is_empty() {
        writeln!(o, "\nsections               length  RMS dB  peak dB").ok();
        let top = r
            .sections
            .iter()
            .map(|s| s.rms)
            .fold(0.0f32, f32::max)
            .max(1e-6);
        for s in &r.sections {
            let meter = "█".repeat(((s.rms / top) * 20.0).round() as usize);
            writeln!(
                o,
                "  {:<19} {:5.1}s  {}  {}  {meter}",
                s.name,
                s.seconds,
                db(s.rms),
                db(s.peak)
            )
            .ok();
        }
    }
    let warnings = mix_warnings(program, r);
    if warnings.is_empty() {
        writeln!(o, "\nno mix problems found").ok();
    } else {
        writeln!(o, "\nmix notes").ok();
        for w in warnings {
            writeln!(o, "  - {w}").ok();
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::compile;
    use crate::parse::load;
    use crate::render::render;
    use std::sync::Arc;

    fn lints(src: &str) -> Vec<String> {
        let song = load(src).unwrap_or_else(|d| panic!("{d:?}"));
        lint(&song).into_iter().map(|d| d.to_string()).collect()
    }

    fn has(lints: &[String], needle: &str) -> bool {
        lints.iter().any(|l| l.contains(needle))
    }

    #[test]
    fn miscounted_bars_are_caught() {
        let l = lints("inst k kick.808\npattern a\n  k x.x. x.x. x.x. x.x\nsong\n  s: a\n");
        assert!(has(&l, "15 steps"), "{l:?}");
        let l = lints("inst k kick.808\npattern a\n  k x.x. x.x. x.x. x.x.\nsong\n  s: a x8\n");
        assert!(!has(&l, "steps"), "{l:?}");
    }

    #[test]
    fn musical_slips_are_caught() {
        let l = lints(
            "key C\ninst b bass.sub\ninst k kick.808\ninst l lead.saw\ninst u pad.warm\npattern a\n  b C5 . F#5 .\n  k 1 . 3 .\n  l @ . . .\nsong\n  s: a\n",
        );
        assert!(has(&l, "outside the range"), "{l:?}");
        assert!(has(&l, "F#5 outside C major"), "{l:?}");
        assert!(has(&l, "is a drum"), "{l:?}");
        assert!(has(&l, "one note at a time"), "{l:?}");
        assert!(has(&l, "`u` is never used"), "{l:?}");
    }

    #[test]
    fn a_clean_song_has_no_warnings() {
        let l = lints(
            "key A minor\ninst k kick.808\ninst b bass.sub\ninst p pad.warm\nprog m i | VI | III | VII\npattern a\n  k x . x .\n  b @1 . @1 @3\n  p @\nsong\n  one: a prog=m x8\n  two: a prog=m x8 -k\n",
        );
        assert!(l.is_empty(), "{l:?}");
    }

    #[test]
    fn the_report_names_a_buried_instrument() {
        let song = load("inst k kick.808\ninst p pad.warm level=-40\npattern a\n  k x x x x\n  p @\nsong\n  s: a x2\n").unwrap();
        let program = Arc::new(compile(&song));
        let r = render(&program, 60.0);
        let text = mix_report(&program, &r);
        assert!(text.contains("`p` is buried"), "{text}");
        assert!(text.contains("MASTER"));
    }
    #[test]
    fn one_shot_patterns_count_as_used() {
        let song = crate::parse::load("inst k kick.808\ninst c crash\npattern four\n  k x x x x\npattern hit\n  c x . . .\nsong\n  a: four x2 start=hit\n  b: four x2 end=hit\n").unwrap();
        let unused: Vec<Diag> = lint(&song)
            .into_iter()
            .filter(|d| d.message.contains("never played"))
            .collect();
        assert!(unused.is_empty(), "{unused:?}");
    }
}
