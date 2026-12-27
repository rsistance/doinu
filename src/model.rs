//! The song as written: instruments, chord progressions, patterns and the
//! arrangement. This is what the text format parses to, what the editor
//! changes, and what gets written back — so it keeps the author's spelling
//! (`3'` stays a scale degree, `Eb4` stays a note name).

use crate::theory::Key;

/// A problem found in a song, tied to a line of its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    pub severity: Severity,
    /// 1-based; 0 when the problem is not about one line.
    pub line: usize,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Hint,
}

impl Diag {
    pub fn error(line: usize, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            line,
            message: message.into(),
        }
    }

    pub fn warning(line: usize, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            line,
            message: message.into(),
        }
    }

    pub fn hint(line: usize, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Hint,
            line,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Diag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tag = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Hint => "hint",
        };
        if self.line > 0 {
            write!(f, "{tag}: line {}: {}", self.line, self.message)
        } else {
            write!(f, "{tag}: {}", self.message)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    pub title: String,
    pub bpm: f32,
    pub key: Key,
    /// Where the off-beat sixteenth falls within its eighth: 0.5 is
    /// straight, 0.66 is a triplet shuffle.
    pub swing: f32,
    pub beats_per_bar: u32,
    /// `reverb`, `delay` and `master` settings as written.
    pub fx: Vec<(String, Vec<(String, String)>)>,
    pub insts: Vec<Inst>,
    pub progs: Vec<Prog>,
    pub patterns: Vec<Pattern>,
    pub rows: Vec<SongRow>,
    /// Comment lines at the top of the file.
    pub comments: Vec<String>,
}

impl Default for Song {
    fn default() -> Self {
        Self {
            title: String::new(),
            bpm: 120.0,
            key: Key::default(),
            swing: 0.5,
            beats_per_bar: 4,
            fx: Vec::new(),
            insts: Vec::new(),
            progs: Vec::new(),
            patterns: Vec::new(),
            rows: Vec::new(),
            comments: Vec::new(),
        }
    }
}

impl Song {
    pub fn inst(&self, name: &str) -> Option<usize> {
        self.insts.iter().position(|i| i.name == name)
    }

    pub fn pattern(&self, name: &str) -> Option<&Pattern> {
        self.patterns.iter().find(|p| p.name == name)
    }

    pub fn prog(&self, name: &str) -> Option<&Prog> {
        self.progs.iter().find(|p| p.name == name)
    }

    /// Length of the arrangement, with each section at its own tempo.
    pub fn seconds(&self) -> f64 {
        self.effective_rows()
            .iter()
            .map(|r| {
                let bars = crate::compile::row_bars(self, r) as f64;
                bars * f64::from(self.beats_per_bar) * 60.0
                    / f64::from(r.bpm.unwrap_or(self.bpm).max(1.0))
            })
            .sum()
    }

    /// The arrangement, or one row playing every pattern when the song has
    /// no `song` block yet — so a sketch of two patterns already plays.
    pub fn effective_rows(&self) -> Vec<SongRow> {
        if !self.rows.is_empty() {
            return self.rows.clone();
        }
        if self.patterns.is_empty() {
            return Vec::new();
        }
        vec![SongRow {
            name: "all".into(),
            patterns: self.patterns.iter().map(|p| p.name.clone()).collect(),
            prog: self.progs.first().map(|p| p.name.clone()),
            repeat: 1,
            mutes: Vec::new(),
            starts: Vec::new(),
            ends: Vec::new(),
            bpm: None,
            sweeps: Vec::new(),
            line: 0,
        }]
    }

