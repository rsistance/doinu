//! Changes to a song made from the interface. Each is a plain function on
//! the model so it can be tested without a terminal.

use crate::model::{Cell, Inst, Lane, Pattern, Pitch, Song, SongRow, Step};
use crate::sounds::{self, Sound};

/// The pattern and lane that play `track` in section `row`, if any.
pub fn clip_at(song: &Song, row: usize, track: usize) -> Option<(usize, usize)> {
    let row = song.rows.get(row)?;
    let inst = &song.insts.get(track)?.name;
    for name in &row.patterns {
        let Some(p) = song.patterns.iter().position(|p| p.name == *name) else {
            continue;
        };
        if let Some(l) = song.patterns[p].lanes.iter().position(|l| l.inst == *inst) {
            return Some((p, l));
        }
    }
    None
}

pub fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let base: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let base = if base.is_empty() || crate::parse::KEYWORDS.contains(&base.as_str()) {
        format!("{base}1")
    } else {
        base
    };
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|n| !taken(n))
        .unwrap_or(base)
}

/// Add an instrument playing `sound`. Returns its index.
pub fn add_track(song: &mut Song, sound: &Sound) -> usize {
    // `bass.acid` → `acid` reads better than `bass2` once there are two.
    // A recording is named after its file: `sample:kits/808-clap.wav` → `clap`.
    let stem: String;
    let listed = if sounds::is_sample(sound.name) {
        let file = sound.name.rsplit(['/', ':']).next().unwrap_or("");
        let word = file.split('.').next().unwrap_or("");
        let clean: String = word
            .rsplit(|c: char| !c.is_ascii_alphanumeric())
            .find(|part| part.starts_with(|c: char| c.is_ascii_alphabetic()))
            .unwrap_or("sample")
            .to_ascii_lowercase();
        stem = if crate::parse::KEYWORDS.contains(&clean.as_str()) {
            "sample".to_string()
        } else {
            clean
        };
        stem.as_str()
    } else {
        sound.name
    };
    let (family, variant) = listed.split_once('.').unwrap_or((listed, ""));
    let taken = song.insts.iter().any(|i| i.name == family);
    let base = match variant.chars().next() {
        Some(c) if taken && c.is_ascii_alphabetic() => variant.to_string(),
        // `snare.808` → `snare808`: a name cannot start with a digit.
        Some(_) if taken => format!("{family}{variant}"),
        _ => family.to_string(),
    };
    let name = unique_name(&base, |n| song.inst(n).is_some());
    song.insts.push(Inst {
        name,
        sound: sound.name.to_string(),
        opts: Vec::new(),
        duck_by: None,
        comments: Vec::new(),
        line: 0,
    });
    song.insts.len() - 1
}

/// Remove an instrument and everything that names it.
pub fn remove_track(song: &mut Song, track: usize) {
    if track >= song.insts.len() {
        return;
    }
    let name = song.insts.remove(track).name;
    for p in &mut song.patterns {
        p.lanes.retain(|l| l.inst != name);
    }
    // A pattern with no lanes left cannot be written back.
    let empty: Vec<String> = song
        .patterns
        .iter()
        .filter(|p| p.lanes.is_empty())
        .map(|p| p.name.clone())
        .collect();
    song.patterns.retain(|p| !p.lanes.is_empty());
    for i in &mut song.insts {
        if i.duck_by.as_ref() == Some(&name) {
            i.duck_by = None;
        }
    }
    for row in &mut song.rows {
        row.mutes.retain(|m| *m != name);
        row.sweeps.retain(|s| s.inst != name);
        row.patterns.retain(|p| !empty.contains(p));
        row.starts.retain(|p| !empty.contains(p));
        row.ends.retain(|p| !empty.contains(p));
    }
    song.rows.retain(|r| !r.patterns.is_empty());
}

/// Swap an instrument's sound, dropping knobs the new sound does not have.
pub fn set_sound(song: &mut Song, track: usize, sound: &Sound) {
    let Some(inst) = song.insts.get_mut(track) else {
        return;
    };
    inst.sound = sound.name.to_string();
    let knobs = sound.patch.knobs();
    inst.opts.retain(|(k, v)| {
        sounds::CHANNEL_KNOBS.iter().any(|(name, ..)| name == k) && k != "oct"
            || knobs
                .iter()
                .any(|kn| kn.name == k && (kn.min..=kn.max).contains(v))
    });
    let name = inst.name.clone();
    for row in &mut song.rows {
        row.sweeps.retain(|s| {
            s.inst != name || crate::parse::check_motion(sound, &s.knob, &s.points).is_ok()
        });
    }
}

