//! Write a song back out as text. Parsing the result gives the same song.

use std::fmt::Write as _;

use crate::model::{Cell, Lane, Pitch, Song, Step};
use crate::theory::{midi_name, pc_name};

pub fn number(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

fn marks(octave: i32) -> String {
    if octave >= 0 {
        "'".repeat(octave as usize)
    } else {
        ",".repeat((-octave) as usize)
    }
}

pub fn pitch(p: Pitch) -> String {
    match p {
        Pitch::Abs(m) => midi_name(m),
        Pitch::Degree {
            degree,
            alter,
            octave,
        } => {
            let acc = if alter >= 0 {
                "#".repeat(alter as usize)
            } else {
                "b".repeat((-alter) as usize)
            };
            format!("{acc}{degree}{}", marks(octave))
        }
        Pitch::Tone { index, octave } => format!("@{index}{}", marks(octave)),
    }
}

pub fn step(s: &Step) -> String {
    let mut out = match &s.cell {
        Cell::Rest => return ".".into(),
        Cell::Hold => return "_".into(),
        Cell::Hit => match s.vel {
            Some(127) => "X".to_string(),
            Some(55) => "o".to_string(),
            _ => "x".to_string(),
        },
        Cell::Notes(ps) if ps.len() == 1 => pitch(ps[0]),
        Cell::Notes(ps) => format!(
            "[{}]",
            ps.iter().map(|p| pitch(*p)).collect::<Vec<_>>().join(" ")
        ),
        Cell::Chord(None) => "@".to_string(),
        Cell::Chord(Some(sym)) => format!("@{sym}"),
    };
    let hit_shorthand = matches!(s.cell, Cell::Hit) && matches!(s.vel, Some(127 | 55));
    match s.vel {
        Some(_) if hit_shorthand => {}
        Some(127) => out.push('!'),
        Some(v) => {
            write!(out, ":{v}").ok();
        }
        None => {}
    }
    if s.glide {
        out.push('~');
    }
    if s.ratchet > 1 {
        write!(out, "*{}", s.ratchet).ok();
    }
    if s.chance < 100 {
        write!(out, "?{}", s.chance).ok();
    }
    if s.every > 1 {
        write!(out, "/{}", s.every).ok();
    }
    match s.nudge {
        0 => {}
        n if n < 0 => {
            write!(out, "<{}", -i16::from(n)).ok();
        }
        n => {
            write!(out, ">{n}").ok();
        }
    }
    out
}

fn plain_hit(s: &Step) -> bool {
    matches!(s.cell, Cell::Rest | Cell::Hit)
        && !s.glide
        && s.ratchet == 1
        && s.chance == 100
        && s.nudge == 0
        && s.every < 2
        && matches!(s.vel, None | Some(127 | 55))
}

fn bar(steps: &[Step]) -> String {
    let n = steps.len();
    let grouped = n > 4 && n % 4 == 0;
    // A drum bar reads best as `x... x..x`.
    if grouped && steps.iter().all(plain_hit) {
        return steps
            .chunks(4)
            .map(|c| c.iter().map(step).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ");
    }
    let toks: Vec<String> = steps.iter().map(step).collect();
    if grouped {
        toks.chunks(n / 4)
            .map(|c| c.join(" "))
            .collect::<Vec<_>>()
            .join("  ")
    } else {
        toks.join(" ")
    }
}

pub fn lane_body(lane: &Lane) -> String {
    let mut out = lane
        .bars
        .iter()
        .map(|b| bar(b))
        .collect::<Vec<_>>()
        .join(" | ");
    for (k, v) in &lane.opts {
        match k.as_str() {
            "vel_to" => {}
            "strum" => {
                write!(out, " strum={}", number(*v)).ok();
            }
            "arp" => {
                let mode = crate::parse::ARPS
                    .get((*v as usize).saturating_sub(1))
                    .unwrap_or(&"up");
                write!(out, " arp={mode}").ok();
            }
            "vel" => match lane.opt("vel_to") {
                Some(to) => write!(out, " vel={}>{}", number(*v), number(to)).ok(),
                None => write!(out, " vel={}", number(*v)).ok(),
            }
            .unwrap_or(()),
            _ => {
                write!(out, " {k}={}", number(*v)).ok();
            }
        }
    }
    out
}

pub fn write(song: &Song) -> String {
    let mut o = String::new();
    for c in &song.comments {
        writeln!(o, "# {c}").ok();
    }
    if !song.comments.is_empty() {
        o.push('\n');
    }
    if !song.title.is_empty() {
        writeln!(o, "title {}", song.title).ok();
    }
    writeln!(o, "bpm {}", number(song.bpm)).ok();
    writeln!(o, "key {} {}", pc_name(song.key.root), song.key.scale_name).ok();
    if (song.swing - 0.5).abs() > 1e-4 {
        writeln!(o, "swing {}", number(song.swing)).ok();
    }
    if song.beats_per_bar != 4 {
        writeln!(o, "time {}/4", song.beats_per_bar).ok();
    }
    for (word, pairs) in &song.fx {
        if pairs.is_empty() {
            continue;
        }
        let body: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
        writeln!(o, "{word} {}", body.join(" ")).ok();
    }

    if !song.insts.is_empty() {
        o.push('\n');
    }
    let name_w = song.insts.iter().map(|i| i.name.len()).max().unwrap_or(0);
    let sound_w = song.insts.iter().map(|i| i.sound.len()).max().unwrap_or(0);
    for i in &song.insts {
        for c in &i.comments {
            writeln!(o, "# {c}").ok();
        }
        let mut line = format!("inst {:name_w$} {:sound_w$}", i.name, i.sound);
        for (k, v) in &i.opts {
            write!(line, " {k}={}", number(*v)).ok();
        }
        if let Some(by) = &i.duck_by {
            write!(line, " duckby={by}").ok();
        }
        writeln!(o, "{}", line.trim_end()).ok();
    }

    if !song.progs.is_empty() {
        o.push('\n');
    }
    let prog_w = song.progs.iter().map(|p| p.name.len()).max().unwrap_or(0);
    for p in &song.progs {
        for c in &p.comments {
            writeln!(o, "# {c}").ok();
        }
        let bars: Vec<String> = p.bars.iter().map(|b| b.join(" ")).collect();
        writeln!(o, "prog {:prog_w$} {}", p.name, bars.join(" | ")).ok();
    }

    for p in &song.patterns {
        o.push('\n');
        for c in &p.comments {
            writeln!(o, "# {c}").ok();
        }
        writeln!(o, "pattern {}", p.name).ok();
        let w = p.lanes.iter().map(|l| l.inst.len()).max().unwrap_or(0);
        for lane in &p.lanes {
            writeln!(o, "  {:w$}  {}", lane.inst, lane_body(lane)).ok();
        }
    }

    if !song.rows.is_empty() {
        o.push_str("\nsong\n");
        let w = song.rows.iter().map(|r| r.name.len()).max().unwrap_or(0) + 1;
        for r in &song.rows {
            let mut line = format!("  {:w$} {}", format!("{}:", r.name), r.patterns.join(" "));
            if let Some(p) = &r.prog {
                write!(line, " prog={p}").ok();
            }
            if r.repeat > 1 {
                write!(line, " x{}", r.repeat).ok();
            }
            if let Some(b) = r.bpm {
                write!(line, " bpm={}", number(b)).ok();
            }
            for p in &r.starts {
                write!(line, " start={p}").ok();
            }
            for p in &r.ends {
                write!(line, " end={p}").ok();
            }
            for m in &r.mutes {
                write!(line, " -{m}").ok();
            }
            for s in &r.sweeps {
                write!(line, " {}.{}={s}", s.inst, s.knob).ok();
            }
            writeln!(o, "{line}").ok();
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    fn unlined(mut s: Song) -> Song {
        s.insts.iter_mut().for_each(|i| i.line = 0);
        s.progs.iter_mut().for_each(|p| p.line = 0);
        s.rows.iter_mut().for_each(|r| r.line = 0);
        for p in &mut s.patterns {
            p.line = 0;
            p.lanes.iter_mut().for_each(|l| l.line = 0);
        }
        s
    }

    #[test]
    fn writing_then_parsing_gives_the_same_song() {
        let src = "\
# header
title Round Trip
bpm 97.5
key F# dorian
swing 0.6
time 3/4
reverb size=0.7 decay=0.5
delay time=3/16 feedback=0.4

# the kick
inst kick kick.808 level=-1.5
inst bass bass.acid cutoff=0.4 res=0.6
inst keys keys.rhodes

prog a F#m7 | B7 | i VI | bVII

# drums
pattern beat
  kick X... x.o. x... x..x | x x x
  bass 1, _ b3'~ .  #4:90 . [1 3 5]?40 x*3  @1 @2, . .  . . . 5! oct=2 gate=0.8
  keys @ | @F#m7 | [C4 Eb4 G4] _ . | %

song
  one: beat prog=a x2 -kick
  two: beat
";
        let (first, diags) = parse(src);
        assert!(diags.is_empty(), "{diags:?}");
        let text = write(&first);
        let (second, diags) = parse(&text);
        assert!(diags.is_empty(), "{diags:?}\n{text}");
        assert_eq!(unlined(first), unlined(second.clone()), "\n{text}");
        // And it is stable: writing again changes nothing.
        assert_eq!(write(&second), text);
    }

    #[test]
    fn motions_survive_being_written() {
        let src = "inst b bass.acid\npattern a\n  b 1\nsong\n  s: a b.cutoff=0.2>0.9>0.4:smooth b.res=0.5 b.level=-12>0:slow\n";
        let (song, diags) = parse(src);
        assert!(diags.is_empty(), "{diags:?}");
        let (again, _) = parse(&write(&song));
        assert_eq!(again.rows[0].sweeps, song.rows[0].sweeps);
        for (bad, why) in [
            ("b.cutoff=0.2>4", "is not a value"),
            ("b.cutoff=0.2>0.4:wavy", "not a curve"),
            ("b.shine=1", "has no knob"),
            ("b.oct=2", "cannot change"),
            ("nope.level=0", "does not exist"),
        ] {
            let (_, d) = parse(&format!(
                "inst b bass.acid\npattern a\n  b 1\nsong\n  s: a {bad}\n"
            ));
            assert!(d.iter().any(|d| d.message.contains(why)), "{bad}: {d:?}");
        }
    }
}
