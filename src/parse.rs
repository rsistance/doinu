//! The song text format. See `GUIDE.md` for the language; this file is its
//! only implementation.
//!
//! Parsing never stops at the first problem: an agent fixing a song wants
//! every mistake in one pass, each with its line and what to write instead.

use crate::model::{
    Cell, Curve, Diag, Inst, Lane, Pattern, Pitch, Prog, Severity, Song, SongRow, Step,
};
use crate::sounds::{self, CHANNEL_KNOBS};
use crate::theory::{self, Key, parse_any_chord, parse_note_name};

pub const KEYWORDS: [&str; 13] = [
    "title", "bpm", "key", "swing", "time", "reverb", "delay", "master", "inst", "prog", "pattern",
    "pat", "song",
];

/// Parse a song. The song is returned even when there are errors, as far as
/// it could be read; check the diagnostics before playing it.
pub fn parse(src: &str) -> (Song, Vec<Diag>) {
    let mut p = Parser::default();
    for (i, raw) in src.lines().enumerate() {
        p.line(i + 1, raw);
    }
    p.finish()
}

/// Parse a song and refuse it if anything is wrong.
pub fn load(src: &str) -> Result<Song, Vec<Diag>> {
    let (song, diags) = parse(src);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        Err(diags)
    } else {
        Ok(song)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Block {
    #[default]
    None,
    Pattern,
    Song,
}

#[derive(Default)]
struct Parser {
    song: Song,
    diags: Vec<Diag>,
    block: Block,
    comments: Vec<String>,
    seen_item: bool,
    /// Lanes the open pattern copied with `from` and has not replaced yet.
    inherited: Vec<String>,
}

/// Cut a trailing comment. `#` only starts one at the beginning of a line or
/// when it stands alone between spaces, because `F#3` and `#4` are notes.
fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        let before_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if !before_ok {
            continue;
        }
        if *b == b'#' && bytes.get(i + 1).is_none_or(u8::is_ascii_whitespace) {
            return &line[..i];
        }
        if *b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return &line[..i];
        }
    }
    line
}

fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Split on whitespace, keeping `[a b c]` together.
fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '[' => {
                depth += 1;
                cur.push(c);
            }
            ']' => {
                depth = (depth - 1).max(0);
                cur.push(c);
            }
            '|' if depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                out.push("|".into());
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl Parser {
    fn err(&mut self, line: usize, msg: impl Into<String>) {
        self.diags.push(Diag::error(line, msg));
    }

    fn line(&mut self, n: usize, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.starts_with('#') || trimmed.starts_with("//") {
            let text = trimmed.trim_start_matches(['#', '/']).trim().to_string();
            if self.seen_item {
                self.comments.push(text);
            } else {
                self.song.comments.push(text);
            }
            return;
        }
        let body = strip_comment(raw);
        if body.trim().is_empty() {
            if !self.seen_item && !self.song.comments.is_empty() {
                // A blank line ends the file's header comment.
                self.seen_item = true;
            }
            return;
        }
        self.seen_item = true;
        let indented = body.starts_with([' ', '\t']);
        let body = body.trim();
        if indented && self.block != Block::None {
            match self.block {
                Block::Pattern => self.lane(n, body),
                Block::Song => self.row(n, body),
                Block::None => {}
            }
            return;
        }
        self.block = Block::None;
        let (word, rest) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
        let rest = rest.trim();
        match word {
            "title" => self.song.title = rest.trim_matches('"').to_string(),
            "bpm" => match rest.parse::<f32>() {
                Ok(v) if (20.0..=400.0).contains(&v) => self.song.bpm = v,
                _ => self.err(
                    n,
                    format!("`bpm {rest}`: expected a number from 20 to 400, e.g. `bpm 120`"),
                ),
            },
            "key" => match Key::parse(rest) {
                Ok(k) => self.song.key = k,
                Err(e) => self.err(n, format!("{e}")),
            },
            "swing" => match rest.parse::<f32>() {
                // Accept a percentage as well as a fraction.
                Ok(v) if (50.0..=75.0).contains(&v) => self.song.swing = v / 100.0,
                Ok(v) if (0.5..=0.75).contains(&v) => self.song.swing = v,
                _ => self.err(
                    n,
                    format!("`swing {rest}`: expected 0.5 (straight) to 0.75, e.g. `swing 0.58`"),
                ),
            },
            "time" => match rest
                .split_once('/')
                .map(|(a, b)| (a.trim().parse::<u32>(), b.trim()))
            {
                Some((Ok(beats), "4")) if (1..=12).contains(&beats) => {
                    self.song.beats_per_bar = beats
                }
                _ => self.err(
                    n,
                    format!("`time {rest}`: expected N/4 with N from 1 to 12, e.g. `time 3/4`"),
                ),
            },
            "reverb" | "delay" | "master" => self.fx(n, word, rest),
            "inst" => self.inst(n, rest),
            "prog" => self.prog(n, rest),
            "pattern" | "pat" => self.pattern(n, rest),
            "song" => {
                if !rest.is_empty() {
                    self.err(
                        n,
                        "`song` stands alone; put each section on its own indented line below it",
                    );
                }
                self.block = Block::Song;
                self.comments.clear();
            }
            _ => {
                let hint = if indented {
                    "an indented line must follow `pattern NAME` or `song`".to_string()
                } else if self.song.inst(word).is_some() {
                    format!(
                        "`{word}` is an instrument: indent this line to make it part of the pattern above"
                    )
                } else {
                    format!("expected one of: {}", KEYWORDS.join(", "))
                };
                self.err(n, format!("unknown keyword `{word}` — {hint}"));
            }
        }
    }

    fn fx(&mut self, n: usize, word: &str, rest: &str) {
        let allowed: &[&str] = match word {
            "reverb" => &["size", "decay", "damp"],
            "delay" => &["time", "feedback"],
            _ => &["gain"],
        };
        let mut pairs = Vec::new();
        for tok in rest.split_whitespace() {
            let Some((k, v)) = tok.split_once('=') else {
                self.err(
                    n,
                    format!(
                        "`{word}`: expected `name=value`, got `{tok}` — names: {}",
                        allowed.join(", ")
                    ),
                );
                continue;
            };
            if !allowed.contains(&k) {
                self.err(
                    n,
                    format!(
                        "`{word}` has no setting `{k}` — it has: {}",
                        allowed.join(", ")
                    ),
                );
                continue;
            }
            if let Err(e) = fx_value(word, k, v) {
                self.err(n, e);
                continue;
            }
            pairs.push((k.to_string(), v.to_string()));
        }
        self.song.fx.retain(|(w, _)| w != word);
        self.song.fx.push((word.to_string(), pairs));
    }

    fn inst(&mut self, n: usize, rest: &str) {
        let toks: Vec<&str> = rest.split_whitespace().filter(|t| *t != "=").collect();
        let (Some(name), Some(sound)) = (toks.first(), toks.get(1)) else {
            self.err(n, "expected `inst NAME SOUND`, e.g. `inst bass bass.sub` — run `doinu sounds` for the list");
            return;
        };
        if !is_name(name) || KEYWORDS.contains(name) {
            self.err(n, format!("`{name}` is not a usable instrument name: use letters, digits, `_`, and no keyword"));
            return;
        }
        if self.song.inst(name).is_some() {
            self.err(n, format!("instrument `{name}` is defined twice"));
            return;
        }
        let mut opts = Vec::new();
        let mut duck_by = None;
        let found = sounds::find(sound);
        if found.is_none() && sounds::is_sample(sound) {
            let why = sounds::sample_sound(sound).err().unwrap_or_default();
            self.err(n, format!("cannot load `{sound}`: {why}. Put the WAV file beside the song or in a `samples` folder next to it"));
        } else if found.is_none() {
            let near = sounds::suggest(sound);
            self.err(
                n,
                format!(
                    "unknown sound `{sound}` — did you mean {}? (`doinu sounds` lists them all)",
                    near.join(", ")
                ),
            );
        }
        for tok in &toks[2..] {
            let Some((k, v)) = tok.split_once('=') else {
                self.err(
                    n,
                    format!("expected `knob=value` after the sound, got `{tok}`"),
                );
                continue;
            };
            if k == "duckby" {
                duck_by = Some(v.to_string());
                continue;
            }
            let Ok(value) = v.parse::<f32>() else {
                self.err(n, format!("`{tok}`: `{v}` is not a number"));
                continue;
            };
            if let Some(sound) = found {
                if let Err(e) = check_knob(sound, k, value) {
                    self.err(n, e);
                    continue;
                }
            }
            opts.push((k.to_string(), value));
        }
        self.song.insts.push(Inst {
            name: (*name).to_string(),
            sound: (*sound).to_string(),
            opts,
            duck_by,
            comments: std::mem::take(&mut self.comments),
            line: n,
        });
        if self.song.insts.len() == crate::engine::MAX_CHANNELS + 1 {
            self.err(
                n,
                format!(
                    "too many instruments: the limit is {}",
                    crate::engine::MAX_CHANNELS
                ),
            );
        }
    }

    fn prog(&mut self, n: usize, rest: &str) {
        let (name, chords) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if !is_name(name) {
            self.err(
                n,
                "expected `prog NAME chords…`, e.g. `prog verse Dm7 | G7 | Cmaj7 | Cmaj7`",
            );
            return;
        }
        if self.song.prog(name).is_some() {
            self.err(n, format!("progression `{name}` is defined twice"));
            return;
        }
        let bars: Vec<Vec<String>> = chords
            .split('|')
            .map(|bar| {
                bar.split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|bar: &Vec<String>| !bar.is_empty())
            .collect();
        if bars.is_empty() {
            self.err(n, format!("progression `{name}` has no chords"));
            return;
        }
        self.song.progs.push(Prog {
            name: name.to_string(),
            bars,
            comments: std::mem::take(&mut self.comments),
            line: n,
        });
    }

    fn pattern(&mut self, n: usize, rest: &str) {
        // `pattern b from a` starts as a copy of `a`; its lines replace lanes.
        let (rest, parent) = match rest.split_once(" from ") {
            Some((name, parent)) => (name, Some(parent.trim())),
            None => (rest, None),
        };
        self.inherited.clear();
        let name = rest.trim();
        if !is_name(name) {
            self.err(
                n,
                "expected `pattern NAME` followed by indented lines, one per instrument",
            );
            // Still open a block so its lanes do not each raise an error.
            self.song.patterns.push(Pattern {
                name: format!("_line{n}"),
                lanes: Vec::new(),
                comments: Vec::new(),
                line: n,
            });
            self.block = Block::Pattern;
            return;
        }
        if self.song.pattern(name).is_some() {
            self.err(n, format!("pattern `{name}` is defined twice"));
        }
        let mut lanes = Vec::new();
        if let Some(parent) = parent {
            match self.song.pattern(parent) {
                Some(p) => {
                    lanes.clone_from(&p.lanes);
                    self.inherited = lanes.iter().map(|l| l.inst.clone()).collect();
                }
                None => {
                    let near = nearest(parent, self.song.patterns.iter().map(|p| p.name.as_str()));
                    self.err(n, format!("`pattern {name} from {parent}`: no pattern named `{parent}` above this line{near}"));
                }
            }
        }
        self.song.patterns.push(Pattern {
            name: name.to_string(),
            lanes,
            comments: std::mem::take(&mut self.comments),
            line: n,
        });
        self.block = Block::Pattern;
    }

    fn lane(&mut self, n: usize, body: &str) {
        let (inst, rest) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
        let mut bars: Vec<Vec<Step>> = vec![Vec::new()];
        let mut opts = Vec::new();
        for tok in tokens(rest) {
            if tok == "|" {
                bars.push(Vec::new());
                continue;
            }
            if !tok.starts_with('[') {
                if let Some((k, v)) = tok.split_once('=') {
                    match lane_opts(k, v) {
                        Ok(values) => opts.extend(values),
                        Err(e) => self.err(n, e),
                    }
                    continue;
                }
                if tok.ends_with(')') && tok.contains('(') {
                    match euclid(&tok) {
                        Ok(steps) => {
                            if let Some(last) = bars.last_mut() {
                                last.extend(steps);
                            }
                        }
                        Err(e) => self.err(n, format!("`{tok}`: {e}")),
                    }
                    continue;
                }
            }
            if tok == "%" {
                if let Some(last) = bars.last_mut() {
                    last.push(Step::new(Cell::Hold));
                    // Marked for replacement below.
                    if let Some(s) = last.last_mut() {
                        s.ratchet = 0;
                    }
                }
                continue;
            }
            match parse_step(&tok) {
                Ok(steps) => {
                    if let Some(last) = bars.last_mut() {
                        last.extend(steps);
                    }
                }
                Err(e) => self.err(n, format!("`{tok}`: {e}")),
            }
        }
        bars.retain(|b| !b.is_empty());
        // `%` alone in a bar repeats the bar before it.
        for i in 0..bars.len() {
            if bars[i].iter().any(|s| s.ratchet == 0) {
                if bars[i].len() == 1 && i > 0 {
                    bars[i] = bars[i - 1].clone();
                } else {
                    self.err(n, "`%` repeats the previous bar: it must be alone in its bar and cannot be first");
                    bars[i] = vec![Step::rest()];
                }
            }
        }
        if bars.is_empty() {
            self.err(
                n,
                format!("lane `{inst}` has no steps — write notes, `x` hits, `.` rests, `_` holds"),
            );
            return;
        }
        let replaces = self.inherited.iter().position(|i| i == inst);
        let Some(pattern) = self.song.patterns.last_mut() else {
            return;
        };
        // The first line for an instrument copied by `from` replaces its lane.
        if let Some(i) = replaces {
            self.inherited.remove(i);
            pattern.lanes.retain(|l| l.inst != inst);
        }
        // The same instrument again continues its lane: long patterns can be
        // written a few bars per line.
        if let Some(lane) = pattern.lanes.iter_mut().find(|l| l.inst == inst) {
            lane.bars.extend(bars);
            for (k, v) in opts {
                match lane.opts.iter_mut().find(|(key, _)| *key == k) {
                    Some(o) => o.1 = v,
                    None => lane.opts.push((k, v)),
                }
            }
        } else {
            pattern.lanes.push(Lane {
                inst: inst.to_string(),
                bars,
                opts,
                line: n,
            });
        }
    }

    fn row(&mut self, n: usize, body: &str) {
        let (name, rest) = match body.split_once(':') {
            Some((name, rest)) if is_name(name.trim()) => (name.trim().to_string(), rest),
            Some((name, _)) => {
                self.err(n, format!("`{}` is not a usable section name", name.trim()));
                return;
            }
            None => {
                self.err(
                    n,
                    "expected `SECTION: pattern pattern …`, e.g. `verse: beat bassline chords x2`",
                );
                return;
            }
        };
        let mut row = SongRow {
            name,
            patterns: Vec::new(),
            prog: None,
            repeat: 1,
            mutes: Vec::new(),
            starts: Vec::new(),
            ends: Vec::new(),
            bpm: None,
            sweeps: Vec::new(),
            line: n,
        };
        for tok in rest.split_whitespace() {
            if tok == "." || tok == "|" {
                continue;
            }
            if let Some(p) = tok.strip_prefix("prog=") {
                row.prog = Some(p.to_string());
            } else if let Some(v) = tok.strip_prefix("bpm=") {
                match v.parse::<f32>() {
                    Ok(b) if (20.0..=400.0).contains(&b) => row.bpm = Some(b),
                    _ => self.err(
                        n,
                        format!("`{tok}`: a section's tempo is 20 to 400, e.g. `bpm=90`"),
                    ),
                }
            } else if let Some(p) = tok.strip_prefix("start=") {
                row.starts.push(p.to_string());
            } else if let Some(p) = tok.strip_prefix("end=") {
                row.ends.push(p.to_string());
            } else if let Some(times) = tok
                .strip_prefix('x')
                .or_else(|| tok.strip_prefix('*'))
                .and_then(|t| t.parse::<u32>().ok())
            {
                if (1..=64).contains(&times) {
                    row.repeat = times;
                } else {
                    self.err(n, format!("`{tok}`: repeat count must be 1 to 64"));
                }
            } else if let Some(inst) = tok.strip_prefix('-') {
                row.mutes.push(inst.to_string());
            } else if let Some((target, value)) = tok.split_once('=')
                && let Some((inst, knob)) = target.split_once('.')
            {
                match parse_motion(value) {
                    Ok((points, curve)) => row.sweeps.push(crate::model::Sweep {
                        inst: inst.to_string(),
                        knob: knob.to_string(),
                        points,
                        curve,
                    }),
                    Err(e) => self.err(n, format!("`{tok}`: {e}")),
                }
            } else if tok.contains('=') {
                self.err(n, format!("`{tok}`: a section takes patterns, `prog=NAME`, `start=PATTERN`, `end=PATTERN`, `bpm=N`, `xN`, `-instrument` and `instrument.knob=FROM>TO`"));
            } else {
                row.patterns.push(tok.to_string());
            }
        }
        if row.patterns.is_empty() {
            self.err(n, format!("section `{}` plays no patterns", row.name));
        }
        self.song.rows.push(row);
    }

    fn finish(mut self) -> (Song, Vec<Diag>) {
        let song = &self.song;
        let mut errs = Vec::new();
        for prog in &song.progs {
            for chord in prog.bars.iter().flatten() {
                if let Err(e) = parse_any_chord(chord, &song.key) {
                    errs.push(Diag::error(
                        prog.line,
                        format!("progression `{}`: {e}", prog.name),
                    ));
                }
            }
        }
        for inst in &song.insts {
            let Some(by) = &inst.duck_by else {
                continue;
            };
            if *by == inst.name || song.inst(by).is_none() {
                let near = nearest(by, song.insts.iter().map(|i| i.name.as_str()));
                errs.push(Diag::error(
                    inst.line,
                    if *by == inst.name {
                        format!("`duckby={by}`: an instrument cannot duck itself")
                    } else {
                        format!("`duckby={by}` names an instrument that does not exist{near}")
                    },
                ));
            }
        }
        for pattern in &song.patterns {
            if pattern.lanes.is_empty() {
                errs.push(Diag::error(
                    pattern.line,
                    format!("pattern `{}` is empty", pattern.name),
                ));
            }
            for lane in &pattern.lanes {
                if song.inst(&lane.inst).is_none() {
                    let names: Vec<&str> = song.insts.iter().map(|i| i.name.as_str()).collect();
                    errs.push(Diag::error(
                        lane.line,
                        format!(
                            "`{}` is not an instrument — defined: {}. Add `inst {} SOUND` above",
                            lane.inst,
                            if names.is_empty() {
                                "none".into()
                            } else {
                                names.join(", ")
                            },
                            lane.inst
                        ),
                    ));
                }
                for step in lane.bars.iter().flatten() {
                    if let Cell::Chord(Some(sym)) = &step.cell {
                        if let Err(e) = parse_any_chord(sym, &song.key) {
                            errs.push(Diag::error(lane.line, format!("`@{sym}`: {e}")));
                        }
                    }
                }
            }
        }
        for row in &song.rows {
            for name in row.patterns.iter().chain(&row.starts).chain(&row.ends) {
                if song.pattern(name).is_none() {
                    let near = nearest(name, song.patterns.iter().map(|p| p.name.as_str()));
                    errs.push(Diag::error(
                        row.line,
                        format!("section `{}`: no pattern named `{name}`{near}", row.name),
                    ));
                }
            }
            if let Some(prog) = &row.prog {
                if song.prog(prog).is_none() {
                    let near = nearest(prog, song.progs.iter().map(|p| p.name.as_str()));
                    errs.push(Diag::error(
                        row.line,
                        format!(
                            "section `{}`: no progression named `{prog}`{near}",
                            row.name
                        ),
                    ));
                }
            }
            for sweep in &row.sweeps {
                let sound = match song.inst(&sweep.inst) {
                    Some(i) => sounds::find(&song.insts[i].sound),
                    None => {
                        errs.push(Diag::error(
                            row.line,
                            format!(
                                "section `{}`: `{}.{}` names an instrument that does not exist",
                                row.name, sweep.inst, sweep.knob
                            ),
                        ));
                        continue;
                    }
                };
                // An unknown sound has its own error already.
                if let Some(Err(e)) = sound.map(|s| check_motion(s, &sweep.knob, &sweep.points)) {
                    errs.push(Diag::error(
                        row.line,
                        format!("`{}.{}={sweep}`: {e}", sweep.inst, sweep.knob),
                    ));
                }
            }
            for inst in &row.mutes {
                if song.inst(inst).is_none() {
                    errs.push(Diag::error(
                        row.line,
                        format!(
                            "section `{}`: `-{inst}` mutes an instrument that does not exist",
                            row.name
                        ),
                    ));
                }
            }
        }
        self.diags.extend(errs);
        self.diags.sort_by_key(|d| d.line);
        (self.song, self.diags)
    }
}

fn nearest<'a>(name: &str, options: impl Iterator<Item = &'a str>) -> String {
    options
        .map(|o| (theory::edit_distance(name, o), o))
        .filter(|(d, _)| *d <= 3)
        .min()
        .map_or(String::new(), |(_, o)| format!(" — did you mean `{o}`?"))
}