fn empty_bar(steps: usize) -> Vec<Step> {
    vec![Step::rest(); steps]
}

/// Give `track` a lane in a pattern, as long as the pattern's longest lane.
pub fn add_lane(song: &mut Song, pattern: usize, track: usize) -> Option<usize> {
    let inst = song.insts.get(track)?.name.clone();
    let steps = (song.beats_per_bar * 4) as usize;
    let p = song.patterns.get_mut(pattern)?;
    if let Some(i) = p.lanes.iter().position(|l| l.inst == inst) {
        return Some(i);
    }
    let bars = if p.lanes.is_empty() { 1 } else { p.bars() };
    p.lanes.push(Lane {
        inst,
        bars: (0..bars).map(|_| empty_bar(steps)).collect(),
        opts: Vec::new(),
        line: 0,
    });
    Some(p.lanes.len() - 1)
}

/// A new one-bar pattern with a lane for `track`. Returns its index.
pub fn add_pattern(song: &mut Song, base: &str, track: usize) -> Option<usize> {
    song.insts.get(track)?;
    let name = unique_name(base, |n| song.pattern(n).is_some());
    song.patterns.push(Pattern {
        name,
        lanes: Vec::new(),
        comments: Vec::new(),
        line: 0,
    });
    let index = song.patterns.len() - 1;
    add_lane(song, index, track);
    Some(index)
}

/// Turn an implicit arrangement into a written one, so sections can be
/// edited.
pub fn ensure_rows(song: &mut Song) {
    if song.rows.is_empty() {
        song.rows = song.effective_rows();
        for r in &mut song.rows {
            r.name = "main".into();
        }
    }
}

/// Make a clip for `track` in section `row`: a new pattern, added to the row.
pub fn create_clip(song: &mut Song, row: usize, track: usize) -> Option<usize> {
    ensure_rows(song);
    let base = format!(
        "{}_{}",
        song.insts.get(track)?.name,
        song.rows.get(row)?.name
    );
    let p = add_pattern(song, &base, track)?;
    let name = song.patterns[p].name.clone();
    song.rows.get_mut(row)?.patterns.push(name);
    Some(p)
}

pub fn duplicate_row(song: &mut Song, row: usize) -> Option<usize> {
    ensure_rows(song);
    let mut copy: SongRow = song.rows.get(row)?.clone();
    copy.name = unique_name(&copy.name, |n| song.rows.iter().any(|r| r.name == n));
    copy.line = 0;
    song.rows.insert(row + 1, copy);
    Some(row + 1)
}

/// Silence or restore one instrument in one section.
pub fn toggle_row_mute(song: &mut Song, row: usize, track: usize) {
    ensure_rows(song);
    let Some(name) = song.insts.get(track).map(|i| i.name.clone()) else {
        return;
    };
    let Some(r) = song.rows.get_mut(row) else {
        return;
    };
    match r.mutes.iter().position(|m| *m == name) {
        Some(i) => {
            r.mutes.remove(i);
        }
        None => r.mutes.push(name),
    }
}

pub fn step_mut(
    song: &mut Song,
    pattern: usize,
    lane: usize,
    bar: usize,
    step: usize,
) -> Option<&mut Step> {
    song.patterns
        .get_mut(pattern)?
        .lanes
        .get_mut(lane)?
        .bars
        .get_mut(bar)?
        .get_mut(step)
}

/// Move a pitch one notch up or down: the next scale degree, chord tone or
/// semitone, crossing octaves at the ends.
pub fn nudge_pitch(p: Pitch, delta: i32, scale_len: i32) -> Pitch {
    match p {
        Pitch::Abs(m) => Pitch::Abs((m + delta).clamp(0, 127)),
        Pitch::Degree {
            degree,
            alter,
            octave,
        } => {
            let n = scale_len.max(1);
            let pos = octave * n + (degree - 1) + delta;
            Pitch::Degree {
                degree: pos.rem_euclid(n) + 1,
                alter,
                octave: pos.div_euclid(n).clamp(-4, 4),
            }
        }
        Pitch::Tone { index, octave } => {
            let pos = octave * 4 + (index - 1) + delta;
            Pitch::Tone {
                index: pos.rem_euclid(4) + 1,
                octave: pos.div_euclid(4).clamp(-4, 4),
            }
        }
    }
}