    pub fn set_inst_opt(&mut self, inst: usize, key: &str, value: f32) {
        let Some(i) = self.insts.get_mut(inst) else {
            return;
        };
        match i.opts.iter_mut().find(|(k, _)| k == key) {
            Some(o) => o.1 = value,
            None => i.opts.push((key.to_string(), value)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Inst {
    pub name: String,
    /// A name from the sound library.
    pub sound: String,
    pub opts: Vec<(String, f32)>,
    /// The instrument whose notes duck this one; any kick when `None`.
    pub duck_by: Option<String>,
    pub comments: Vec<String>,
    pub line: usize,
}

impl Inst {
    pub fn opt(&self, key: &str) -> Option<f32> {
        self.opts.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prog {
    pub name: String,
    /// Chord symbols per bar; a bar is split evenly among its chords.
    pub bars: Vec<Vec<String>>,
    pub comments: Vec<String>,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    pub name: String,
    pub lanes: Vec<Lane>,
    pub comments: Vec<String>,
    pub line: usize,
}

impl Pattern {
    pub fn bars(&self) -> usize {
        self.lanes
            .iter()
            .map(|l| l.bars.len())
            .max()
            .unwrap_or(0)
            .max(1)
    }
}

/// One instrument's line in a pattern.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    pub inst: String,
    /// Each bar is divided evenly among its steps.
    pub bars: Vec<Vec<Step>>,
    pub opts: Vec<(String, f32)>,
    pub line: usize,
}

impl Lane {
    pub fn opt(&self, key: &str) -> Option<f32> {
        self.opts.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub cell: Cell,
    /// 1..=127; `None` is the lane's default.
    pub vel: Option<u8>,
    /// Percent chance of playing.
    pub chance: u8,
    /// How many times the step is struck within its length.
    pub ratchet: u8,
    /// Slide into this note from the previous one.
    pub glide: bool,
    /// Played early (negative) or late, in percent of a step.
    pub nudge: i8,
    /// Plays only on the last of every N passes of its lane; 0 or 1 is always.
    pub every: u8,
}

impl Step {
    pub fn new(cell: Cell) -> Self {
        Self {
            cell,
            vel: None,
            chance: 100,
            ratchet: 1,
            glide: false,
            nudge: 0,
            every: 0,
        }
    }

    pub fn rest() -> Self {
        Self::new(Cell::Rest)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    /// `.` — silence.
    Rest,
    /// `_` — the previous note keeps sounding.
    Hold,
    /// `x` — the instrument's default note: the drum, or the chord root.
    Hit,
    /// One note or a `[stack]`.
    Notes(Vec<Pitch>),
    /// `@` — the current chord of the progression, voiced; `@Dm7` names one.
    Chord(Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pitch {
    /// MIDI note number, written `C4`.
    Abs(i32),
    /// Scale degree of the song's key, written `1`, `b3`, `5'`, `7,`.
    Degree {
        degree: i32,
        alter: i32,
        octave: i32,
    },
    /// Tone of the current chord, written `@1`, `@3'`.
    Tone { index: i32, octave: i32 },
}

/// How a moving knob gets from one point to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Curve {
    #[default]
    Line,
    /// Starts gently, arrives in a hurry.
    Slow,
    /// Leaves at once, settles in.
    Fast,
    /// Gentle at both ends.
    Smooth,
    /// Stays on each point, then jumps.
    Step,
}

impl Curve {
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::Line, "line"),
        (Self::Slow, "slow"),
        (Self::Fast, "fast"),
        (Self::Smooth, "smooth"),
        (Self::Step, "step"),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(c, _)| *c == self)
            .map_or("line", |(_, n)| n)
    }

    /// Where between two points a knob is, `t` of the way in time.
    pub fn shape(self, t: f32) -> f32 {
        match self {
            Self::Line => t,
            Self::Slow => t * t,
            Self::Fast => t * (2.0 - t),
            Self::Smooth => t * t * (3.0 - 2.0 * t),
            Self::Step => 0.0,
        }
    }
}

/// A knob held at a value for one section, or moved across it.
#[derive(Clone, Debug, PartialEq)]
pub struct Sweep {
    pub inst: String,
    pub knob: String,
    /// Values spread evenly over the section; a single one is held.
    pub points: Vec<f32>,
    pub curve: Curve,
}

impl Sweep {
    pub fn moves(&self) -> bool {
        self.points
            .windows(2)
            .any(|w| (w[0] - w[1]).abs() > f32::EPSILON)
    }
}

impl std::fmt::Display for Sweep {
    /// The value as a song file has it: `0.2>0.9:slow`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, v) in self.points.iter().enumerate() {
            let arrow = if i > 0 { ">" } else { "" };
            write!(f, "{arrow}{}", crate::write::number(*v))?;
        }
        if self.curve != Curve::Line {
            write!(f, ":{}", self.curve.name())?;
        }
        Ok(())
    }
}

/// The mixer knobs a section may hold or move.
pub const SWEEP_KNOBS: [&str; 15] = [
    "level", "hicut", "locut", "reverb", "delay", "pan", "duck", "crush", "chorus", "eqlow",
    "eqmid", "eqfreq", "eqhigh", "comp", "amp",
];

/// Knobs of a recording that decide how it is cut up: those cannot move.
pub const FIXED_KNOBS: [&str; 6] = ["slices", "hits", "bars", "root", "reverse", "loop"];

#[derive(Clone, Debug, PartialEq)]
pub struct SongRow {
    pub name: String,
    pub patterns: Vec<String>,
    pub prog: Option<String>,
    pub repeat: u32,
    /// Instruments silenced in this row.
    pub mutes: Vec<String>,
    /// Patterns played once, from the section's first bar.
    pub starts: Vec<String>,
    /// Patterns played once, ending with the section's last bar.
    pub ends: Vec<String>,
    /// This section's own tempo, when it differs from the song's.
    pub bpm: Option<f32>,
    pub sweeps: Vec<Sweep>,
    pub line: usize,
}