/// A delay time: beats as a number, or a note value like `3/16`.
pub fn parse_beats(v: &str) -> Option<f32> {
    if let Some((a, b)) = v.split_once('/') {
        let (a, b): (f32, f32) = (a.parse().ok()?, b.parse().ok()?);
        (b > 0.0).then_some(a / b * 4.0)
    } else {
        v.parse().ok()
    }
}

fn fx_value(word: &str, key: &str, v: &str) -> Result<(), String> {
    let (value, lo, hi) = match (word, key) {
        ("delay", "time") => (parse_beats(v), 0.02, 4.0),
        ("delay", "feedback") => (v.parse().ok(), 0.0, 0.9),
        ("master", "gain") => (v.parse().ok(), -24.0, 12.0),
        _ => (v.parse().ok(), 0.0, 1.0),
    };
    match value {
        Some(x) if (lo..=hi).contains(&x) => Ok(()),
        Some(_) => Err(format!("`{word} {key}={v}` is out of range {lo}..{hi}")),
        None if key == "time" => Err(format!(
            "`delay time={v}`: expected a note value like 1/8, 3/16, 1/4, or beats like 0.75"
        )),
        None => Err(format!("`{word} {key}={v}`: `{v}` is not a number")),
    }
}

fn check_knob(sound: &sounds::Sound, key: &str, value: f32) -> Result<(), String> {
    if let Some((_, lo, hi, _)) = CHANNEL_KNOBS.iter().find(|(k, ..)| *k == key) {
        return if (*lo..=*hi).contains(&value) {
            Ok(())
        } else {
            Err(format!("`{key}={value}` is out of range {lo}..{hi}"))
        };
    }
    let mut patch = sound.patch.clone();
    patch.set(key, value).map_err(|e| {
        let mixer: Vec<&str> = CHANNEL_KNOBS.iter().map(|(k, ..)| *k).collect();
        format!("{e}; and every instrument has: {}", mixer.join(", "))
    })
}