/// Scroll a step: change its pitch, or turn an empty step into a note.
pub fn nudge_step(step: &mut Step, delta: i32, scale_len: i32, drum: bool) {
    match &mut step.cell {
        Cell::Rest | Cell::Hold => {
            step.cell = if drum {
                Cell::Hit
            } else {
                Cell::Notes(vec![Pitch::Degree {
                    degree: 1,
                    alter: 0,
                    octave: 0,
                }])
            };
        }
        Cell::Hit if drum => {
            // Scrolling a drum hit moves it through ghost, normal, accent.
            let level = match step.vel {
                Some(v) if v < 80 => 0,
                Some(v) if v > 110 => 2,
                _ => 1,
            };
            step.vel = match (level + delta).clamp(0, 2) {
                0 => Some(55),
                2 => Some(127),
                _ => None,
            };
        }
        Cell::Hit => {
            step.cell = Cell::Notes(vec![nudge_pitch(
                Pitch::Tone {
                    index: 1,
                    octave: 0,
                },
                delta,
                scale_len,
            )])
        }
        Cell::Notes(ps) => {
            for p in ps {
                *p = nudge_pitch(*p, delta, scale_len);
            }
        }
        Cell::Chord(_) => {}
    }
}

/// Halve or double the number of steps in a bar, keeping what it plays.
pub fn resize_bar(bar: &mut Vec<Step>, double: bool, drum: bool) {
    if double {
        if bar.len() > 32 {
            return;
        }
        let filler = if drum { Cell::Rest } else { Cell::Hold };
        let mut out = Vec::with_capacity(bar.len() * 2);
        for s in bar.drain(..) {
            let follow = if matches!(s.cell, Cell::Rest) {
                Cell::Rest
            } else {
                filler.clone()
            };
            out.push(s);
            out.push(Step::new(follow));
        }
        *bar = out;
    } else if bar.len() >= 2 && bar.len() % 2 == 0 {
        let mut i = 0;
        bar.retain(|_| {
            i += 1;
            i % 2 == 1
        });
    }
}

/// Step counts the grid button walks through: straight and triplet.
pub const GRIDS: [usize; 8] = [4, 6, 8, 12, 16, 24, 32, 48];

/// Re-quantize a bar onto `n` steps: every note moves to the nearest new
/// step and keeps its length as nearly as the grid allows. Returns how many
/// notes were lost because two landed on the same step.
pub fn regrid(bar: &mut Vec<Step>, n: usize) -> usize {
    let old = bar.len();
    if old == 0 || n == 0 || old == n {
        return 0;
    }
    // Each note as (first step, steps it lasts).
    let mut notes: Vec<(usize, usize, Step)> = Vec::new();
    for (i, step) in bar.iter().enumerate() {
        match step.cell {
            Cell::Rest => {}
            Cell::Hold => {
                if let Some(last) = notes.last_mut()
                    && last.0 + last.1 == i
                {
                    last.1 += 1;
                }
            }
            _ => notes.push((i, 1, step.clone())),
        }
    }
    let mut out = vec![Step::rest(); n];
    let mut lost = 0;
    let scale = |i: usize| ((i * n) as f64 / old as f64).round() as usize;
    for (start, len, mut step) in notes {
        let at = scale(start).min(n - 1);
        if !matches!(out[at].cell, Cell::Rest) {
            lost += 1;
            continue;
        }
        // A note snapped onto the grid no longer needs its nudge.
        step.nudge = 0;
        out[at] = step;
        let end = scale(start + len).clamp(at + 1, n);
        for slot in out.iter_mut().take(end).skip(at + 1) {
            *slot = Step::new(Cell::Hold);
        }
    }
    // A later note's own start wins over an earlier note's tail.
    *bar = out;
    lost
}

/// A change made to every note of one lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneTool {
    StepUp,
    StepDown,
    OctaveUp,
    OctaveDown,
    Earlier,
    Later,
    Reverse,
    Double,
    Humanise,
    Clear,
}

impl LaneTool {
    pub const ALL: [(Self, &'static str); 10] = [
        (Self::StepUp, " ↑ Note "),
        (Self::StepDown, " ↓ Note "),
        (Self::OctaveUp, " ⇈ Octave "),
        (Self::OctaveDown, " ⇊ Octave "),
        (Self::Earlier, " ◂ Earlier "),
        (Self::Later, " Later ▸ "),
        (Self::Reverse, " ⇄ Reverse "),
        (Self::Double, " ×2 Longer "),
        (Self::Humanise, " ≈ Humanise "),
        (Self::Clear, " ✕ Clear "),
    ];

    pub fn done(self) -> &'static str {
        match self {
            Self::StepUp => "every note moved up one step of the scale",
            Self::StepDown => "every note moved down one step of the scale",
            Self::OctaveUp => "the line moved up an octave",
            Self::OctaveDown => "the line moved down an octave",
            Self::Earlier => "the line now starts one step earlier",
            Self::Later => "the line now starts one step later",
            Self::Reverse => "the line now runs backwards",
            Self::Double => "the line is twice as long: change the second half to vary it",
            Self::Humanise => "loudness now varies from note to note, strongest on the beat",
            Self::Clear => "the line is empty",
        }
    }