/// The ways an arpeggio can walk a chord, as written and as stored.
pub const ARPS: [&str; 5] = ["up", "down", "updown", "random", "converge"];

/// `K(N)` or `K(N,ROTATE)` after a step: that step struck K times, spread as
/// evenly as possible over N steps.
fn euclid(tok: &str) -> Result<Vec<Step>, String> {
    let help = "write HITS, STEPS and an optional rotation: `x(3,8)`, `x(5,16,2)`";
    let (body, args) = tok.split_once('(').ok_or(help)?;
    let nums: Vec<usize> = args
        .trim_end_matches(')')
        .split(',')
        .map(|a| a.trim().parse::<usize>().map_err(|_| help.to_string()))
        .collect::<Result<_, _>>()?;
    let (&k, &n) = (nums.first().ok_or(help)?, nums.get(1).ok_or(help)?);
    if nums.len() > 3 || n == 0 || n > 64 || k > n {
        return Err(format!("hits must fit in 1 to 64 steps; {help}"));
    }
    let hit = parse_one(if body.is_empty() { "x" } else { body })?;
    let rotate = nums.get(2).copied().unwrap_or(0);
    Ok((0..n)
        .map(|i| {
            let j = (i + rotate) % n;
            // Bresenham: a hit wherever the running total crosses a whole number.
            if k > 0 && (j * k) % n < k {
                hit.clone()
            } else {
                Step::rest()
            }
        })
        .collect())
}