    pub fn tip(self) -> &'static str {
        match self {
            Self::StepUp => "Move every note of this line up one step of the scale",
            Self::StepDown => "Move every note of this line down one step of the scale",
            Self::OctaveUp => "Move this line up an octave",
            Self::OctaveDown => "Move this line down an octave",
            Self::Earlier => {
                "Slide the whole line one step earlier; what falls off the front comes round"
            }
            Self::Later => "Slide the whole line one step later",
            Self::Reverse => "Play this line backwards",
            Self::Double => "Repeat the line so it is twice as long, ready to vary",
            Self::Humanise => "Give each note its own loudness, strongest on the beat",
            Self::Clear => "Silence every step of this line",
        }
    }
}

pub fn lane_tool(lane: &mut Lane, tool: LaneTool, scale: i32) {
    let shift = |p: &mut Pitch, steps: i32, octaves: i32| match p {
        Pitch::Degree { degree, octave, .. } => {
            let at = *degree - 1 + *octave * scale + steps + octaves * scale;
            *degree = at.rem_euclid(scale) + 1;
            *octave = at.div_euclid(scale);
        }
        Pitch::Tone { index, octave } => {
            *octave += octaves;
            *index = (*index - 1 + steps).clamp(0, 6) + 1;
        }
        Pitch::Abs(m) => *m = (*m + steps + 12 * octaves).clamp(0, 127),
    };
    let mut each = |steps: i32, octaves: i32| {
        for step in lane.bars.iter_mut().flatten() {
            if let Cell::Notes(notes) = &mut step.cell {
                for p in notes {
                    shift(p, steps, octaves);
                }
            }
        }
    };
    match tool {
        LaneTool::StepUp => each(1, 0),
        LaneTool::StepDown => each(-1, 0),
        LaneTool::OctaveUp => each(0, 1),
        LaneTool::OctaveDown => each(0, -1),
        LaneTool::Earlier | LaneTool::Later | LaneTool::Reverse => {
            let sizes: Vec<usize> = lane.bars.iter().map(Vec::len).collect();
            let mut all: Vec<Step> = lane.bars.drain(..).flatten().collect();
            let one = 1.min(all.len());
            match tool {
                LaneTool::Earlier => all.rotate_left(one),
                LaneTool::Later => all.rotate_right(one),
                _ => all.reverse(),
            }
            let mut rest = all.into_iter();
            lane.bars = sizes
                .iter()
                .map(|n| rest.by_ref().take(*n).collect())
                .collect();
        }
        LaneTool::Double => {
            let copy = lane.bars.clone();
            lane.bars.extend(copy);
        }
        LaneTool::Humanise => {
            for bar in &mut lane.bars {
                let n = bar.len().max(1);
                for (i, step) in bar.iter_mut().enumerate() {
                    if matches!(step.cell, Cell::Rest | Cell::Hold) {
                        continue;
                    }
                    // Downbeats lead, off-beats follow, the rest fall between.
                    let place = i * 16 / n;
                    let weight = if place % 8 == 0 {
                        112
                    } else if place % 4 == 0 {
                        100
                    } else if place % 2 == 0 {
                        88
                    } else {
                        74
                    };
                    let wobble = (i * 37 + n * 11) % 9;
                    step.vel = Some((weight + wobble as i32 - 4).clamp(1, 127) as u8);
                }
            }
        }
        LaneTool::Clear => {
            for step in lane.bars.iter_mut().flatten() {
                *step = Step::rest();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{load, parse};
    use crate::write::write;

    #[test]
    fn regrid_keeps_notes_and_their_lengths() {
        let steps = |text: &str| -> Vec<Step> {
            text.split_whitespace()
                .flat_map(|t| crate::parse::parse_step(t).unwrap())
                .collect()
        };
        let shown = |bar: &[Step]| -> String {
            bar.iter()
                .map(crate::write::step)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut bar = steps("1 _ . 3 . . 5 _");
        assert_eq!(regrid(&mut bar, 16), 0);
        assert_eq!(shown(&bar), "1 _ _ _ . . 3 _ . . . . 5 _ _ _");
        assert_eq!(regrid(&mut bar, 8), 0);
        assert_eq!(shown(&bar), "1 _ . 3 . . 5 _");
        // Sixteenths onto a triplet grid: neighbours collide and one is lost.
        let mut busy = steps("x x x x x x x x x x x x x x x x");
        let lost = regrid(&mut busy, 12);
        assert_eq!(busy.len(), 12);
        assert!(lost > 0 && lost <= 4, "{lost}");
    }

    fn song() -> Song {
        load("inst kick kick.808\ninst bass bass.sub cutoff=0.5 level=-2\npattern a\n  kick x . x .\n  bass 1 . 5 .\npattern b\n  bass 1 1 1 1\nsong\n  one: a\n  two: a b -kick\n").unwrap()
    }

    fn reparses(song: &Song) {
        let (_, diags) = parse(&write(song));
        assert!(diags.is_empty(), "{diags:?}\n{}", write(song));
    }

    #[test]
    fn clips_are_found_by_track_and_section() {
        let s = song();
        assert_eq!(clip_at(&s, 0, 0), Some((0, 0)));
        assert_eq!(clip_at(&s, 0, 1), Some((0, 1)));
        assert_eq!(clip_at(&s, 5, 0), None);
    }

    #[test]
    fn tracks_can_be_added_swapped_and_removed() {
        let mut s = song();
        let t = add_track(&mut s, sounds::find("bass.acid").unwrap());
        assert_eq!(s.insts[t].name, "acid");
        let t2 = add_track(&mut s, sounds::find("bass.acid").unwrap());
        assert_eq!(s.insts[t2].name, "acid2");
        set_sound(&mut s, 1, sounds::find("bass.finger").unwrap());
        // `level` is a mixer knob and stays; `cutoff` 0.5 is valid for the new sound too.
        assert_eq!(s.insts[1].opt("level"), Some(-2.0));
        reparses(&s);
        remove_track(&mut s, 1);
        // Pattern `b` had only a bass lane, so it goes, and so does its place in the song.
        assert!(s.pattern("b").is_none());
        assert_eq!(s.rows[1].patterns, vec!["a"]);
        reparses(&s);
        remove_track(&mut s, 0);
        reparses(&s);
    }

    #[test]
    fn clips_can_be_created_in_empty_slots() {
        let mut s = song();
        let t = add_track(&mut s, sounds::find("hat.closed").unwrap());
        let p = create_clip(&mut s, 0, t).unwrap();
        assert_eq!(s.patterns[p].name, "hat_one");
        assert_eq!(clip_at(&s, 0, t), Some((p, 0)));
        assert_eq!(s.patterns[p].lanes[0].bars[0].len(), 16);
        reparses(&s);
    }

    #[test]
    fn scrolling_walks_the_scale_across_octaves() {
        let d = |degree, octave| Pitch::Degree {
            degree,
            alter: 0,
            octave,
        };
        assert_eq!(nudge_pitch(d(7, 0), 1, 7), d(1, 1));
        assert_eq!(nudge_pitch(d(1, 0), -1, 7), d(7, -1));
        assert_eq!(nudge_pitch(d(5, 0), 1, 5), d(1, 1));
        assert_eq!(
            nudge_pitch(
                Pitch::Tone {
                    index: 4,
                    octave: 0
                },
                1,
                7
            ),
            Pitch::Tone {
                index: 1,
                octave: 1
            }
        );
        let mut step = Step::rest();
        nudge_step(&mut step, 1, 7, false);
        assert_eq!(step.cell, Cell::Notes(vec![d(1, 0)]));
        let mut hit = Step::new(Cell::Hit);
        nudge_step(&mut hit, 1, 7, true);
        assert_eq!(hit.vel, Some(127));
    }

    #[test]
    fn resizing_a_bar_keeps_its_rhythm() {
        let mut s = song();
        let bar = &mut s.patterns[0].lanes[0].bars[0];
        resize_bar(bar, true, true);
        assert_eq!(
            crate::write::lane_body(&s.patterns[0].lanes[0]),
            "x... x..."
        );
        let bar = &mut s.patterns[0].lanes[0].bars[0];
        resize_bar(bar, false, true);
        assert_eq!(crate::write::lane_body(&s.patterns[0].lanes[0]), "x . x .");
    }

    #[test]
    fn sections_can_be_duplicated_and_muted() {
        let mut s = song();
        let r = duplicate_row(&mut s, 0).unwrap();
        assert_eq!(s.rows[r].name, "one2");
        toggle_row_mute(&mut s, r, 0);
        assert_eq!(s.rows[r].mutes, vec!["kick"]);
        toggle_row_mute(&mut s, r, 0);
        assert!(s.rows[r].mutes.is_empty());
        reparses(&s);
    }
}