/// A lane option as the values it stores: most are one number.
fn lane_opts(key: &str, v: &str) -> Result<Vec<(String, f32)>, String> {
    match key {
        "arp" => {
            let mode = ARPS
                .iter()
                .position(|a| *a == v)
                .ok_or_else(|| format!("`arp={v}`: an arpeggio goes {}", ARPS.join(", ")))?;
            Ok(vec![("arp".into(), mode as f32 + 1.0)])
        }
        "vel" if v.contains('>') => {
            let (a, b) = v.split_once('>').unwrap_or((v, v));
            Ok(vec![
                ("vel".into(), lane_opt("vel", a)?),
                ("vel_to".into(), lane_opt("vel", b)?),
            ])
        }
        _ => Ok(vec![(key.to_string(), lane_opt(key, v)?)]),
    }
}

fn lane_opt(key: &str, v: &str) -> Result<f32, String> {
    let (lo, hi) = match key {
        "oct" => (-1.0, 8.0),
        "gate" => (0.05, 4.0),
        "vel" => (1.0, 127.0),
        "transpose" => (-48.0, 48.0),
        "octaves" => (1.0, 4.0),
        "strum" => (0.0, 1.0),
        _ => {
            return Err(format!(
                "`{key}={v}`: a lane takes oct=, gate=, vel= (or vel=FROM>TO), transpose=, arp=, octaves= and strum="
            ));
        }
    };
    match v.parse::<f32>() {
        Ok(x) if (lo..=hi).contains(&x) => Ok(x),
        Ok(_) => Err(format!("`{key}={v}` is out of range {lo}..{hi}")),
        Err(_) => Err(format!("`{key}={v}`: `{v}` is not a number")),
    }
}

/// `300>8000`, `-6` or `0.2>0.9>0.4:smooth`: where a section's knob goes and
/// how it travels.
pub fn parse_motion(value: &str) -> Result<(Vec<f32>, Curve), String> {
    let (points, curve) = match value.split_once(':') {
        None => (value, Curve::Line),
        Some((points, name)) => {
            let curve = Curve::ALL.iter().find(|(_, n)| *n == name).ok_or_else(|| {
                format!(
                    "`:{name}` is not a curve; there are {}",
                    Curve::ALL.map(|(_, n)| n).join(", ")
                )
            })?;
            (points, curve.0)
        }
    };
    let points = points
        .split('>')
        .map(|p| {
            p.trim().parse::<f32>().ok().filter(|v| v.is_finite()).ok_or_else(|| {
                format!("`{p}` is not a number; write `FROM>TO`, more points like `0.2>0.9>0.4`, or one number")
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if points.len() > 16 {
        return Err("a motion has at most 16 points".into());
    }
    Ok((points, curve))
}

/// Whether a section may move `knob` of this sound through `points`.
pub fn check_motion(sound: &sounds::Sound, knob: &str, points: &[f32]) -> Result<(), String> {
    use crate::model::{FIXED_KNOBS, SWEEP_KNOBS};
    let own = sound.patch.knobs();
    let channel = CHANNEL_KNOBS.iter().find(|(k, ..)| *k == knob);
    let range = match channel {
        Some((_, lo, hi, _)) if SWEEP_KNOBS.contains(&knob) => Some((*lo, *hi)),
        Some(_) => None,
        None => (own.iter())
            .find(|k| k.name == knob && !FIXED_KNOBS.contains(&knob))
            .map(|k| (k.min, k.max)),
    };
    let Some((lo, hi)) = range else {
        let known = channel.is_some() || own.iter().any(|k| k.name == knob);
        let movable: Vec<&str> = SWEEP_KNOBS
            .into_iter()
            .chain(
                own.iter()
                    .map(|k| k.name)
                    .filter(|k| !FIXED_KNOBS.contains(k)),
            )
            .collect();
        return Err(format!(
            "{}; these can: {}",
            if known {
                format!("`{knob}` cannot change per section")
            } else {
                format!(
                    "`{}` has no knob `{knob}` that a section could move",
                    sound.name
                )
            },
            movable.join(", ")
        ));
    };
    match points.iter().find(|v| !(lo..=hi).contains(*v)) {
        Some(v) => Err(format!("`{v}` is not a value of `{knob}` ({lo} to {hi})")),
        None => Ok(()),
    }
}

/// One token of a lane. A run like `x..x` expands to several steps.
pub fn parse_step(tok: &str) -> Result<Vec<Step>, String> {
    let is_base = |c: char| matches!(c, 'x' | 'X' | 'o' | '.' | '_');
    let bases = tok.chars().filter(|c| is_base(*c)).count();
    let run = tok.starts_with(is_base)
        && tok.chars().all(|c| {
            is_base(c) || matches!(c, '!' | '?' | '*' | ':' | '<' | '>' | '/') || c.is_ascii_digit()
        });
    if bases > 1 && run {
        // Each hit keeps the modifiers written straight after it: `x.x?30`.
        let mut starts: Vec<usize> = tok
            .char_indices()
            .filter(|(_, c)| is_base(*c))
            .map(|(i, _)| i)
            .collect();
        starts.push(tok.len());
        return starts
            .windows(2)
            .map(|w| parse_one(&tok[w[0]..w[1]]))
            .collect();
    }
    parse_one(tok).map(|s| vec![s])
}

fn parse_one(tok: &str) -> Result<Step, String> {
    // Body, then modifiers. A stack's body ends at its bracket.
    let body_end = if tok.starts_with('[') {
        tok.find(']').map(|i| i + 1).ok_or("`[` without `]`")?
    } else {
        tok.char_indices()
            .skip(1)
            .find(|(_, c)| matches!(c, '!' | '?' | '*' | '~' | ':' | '<' | '>' | '/'))
            .map_or(tok.len(), |(i, _)| i)
    };
    let (body, mods) = tok.split_at(body_end);
    let mut step = Step::new(parse_body(body)?);
    match body {
        "X" => step.vel = Some(127),
        "o" => step.vel = Some(55),
        _ => {}
    }

    let mut rest = mods;
    while let Some(c) = rest.chars().next() {
        rest = &rest[1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (num, after) = rest.split_at(digits);
        match c {
            '!' => step.vel = Some(127),
            '~' => step.glide = true,
            '?' => {
                step.chance = if num.is_empty() {
                    50
                } else {
                    num.parse::<u8>().map_err(|_| "chance must be 1..99")?
                };
                if !(1..=100).contains(&step.chance) {
                    return Err("chance is a percentage from 1 to 99, e.g. `x?30`".into());
                }
                rest = after;
            }
            '*' => {
                step.ratchet = num
                    .parse::<u8>()
                    .ok()
                    .filter(|n| (1..=8).contains(n))
                    .ok_or("`*N` repeats the step N times, N from 2 to 8, e.g. `x*3`")?;
                rest = after;
            }
            '/' => {
                step.every = num
                    .parse::<u8>()
                    .ok()
                    .filter(|n| (2..=16).contains(n))
                    .ok_or("`/N` plays the step only on the last of every N passes of its lane, N from 2 to 16, e.g. `x/4`")?;
                rest = after;
            }
            '<' | '>' => {
                let amount = if num.is_empty() {
                    15
                } else {
                    num.parse::<i8>()
                        .ok()
                        .filter(|n| (1..=49).contains(n))
                        .ok_or("`<N` plays a step early and `>N` late, N from 1 to 49 percent of a step, e.g. `x>20`")?
                };
                step.nudge = if c == '<' { -amount } else { amount };
                rest = after;
            }
            ':' => {
                step.vel = Some(
                    num.parse::<u8>()
                        .ok()
                        .filter(|n| (1..=127).contains(n))
                        .ok_or("`:N` sets velocity, N from 1 to 127, e.g. `C4:90`")?,
                );
                rest = after;
            }
            _ => {
                return Err(format!(
                    "unexpected `{c}` — modifiers are `!` accent, `?` chance, `*N` repeat, `~` slide, `:N` velocity, `<N` early, `>N` late"
                ));
            }
        }
    }
    if matches!(step.cell, Cell::Rest | Cell::Hold) && !mods.is_empty() {
        return Err("a rest or hold takes no modifiers".into());
    }
    Ok(step)
}

fn parse_body(body: &str) -> Result<Cell, String> {
    match body {
        "." => return Ok(Cell::Rest),
        "_" => return Ok(Cell::Hold),
        "x" | "X" | "o" => return Ok(Cell::Hit),
        "@" => return Ok(Cell::Chord(None)),
        "~" | "-" => return Err("use `.` for a rest and `_` to hold the previous note".into()),
        _ => {}
    }
    if let Some(inner) = body.strip_prefix('[').and_then(|b| b.strip_suffix(']')) {
        let pitches: Result<Vec<Pitch>, String> =
            inner.split_whitespace().map(parse_pitch).collect();
        let pitches = pitches?;
        if pitches.is_empty() {
            return Err("empty `[]`".into());
        }
        if pitches.len() > 8 {
            return Err("a stack holds at most 8 notes".into());
        }
        return Ok(Cell::Notes(pitches));
    }
    if let Some(sym) = body.strip_prefix('@') {
        if !sym.starts_with(|c: char| c.is_ascii_digit()) {
            return Ok(Cell::Chord(Some(sym.to_string())));
        }
    }
    parse_pitch(body).map(|p| Cell::Notes(vec![p]))
}

fn parse_pitch(s: &str) -> Result<Pitch, String> {
    let octave_marks = |s: &str| -> Option<i32> {
        s.chars().try_fold(0, |acc, c| match c {
            '\'' => Some(acc + 1),
            ',' => Some(acc - 1),
            _ => None,
        })
    };
    let split_number = |s: &str| -> Option<(i32, i32)> {
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 2 {
            return None;
        }
        Some((s[..digits].parse().ok()?, octave_marks(&s[digits..])?))
    };

    if let Some(rest) = s.strip_prefix('@') {
        return match split_number(rest) {
            Some((index, octave)) if (1..=16).contains(&index) => Ok(Pitch::Tone { index, octave }),
            _ => Err("chord tones are `@1` (root), `@2`, `@3`… with `'` or `,` for octaves".into()),
        };
    }
    // Upper-case letter: a note name. Lower-case `b` is a flat.
    if s.starts_with(|c: char| c.is_ascii_uppercase()) {
        return parse_note_name(s).map(Pitch::Abs).ok_or_else(|| {
            format!(
                "`{s}` is not a note — write a letter, optional # or b, and an octave: C4, F#3, Bb2"
            )
        });
    }
    let accidentals = s.bytes().take_while(|b| matches!(b, b'b' | b'#')).count();
    let alter: i32 = s[..accidentals]
        .bytes()
        .map(|b| if b == b'#' { 1 } else { -1 })
        .sum();
    match split_number(&s[accidentals..]) {
        Some((degree, octave)) if (1..=15).contains(&degree) => Ok(Pitch::Degree {
            degree,
            alter,
            octave,
        }),
        _ => {
            let lower_note = s.len() >= 2
                && parse_note_name(&format!("{}{}", s[..1].to_ascii_uppercase(), &s[1..]))
                    .is_some();
            if lower_note {
                Err(format!(
                    "note names are upper-case: write `{}{}`",
                    s[..1].to_ascii_uppercase(),
                    &s[1..]
                ))
            } else {
                Err("not a step — use a note (C4), a scale degree (1..7, b3, 5'), a chord tone (@1), `@` for the chord, `x` for a hit, `.` rest, `_` hold".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEMO: &str = "\
# a test song
title Demo
bpm 100
key D minor
swing 0.56

inst kick kick.808
inst hat hat.closed level=-2
inst bass bass.sub cutoff=0.5
inst keys keys.rhodes

prog main Dm9 | Bbmaj7 | F C | i

# the beat
pattern beat
  kick  x... x... x... x..x
  hat   . x . x  . x . x*2 | %

pattern line
  bass  1, . . 1,  _ . b7,, .  @1 _ _ _  . 5~ . 3!:90 oct=2
  keys  @ | @ | [C4 E4 G4]?30 | @Dm7

song
  intro: beat x2
  main: beat line prog=main x2 -hat
";

    #[test]
    fn parses_the_demo() {
        let (song, diags) = parse(DEMO);
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(song.title, "Demo");
        assert_eq!(song.comments, vec!["a test song"]);
        assert_eq!(song.insts.len(), 4);
        assert_eq!(song.insts[1].opt("level"), Some(-2.0));
        assert_eq!(song.progs[0].bars.len(), 4);
        assert_eq!(song.progs[0].bars[2], vec!["F", "C"]);
        let beat = &song.patterns[0];
        assert_eq!(beat.comments, vec!["the beat"]);
        assert_eq!(beat.lanes[0].bars[0].len(), 16);
        assert_eq!(beat.lanes[1].bars.len(), 2);
        assert_eq!(beat.lanes[1].bars[0], beat.lanes[1].bars[1]);
        assert_eq!(beat.lanes[1].bars[0][7].ratchet, 2);
        let line = &song.patterns[1];
        let bass = &line.lanes[0].bars[0];
        assert_eq!(bass.len(), 16);
        assert_eq!(
            bass[0].cell,
            Cell::Notes(vec![Pitch::Degree {
                degree: 1,
                alter: 0,
                octave: -1
            }])
        );
        assert_eq!(
            bass[6].cell,
            Cell::Notes(vec![Pitch::Degree {
                degree: 7,
                alter: -1,
                octave: -2
            }])
        );
        assert_eq!(
            bass[8].cell,
            Cell::Notes(vec![Pitch::Tone {
                index: 1,
                octave: 0
            }])
        );
        assert!(bass[13].glide);
        assert_eq!(bass[15].vel, Some(90));
        assert_eq!(line.lanes[0].opt("oct"), Some(2.0));
        let keys = &line.lanes[1];
        assert_eq!(keys.bars.len(), 4);
        assert_eq!(keys.bars[2][0].chance, 30);
        assert_eq!(keys.bars[3][0].cell, Cell::Chord(Some("Dm7".into())));
        assert_eq!(song.rows[1].repeat, 2);
        assert_eq!(song.rows[1].mutes, vec!["hat"]);
        assert_eq!(song.rows[1].prog.as_deref(), Some("main"));
    }

    fn errors(src: &str) -> Vec<String> {
        parse(src).1.into_iter().map(|d| d.to_string()).collect()
    }

    #[test]
    fn mistakes_come_back_with_a_fix() {
        let e = errors("inst kick kick.809\n");
        assert!(
            e[0].contains("line 1") && e[0].contains("kick.909"),
            "{e:?}"
        );

        let e = errors("inst b bass.sub wat=3\n");
        assert!(e[0].contains("cutoff") && e[0].contains("level"), "{e:?}");

        let e = errors("inst b bass.sub cutoff=7\n");
        assert!(e[0].contains("out of range"), "{e:?}");

        let e = errors("inst b bass.sub\npattern p\n  b c4 . . .\n");
        assert!(e[0].contains("`C4`"), "{e:?}");

        let e = errors("inst b bass.sub\npattern p\n  bas 1 . . .\n");
        assert!(e[0].contains("not an instrument"), "{e:?}");

        let e = errors("inst b bass.sub\npattern p\n  b 1 . . .\nsong\n  a: q\n");
        assert!(e[0].contains("did you mean `p`"), "{e:?}");

        let e = errors("prog x Dm | Zz\n");
        assert!(e[0].contains("Zz"), "{e:?}");

        let e = errors("inst b bass.sub\nb 1 . . .\n");
        assert!(e[0].contains("indent"), "{e:?}");
    }

    #[test]
    fn every_error_is_reported_not_just_the_first() {
        let e = errors("bpm fast\nkey Q\ninst a nope.nope\n");
        assert_eq!(e.len(), 3, "{e:?}");
    }

    #[test]
    fn comments_do_not_eat_sharps() {
        let (song, diags) =
            parse("inst b bass.sub # the low end\npattern p\n  b F#2 #4 . . # trailing\n");
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(song.patterns[0].lanes[0].bars[0].len(), 4);
        assert_eq!(
            song.patterns[0].lanes[0].bars[0][1].cell,
            Cell::Notes(vec![Pitch::Degree {
                degree: 4,
                alter: 1,
                octave: 0
            }])
        );
    }

    #[test]
    fn a_sketch_without_a_song_block_still_has_a_row() {
        let (song, diags) = parse("inst k kick.808\npattern a\n  k x x x x\n");
        assert!(diags.is_empty());
        let rows = song.effective_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].patterns, vec!["a"]);
    }
    #[test]
    fn euclid_from_arp_and_swells() {
        let src = "bpm 100\nkey C minor\ninst kick kick.909\ninst keys keys.rhodes\nprog p i | iv\n\
                   pattern a\n  kick x(3,8)\n  keys x x x x x x x x arp=updown octaves=2 vel=50>110\n\
                   pattern b from a\n  kick x(5,8,1)\nsong\n  one: a prog=p\n  two: b prog=p\n";
        let song = load(src).unwrap_or_else(|d| panic!("{d:?}"));
        let hits = |p: usize| -> String {
            song.patterns[p]
                .lanes
                .iter()
                .find(|l| l.inst == "kick")
                .unwrap()
                .bars[0]
                .iter()
                .map(|s| if s.cell == Cell::Hit { 'x' } else { '.' })
                .collect()
        };
        assert_eq!(hits(0), "x..x..x.");
        assert_eq!(hits(1).matches('x').count(), 5);
        // The copy keeps the lane it did not replace.
        assert_eq!(song.patterns[1].lanes.len(), 2);
        let text = crate::write::write(&song);
        assert!(
            text.contains("arp=updown") && text.contains("vel=50>110"),
            "{text}"
        );
        assert_eq!(crate::write::write(&load(&text).unwrap()), text);
        let program = crate::compile::compile(&song);
        let keys: Vec<&crate::engine::Event> = program.rows[0]
            .events
            .iter()
            .filter(|e| e.chan == 1)
            .collect();
        assert_eq!(keys.len(), 16);
        assert!(
            keys[0].pitch < keys[1].pitch && keys[1].pitch < keys[2].pitch,
            "it climbs"
        );
        assert!(keys[0].vel < keys[7].vel, "it swells");
        // A fill on every fourth pass, and a strummed chord.
        let song = load("bpm 120\nkey C major\ninst k kick.909\ninst g keys.rhodes\npattern a\n  k x . . x/4\n  g @ . . . strum=0.5\nsong\n  one: a x4\n").unwrap();
        let program = crate::compile::compile(&song);
        let kicks = program.rows[0]
            .events
            .iter()
            .filter(|e| e.chan == 0)
            .count();
        assert_eq!(kicks, 5, "four downbeats and one fill");
        let chord: Vec<f64> = program.rows[0]
            .events
            .iter()
            .filter(|e| e.chan == 1 && e.beat < 1.0)
            .map(|e| e.beat)
            .collect();
        assert!(
            chord.len() >= 3 && chord.windows(2).all(|w| w[1] > w[0]),
            "{chord:?}"
        );
        assert!(crate::write::write(&song).contains("x/4"));
        assert!(load("inst k kick.909\npattern a\n  k x(9,8)\n").is_err());
        assert!(load("inst k kick.909\npattern a from nope\n  k x\n").is_err());
    }

    #[test]
    fn modifiers_may_sit_inside_a_run() {
        let steps = parse_step("x.o?30x*2X").unwrap();
        assert_eq!(steps.len(), 5);
        assert_eq!(steps[2].chance, 30);
        assert_eq!(steps[2].vel, Some(55));
        assert_eq!(steps[3].ratchet, 2);
        assert_eq!(steps[4].vel, Some(127));
        assert!(parse_step("..x!").unwrap()[2].vel == Some(127));
        assert!(parse_step(".?").is_err());
    }
}
