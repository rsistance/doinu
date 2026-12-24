//! The tracker: a session grid of sections and clips, a step editor, a sound
//! browser, a mixer and a device panel. Everything on screen is a click
//! target; the keyboard does the same things faster.

mod draw;
pub mod edit;
mod viz;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;

use crate::ai;
use crate::analyze::lint;
use crate::audio::{Audio, Cmd};
use crate::compile::{build_channel, compile, resolver};
use crate::devices::Prefs;
use crate::engine::{PlayMode, Program};
use crate::live::{Keyboards, LiveNote, Played};
use crate::model::{Cell, Diag, Pitch, Severity, Song, Step};
use crate::parse::parse;
use crate::sounds::{self, CHANNEL_KNOBS, Role};
use crate::theory::{SCALES, scale_by_name};
use crate::write::write;

const STARTER: &str = "\
# A new song. Click a sound on the left to hear it, `+ track` to add it,
# then click steps in the pattern editor. Space plays.
title Untitled
bpm 110
key A minor

inst kick  kick.909
inst snare clap.808
inst hat   hat.closed
inst bass  bass.sub
inst keys  keys.rhodes

prog main  i | VI | III | VII

pattern beat
  kick   x... x... x... x...
  snare  .... x... .... x...
  hat    ..x. ..x. ..x. ..x.

pattern bassline
  bass   @1 . . @1  . . @1 .  @1 . . .  . . @3 .

pattern chords
  keys   @ _ _ .  . . @ _  _ _ . .  . . . .

song
  intro: beat chords prog=main -snare -hat
  main:  beat bassline chords prog=main x2
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Notes,
    Mixer,
    Instrument,
    /// Equaliser, compressor and ducking of one instrument.
    Strip,
    /// Sixteen pads to play the instruments by hand.
    Pads,
}

/// A row of the piano roll: what a click there writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RollPitch {
    Degree { degree: i32, octave: i32 },
    Tone(i32),
    Chord,
}

/// A named button that acts on the current selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    LoopSection,
    RenameSection,
    DuplicateSection,
    RemoveSection,
    MuteHere,
    RenameTrack,
    RemoveTrack,
    CreateClip,
    Hold,
    Rest,
    Chord,
    /// Change every note of the lane under the cursor at once.
    Lane(edit::LaneTool),
}

/// Fields of the step under the cursor that can be scrolled or clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepField {
    Velocity,
    Chance,
    Ratchet,
    Glide,
    /// Early or late against the grid.
    Nudge,
}

/// Something on screen that reacts to the mouse.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    Play,
    Stop,
    Loop,
    Bpm,
    KeyRoot,
    Scale,
    Swing,
    Save,
    Undo,
    Tab(View),
    /// An arrow beside a value: the target it steps, and which way.
    Nudge(Box<Target>, i32),
    Act(Act),
    Roll {
        pitch: RollPitch,
        bar: usize,
        step: usize,
    },
    Detail,
    Browser,
    BrowserToggle,
    BrowserRole(Role),
    /// A folder of samples in the sound list, by its place in `folders`.
    Folder(usize),
    Sound(usize),
    AddTrack,
    SwapSound,
    Search,
    Center,
    Track(usize),
    Mute(usize),
    Solo(usize),
    Clip {
        row: usize,
        track: usize,
    },
    Scene(usize),
    SceneRepeat(usize),
    AddScene,
    PatternTab(usize),
    AddPattern,
    LaneName(usize),
    AddLane,
    AddBar,
    DropBar,
    Step {
        lane: usize,
        bar: usize,
        step: usize,
    },
    Field(StepField),
    Fader(usize),
    Knob {
        name: &'static str,
        min: f32,
        max: f32,
    },
    /// A knob's value: opens the box that moves it across the section.
    Motion(&'static str),
    /// Which instrument ducks the selected one.
    DuckBy,
    MasterGain,
    /// Open the box that asks Claude for a song.
    Ask,
    AskMode(bool),
    AskExample(usize),
    AskSend,
    Export,
    /// Steps per bar of the lane under the cursor.
    Grid,
    SectionBpm,
    /// Halve (false) or double (true) the tempo.
    BpmScale(bool),
    Pad(usize),
    PadRecord,
    /// A key of the on-screen piano, by MIDI note.
    Key(i32),
    /// Show the songs that can be opened.
    Open,
    /// Open entry N of that list.
    OpenFile(usize),
    /// Show the sound card and MIDI choices.
    Devices,
    /// Entry N of the sound cards; 0 is the system's default.
    Output(usize),
    Buffer(Option<u32>),
    /// 0 is none, 1 is all, then one by one.
    Keyboard(usize),
    /// Turn the full-screen visuals on, or step to the next picture.
    Viz,
    Diags,
    Help,
    /// Does what a key does, so every key has something to click. `edit`
    /// first puts the cursor in the notes, where the key belongs.
    Press {
        code: KeyCode,
        ctrl: bool,
        edit: bool,
    },
    /// Fill the open text box with this.
    PromptText(String),
    /// A knob's name: puts it back to the sound's own value.
    KnobName(&'static str),
    LevelReset(usize),
    Title,
    ClearSearch,
    /// The heading over the owner's recordings: folds them away.
    Samples,
    /// The sound list's scroll bar; holds how far it goes.
    BrowserScroll(usize),
    /// A problem in the song, by the line it is on.
    Problem(usize),
    VizScene(usize),
    /// The inside of a box, where a click does nothing.
    Inert,
    /// What lies outside a box: a click puts it away.
    Overlay,
}

/// The target for a plain key.
pub(crate) const fn press(code: KeyCode) -> Target {
    Target::Press {
        code,
        ctrl: false,
        edit: false,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Hit {
    pub rect: Rect,
    pub target: Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overlay {
    None,
    Welcome,
    Help,
    Diags,
    /// The list of songs to open.
    Open,
    /// Sound card, buffer size and MIDI keyboard.
    Devices,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PromptKind {
    Search,
    RenamePattern(usize),
    RenameScene(usize),
    RenameTrack(usize),
    Title,
    Ask,
    /// Move this knob of the selected instrument across the selected section.
    Motion(&'static str),
}

#[derive(Clone, Debug)]
pub(crate) struct Prompt {
    pub kind: PromptKind,
    pub label: String,
    pub text: String,
}

impl Prompt {
    /// How much may be typed: a sentence for Claude, a word for a name.
    pub fn limit(&self) -> usize {
        match self.kind {
            PromptKind::Ask => 400,
            PromptKind::Motion(_) => 120,
            _ => 40,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Cursor {
    pub lane: usize,
    pub bar: usize,
    pub step: usize,
}

/// A step that recording wrote, and the beat it was played on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Written {
    pattern: usize,
    lane: usize,
    /// Counted through the lane's bars.
    step: usize,
}

/// A song on disk, as the open list shows it.
#[derive(Clone, Debug)]
pub struct SongFile {
    pub path: PathBuf,
    /// The path as shown: from the folder the list was made in.
    pub shown: String,
    pub title: String,
    /// Tempo and key, read from the top of the file.
    pub about: String,
}

/// Every song in `dir` and the folders below it, nearest first.
pub fn find_songs(dir: &Path) -> Vec<SongFile> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || matches!(name.as_str(), "target" | "node_modules" | "samples")
            {
                continue;
            }
            if path.is_dir() {
                if depth < 3 && out.len() < 500 {
                    walk(&path, depth + 1, out);
                }
            } else if path.extension().is_some_and(|x| x == "doinu") {
                out.push(path);
            }
        }
    }
    let mut paths = Vec::new();
    walk(dir, 0, &mut paths);
    paths.sort_by_key(|p| (p.components().count(), p.clone()));
    paths
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let field = |key: &str| {
                text.lines()
                    .take(40)
                    .find_map(|l| l.trim().strip_prefix(key).filter(|r| r.starts_with(' ')))
                    .map(|r| r.split(" #").next().unwrap_or(r).trim().to_string())
            };
            let mut about = Vec::new();
            if let Some(bpm) = field("bpm") {
                about.push(format!("{bpm} bpm"));
            }
            if let Some(key) = field("key") {
                about.push(key);
            }
            SongFile {
                shown: path
                    .strip_prefix(dir)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
                title: field("title").unwrap_or_default(),
                about: about.join(" · "),
                path,
            }
        })
        .collect()
}

/// The keys that strike the sixteen pads, row by row from the top.
pub(crate) const PAD_KEYS: &str = "1234qwerasdfzxcv";

/// Sentences the ask box offers, for changing a song and for a new one.
pub(crate) const ASK_CHANGES: [&str; 6] = [
    "make the drums busier in the last section",
    "add a counter-melody that answers the lead",
    "give it a darker, moodier harmony",
    "add a breakdown before the final section",
    "make the bass line more melodic",
    "make it twice as long with a new middle part",
];
pub(crate) const ASK_NEW: [&str; 6] = [
    "a warm lo-fi beat with a piano melody",
    "driving techno that builds for two minutes",
    "a slow, sad ballad with strings",
    "funky disco with a slap bass and a catchy hook",
    "dreamy ambient with bells, no drums",
    "an 8-bit adventure theme",
];

enum AiMsg {
    Stage(ai::Stage),
    Done(Result<ai::Outcome, String>),
}

/// A request Claude is working on.
pub(crate) struct AiJob {
    rx: mpsc::Receiver<AiMsg>,
    cancel: Arc<AtomicBool>,
    pub started: Instant,
    pub stage: ai::Stage,
}

pub(crate) struct App {
    pub path: PathBuf,
    pub song: Song,
    pub program: Arc<Program>,
    pub dirty: bool,
    pub diags: Vec<Diag>,
    audio: Option<Audio>,
    pub audio_error: Option<String>,
    stamp: Option<SystemTime>,
    last_written: String,
    undo: Vec<Song>,
    redo: Vec<Song>,

    pub view: View,
    /// True while the keyboard writes steps instead of moving around the song.
    pub editing: bool,
    pub track: usize,
    pub row: usize,
    pub pattern: usize,
    pub cursor: Cursor,
    /// First bar shown in the pattern editor.
    pub scroll_x: usize,
    /// Bars that fit on screen, as last painted.
    pub visible_bars: std::cell::Cell<usize>,
    pub track_scroll: usize,
    pub loop_row: bool,
    pub mutes: u64,
    pub solo: Option<usize>,

    pub browser_open: bool,
    pub browser_scroll: usize,
    pub browser_sound: usize,
    pub collapsed: Vec<Role>,
    pub filter: String,

    pub overlay: Overlay,
    pub prompt: Option<Prompt>,
    pub message: String,
    message_at: Instant,
    pub hits: Vec<Hit>,
    pub hover: Option<(u16, u16)>,
    /// The last click, for the ripple it leaves.
    pub click: Option<(u16, u16, Instant)>,
    /// The panel last painted and when it appeared, for the wipe.
    pub view_seen: std::cell::Cell<(View, Instant)>,
    drag: Option<Hit>,
    last_click: Option<(Target, Instant)>,
    /// When the pointer last moved: the visuals show their buttons then.
    pub hover_at: Instant,
    /// The owner's recordings are folded away in the sound list.
    pub samples_shut: bool,
    quit_armed: Option<Instant>,
    delete_armed: Option<(usize, Instant)>,

    pub meters: Vec<f32>,
    pub holds: Vec<f32>,
    pub master: (f32, f32),
    pub scope: [f32; crate::engine::SCOPE_LEN],
    pub started: Instant,
    /// When the song last changed from outside, for the flash that follows.
    pub flash: Instant,
    pub playing: bool,
    pub play_row: usize,
    pub play_beat: f32,
    pub voices: u32,
    pub limiter: f32,
    /// What the selected instrument's compressor takes off now, dB.
    pub reduction: f32,
    should_quit: bool,

    /// Songs found near this one, for the open list.
    pub files: Vec<SongFile>,
    pub file_at: usize,
    /// The entry clicked once while there were unsaved changes.
    file_armed: Option<usize>,
    /// Piano keys struck by hand: instrument, note, when.
    pub key_hits: Vec<(usize, i32, Instant)>,
    /// Pad hits are written into the playing section.
    pub pad_rec: bool,
    /// When each pad was last struck, for its flash.
    pub pad_hit: Vec<Option<Instant>>,
    /// The full-screen picture showing, and when it came on.
    pub viz: Option<(usize, Instant)>,
    last_scene: usize,
    pub viz_state: std::cell::RefCell<viz::State>,
    pub ai: Option<AiJob>,
    /// The ask box writes a new song instead of changing this one.
    pub ask_new: bool,
    last_ask: String,
    /// When Claude's song arrived, for the sweep that greets it.
    pub arrived: Option<Instant>,
    /// WAV files found beside the song, offered in the sound list.
    pub samples: Vec<String>,
    /// The folders those files are in, each with its run of `samples`.
    pub folders: Vec<(String, std::ops::Range<usize>)>,
    pub open_folders: Vec<String>,
    taps: Vec<Instant>,
    export: Option<mpsc::Receiver<String>>,
    pub prefs: Prefs,
    /// What the device list shows, read when it opens.
    pub outputs: Vec<String>,
    pub inputs: Vec<String>,
    keyboards: Option<Keyboards>,
    played: Option<mpsc::Receiver<Played>>,
    /// The channel a MIDI keyboard plays.
    target: Arc<AtomicU32>,
    /// Keys held now, with where recording put each.
    held: Vec<(u8, usize, Option<Written>)>,
    /// No sound card, no files written, no programs started: tests.
    headless: bool,
}

impl App {
    fn new(path: PathBuf, source: &str, with_audio: bool) -> Self {
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
        sounds::set_song_dir(dir.unwrap_or(std::path::Path::new(".")));
        let (song, mut diags) = parse(source);
        if !diags.iter().any(|d| d.severity == Severity::Error) {
            diags.extend(lint(&song));
        }
        let program = Arc::new(compile(&song));
        let prefs = if with_audio {
            Prefs::load()
        } else {
            Prefs::default()
        };
        let (audio, audio_error) = match with_audio.then(|| Audio::start(&prefs)) {
            Some(Ok(a)) => (Some(a), None),
            Some(Err(e)) => (None, Some(format!("{e:#}"))),
            None => (None, None),
        };
        let now = Instant::now();
        let mut app = Self {
            stamp: modified(&path),
            path,
            song,
            program,
            dirty: false,
            diags,
            audio,
            audio_error,
            last_written: source.to_string(),
            undo: Vec::new(),
            redo: Vec::new(),
            view: View::Notes,
            editing: false,
            track: 0,
            row: 0,
            pattern: 0,
            cursor: Cursor::default(),
            scroll_x: 0,
            visible_bars: std::cell::Cell::new(1),
            track_scroll: 0,
            loop_row: false,
            mutes: 0,
            solo: None,
            browser_open: true,
            browser_scroll: 0,
            browser_sound: 0,
            collapsed: Vec::new(),
            filter: String::new(),
            overlay: Overlay::None,
            prompt: None,
            message: String::new(),
            message_at: now,
            hits: Vec::new(),
            hover: None,
            click: None,
            view_seen: std::cell::Cell::new((View::Notes, now)),
            drag: None,
            last_click: None,
            hover_at: Instant::now(),
            samples_shut: false,
            quit_armed: None,
            delete_armed: None,
            meters: vec![0.0; crate::engine::MAX_CHANNELS],
            holds: vec![0.0; crate::engine::MAX_CHANNELS],
            master: (0.0, 0.0),
            scope: [0.0; crate::engine::SCOPE_LEN],
            started: now,
            flash: now.checked_sub(Duration::from_secs(10)).unwrap_or(now),
            playing: false,
            play_row: 0,
            play_beat: 0.0,
            voices: 0,
            limiter: 1.0,
            reduction: 0.0,
            should_quit: false,
            files: Vec::new(),
            file_at: 0,
            file_armed: None,
            key_hits: Vec::new(),
            pad_rec: false,
            pad_hit: vec![None; crate::engine::MAX_CHANNELS],
            viz: None,
            last_scene: 0,
            viz_state: std::cell::RefCell::default(),
            ai: None,
            ask_new: false,
            last_ask: String::new(),
            arrived: None,
            samples: Vec::new(),
            folders: Vec::new(),
            open_folders: Vec::new(),
            taps: Vec::new(),
            export: None,
            prefs,
            outputs: Vec::new(),
            inputs: Vec::new(),
            keyboards: None,
            played: None,
            target: Arc::new(AtomicU32::new(0)),
            held: Vec::new(),
            headless: !with_audio,
        };
        let program = Arc::clone(&app.program);
        app.send(Cmd::Load(program));
        app.sync_clip();
        app.connect_keyboards();
        if with_audio {
            app.overlay = Overlay::Welcome;
        }
        app.set_samples(sounds::list_samples());
        if let Some(e) = &app.audio_error {
            app.message = format!("no audio: {e}");
        } else if app.errors() > 0 {
            app.message = format!(
                "{} errors in the file — click the count at the bottom right",
                app.errors()
            );
        } else {
            app.message =
                "space plays · click anything · scroll over a value to change it · ? for help"
                    .into();
        }
        app
    }

    fn send(&mut self, cmd: Cmd) {
        if let Some(a) = &mut self.audio {
            a.send(cmd);
        }
    }

    pub fn errors(&self) -> usize {
        self.diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    pub fn warnings(&self) -> usize {
        self.diags
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }

    fn say(&mut self, text: impl Into<String>) {
        self.message = text.into();
        self.message_at = Instant::now();
    }

    pub fn message_age(&self) -> f32 {
        self.message_at.elapsed().as_secs_f32()
    }

    /// Call before changing the song.
    fn checkpoint(&mut self) {
        self.undo.push(self.song.clone());
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Call after changing the song: recompile and let the engine hear it.
    fn changed(&mut self) {
        self.dirty = true;
        self.clamp();
        self.program = Arc::new(compile(&self.song));
        let program = Arc::clone(&self.program);
        self.send(Cmd::Load(program));
        self.diags = lint(&self.song);
    }

    fn clamp(&mut self) {
        self.track = self.track.min(self.song.insts.len().saturating_sub(1));
        self.row = self
            .row
            .min(self.song.effective_rows().len().saturating_sub(1));
        self.pattern = self.pattern.min(self.song.patterns.len().saturating_sub(1));
        let Some(p) = self.song.patterns.get(self.pattern) else {
            self.cursor = Cursor::default();
            return;
        };
        self.cursor.lane = self.cursor.lane.min(p.lanes.len().saturating_sub(1));
        let Some(lane) = p.lanes.get(self.cursor.lane) else {
            return;
        };
        self.cursor.bar = self.cursor.bar.min(lane.bars.len().saturating_sub(1));
        let steps = lane.bars.get(self.cursor.bar).map_or(1, Vec::len);
        self.cursor.step = self.cursor.step.min(steps.saturating_sub(1));
    }

    fn save(&mut self) {
        let text = write(&self.song);
        match std::fs::write(&self.path, &text) {
            Ok(()) => {
                self.last_written = text;
                self.stamp = modified(&self.path);
                self.dirty = false;
                self.say(format!("saved {}", self.path.display()));
            }
            Err(e) => self.say(format!("could not save {}: {e}", self.path.display())),
        }
    }

    /// Pick up a change made to the file by someone else — an agent, an
    /// editor — without losing unsaved work here.
    fn watch_file(&mut self, force: bool) {
        let now = modified(&self.path);
        if now == self.stamp && !force {
            return;
        }
        self.stamp = now;
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return;
        };
        if text == self.last_written && !force {
            return;
        }
        if self.dirty && !force {
            self.say("the file changed on disk — ctrl-r loads it and drops your unsaved edits");
            return;
        }
        let (song, mut diags) = parse(&text);
        let errors = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count();
        if errors > 0 {
            self.diags = diags;
            self.say(format!(
                "the file on disk has {errors} errors; still playing the last good version"
            ));
            return;
        }
        diags.extend(lint(&song));
        self.undo.push(std::mem::replace(&mut self.song, song));
        self.last_written = text;
        self.clamp();
        self.program = Arc::new(compile(&self.song));
        let program = Arc::clone(&self.program);
        self.send(Cmd::Load(program));
        self.diags = diags;
        self.dirty = false;
        self.flash = Instant::now();
        self.say("reloaded from disk");
    }

    fn apply_mutes(&mut self) {
        let mask = match self.solo {
            Some(s) => !(1u64 << s),
            None => self.mutes,
        };
        self.send(Cmd::Mutes(mask));
    }

    pub fn is_muted(&self, track: usize) -> bool {
        match self.solo {
            Some(s) => s != track,
            None => self.mutes & (1 << track) != 0,
        }
    }

    fn toggle_play(&mut self) {
        if self.playing {
            self.send(Cmd::Stop);
        } else {
            let mode = if self.loop_row {
                PlayMode::Row
            } else {
                PlayMode::Song
            };
            self.send(Cmd::Play {
                row: self.row,
                mode,
            });
        }
    }

    fn launch(&mut self, row: usize) {
        self.row = row;
        self.loop_row = true;
        self.send(Cmd::Play {
            row,
            mode: PlayMode::Row,
        });
        let name = self
            .song
            .effective_rows()
            .get(row)
            .map(|r| r.name.clone())
            .unwrap_or_default();
        self.say(format!(
            "looping `{name}` — click LOOP or press l to play the song through"
        ));
    }

    /// The sounds the browser shows, as indices into the library.
    pub fn visible_sounds(&self) -> Vec<usize> {
        let q = self.filter.to_ascii_lowercase();
        sounds::library()
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                q.is_empty() || s.name.contains(&q) || s.desc.to_ascii_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .chain(
                self.samples
                    .iter()
                    .enumerate()
                    .filter(|(_, name)| q.is_empty() || name.to_ascii_lowercase().contains(&q))
                    .map(|(k, _)| sounds::library().len() + k),
            )
            .collect()
    }

    /// Take a sorted list of sample files and work out its folders.
    fn set_samples(&mut self, samples: Vec<String>) {
        let folder = |f: &str| f.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
        self.folders.clear();
        // Files in one folder may be split by its subfolders in sort order,
        // so order by folder first.
        let mut samples = samples;
        samples.sort_by(|a, b| folder(a).cmp(&folder(b)).then_with(|| a.cmp(b)));
        for (i, file) in samples.iter().enumerate() {
            let dir = folder(file);
            match self.folders.last_mut() {
                Some((name, range)) if *name == dir => range.end = i + 1,
                _ => self.folders.push((dir, i..i + 1)),
            }
        }
        // A song's own few files are shown at once; packs wait to be opened.
        self.open_folders = self
            .folders
            .iter()
            .filter(|(n, _)| n.is_empty())
            .map(|(n, _)| n.clone())
            .collect();
        self.samples = samples;
    }

    /// The name a song would use for entry `index` of the sound list.
    pub fn sound_name(&self, index: usize) -> Option<String> {
        let lib = sounds::library();
        match index.checked_sub(lib.len()) {
            None => lib.get(index).map(|s| s.name.to_string()),
            Some(k) => self.samples.get(k).map(|f| format!("sample:{f}")),
        }
    }

    /// A library sound, or past the end of the library a WAV file beside
    /// the song.
    pub fn sound_at(&self, index: usize) -> Option<&'static sounds::Sound> {
        let lib = sounds::library();
        match index.checked_sub(lib.len()) {
            None => lib.get(index),
            Some(k) => sounds::find(&format!("sample:{}", self.samples.get(k)?)),
        }
    }

    fn audition_sound(&mut self, index: usize) {
        let Some(sound) = self.sound_at(index) else {
            self.say("that file would not load as a WAV recording");
            return;
        };
        self.browser_sound = index;
        let mut probe = Song::default();
        edit::add_track(&mut probe, sound);
        if let crate::synth::Patch::Sample(s) = &sound.patch
            && s.data.seconds() > 3.0
            && let Some(inst) = probe.insts.first_mut()
        {
            // Three seconds is enough to know a long recording.
            inst.opts.push(("end".into(), 3.0 / s.data.seconds()));
        }
        let Some(channel) = build_channel(&probe, 0) else {
            return;
        };
        self.send(Cmd::Preview(Some(Box::new(channel))));
        let root = if sound.role.is_drum() {
            60.0
        } else {
            sound.reference_pitch() - 7.0 + self.song.key.root_offset() as f32
        };
        let seconds = if matches!(sound.role, Role::Pad) {
            1.6
        } else {
            0.5
        };
        self.send(Cmd::PreviewNote {
            pitch: root,
            vel: 0.8,
            seconds,
        });
        if !sound.role.is_drum() && !sound.mono {
            // A chord says more about a pad than one note does.
            let tonic = self.song.key.tonic();
            for p in tonic.tones.iter().skip(1) {
                self.send(Cmd::PreviewNote {
                    pitch: root + *p as f32,
                    vel: 0.7,
                    seconds,
                });
            }
        }
        self.say(format!("{} — {}", sound.name, sound.desc));
    }

    fn audition_step(&mut self) {
        let c = self.cursor;
        let Some(lane) = self
            .song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(c.lane))
        else {
            return;
        };
        let Some(inst) = self.song.inst(&lane.inst) else {
            return;
        };
        let Some(step) = lane.bars.get(c.bar).and_then(|b| b.get(c.step)) else {
            return;
        };
        let mut pitches = Vec::new();
        resolver(&self.song, inst, lane).cell(&step.cell, &self.song.key.tonic(), &mut pitches);
        let vel = f32::from(step.vel.unwrap_or(100)) / 127.0;
        for p in pitches {
            self.send(Cmd::Note {
                chan: inst,
                pitch: p as f32,
                vel,
                seconds: 0.3,
            });
        }
    }

    fn lane_is_drum(&self, lane: usize) -> bool {
        self.song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(lane))
            .and_then(|l| self.song.inst(&l.inst))
            .and_then(|i| sounds::find(&self.song.insts[i].sound))
            .is_some_and(|s| s.patch.is_unpitched())
    }

    pub fn lane_is_drum_at(&self, lane: &crate::model::Lane) -> bool {
        self.song
            .inst(&lane.inst)
            .and_then(|i| sounds::find(&self.song.insts[i].sound))
            .is_some_and(|s| s.patch.is_unpitched())
    }

    fn lane_track(&self, lane: usize) -> Option<usize> {
        self.song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(lane))
            .and_then(|l| self.song.inst(&l.inst))
    }

    fn edit_step(&mut self, f: impl FnOnce(&mut Step)) {
        let c = self.cursor;
        if edit::step_mut(&mut self.song, self.pattern, c.lane, c.bar, c.step).is_none() {
            return;
        }
        self.checkpoint();
        if let Some(step) = edit::step_mut(&mut self.song, self.pattern, c.lane, c.bar, c.step) {
            f(step);
        }
        self.changed();
        self.audition_step();
    }

    fn set_cell(&mut self, cell: Cell) {
        self.edit_step(|s| {
            *s = Step::new(cell);
        });
    }

    fn advance(&mut self, by: i32) {
        let Some(lane) = self
            .song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(self.cursor.lane))
        else {
            return;
        };
        let total: usize = lane.bars.iter().map(Vec::len).sum();
        if total == 0 {
            return;
        }
        let before: usize = lane.bars.iter().take(self.cursor.bar).map(Vec::len).sum();
        let mut pos = ((before + self.cursor.step) as i32 + by).rem_euclid(total as i32) as usize;
        for (b, bar) in lane.bars.iter().enumerate() {
            if pos < bar.len() {
                self.cursor.bar = b;
                self.cursor.step = pos;
                let visible = self.visible_bars.get().max(1);
                if b < self.scroll_x {
                    self.scroll_x = b;
                } else if b >= self.scroll_x + visible {
                    self.scroll_x = b + 1 - visible;
                }
                return;
            }
            pos -= bar.len();
        }
    }

    fn select_track(&mut self, track: usize) {
        self.track = track.min(self.song.insts.len().saturating_sub(1));
        // Follow the track into the pattern editor when it has a lane there.
        if let Some(name) = self.song.insts.get(self.track).map(|i| i.name.as_str()) {
            if let Some(l) = self
                .song
                .patterns
                .get(self.pattern)
                .and_then(|p| p.lanes.iter().position(|l| l.inst == name))
            {
                self.cursor.lane = l;
                self.clamp();
            }
        }
    }

    fn open_clip(&mut self, row: usize, track: usize) {
        self.row = row;
        self.track = track;
        match edit::clip_at(&self.song, row, track) {
            Some((p, l)) => {
                self.pattern = p;
                self.cursor = Cursor {
                    lane: l,
                    bar: 0,
                    step: 0,
                };
            }
            None => {
                self.checkpoint();
                let Some(p) = edit::create_clip(&mut self.song, row, track) else {
                    return;
                };
                self.pattern = p;
                self.cursor = Cursor::default();
                self.changed();
                self.say("new clip — click steps to write it");
            }
        }
        self.view = View::Notes;
        self.editing = true;
        self.scroll_x = 0;
    }

    /// Point the editor at the clip under the selection, if there is one.
    fn sync_clip(&mut self) {
        if let Some((p, l)) = edit::clip_at(&self.song, self.row, self.track) {
            if self.pattern != p || self.cursor.lane != l {
                self.pattern = p;
                self.cursor = Cursor {
                    lane: l,
                    bar: 0,
                    step: 0,
                };
                self.scroll_x = 0;
            }
        }
    }

    fn act(&mut self, act: Act) {
        match act {
            Act::Lane(tool) => {
                let n = self.song.key.scale.len().max(1) as i32;
                let (pattern, lane) = (self.pattern, self.cursor.lane);
                if self
                    .song
                    .patterns
                    .get(pattern)
                    .and_then(|p| p.lanes.get(lane))
                    .is_none()
                {
                    self.say("pick a block first: the tools change its line of notes");
                    return;
                }
                self.checkpoint();
                if let Some(l) = self
                    .song
                    .patterns
                    .get_mut(pattern)
                    .and_then(|p| p.lanes.get_mut(lane))
                {
                    edit::lane_tool(l, tool, n);
                }
                self.changed();
                self.say(tool.done());
            }
            Act::LoopSection => self.launch(self.row),
            Act::RenameSection => {
                let name = self
                    .song
                    .effective_rows()
                    .get(self.row)
                    .map(|x| x.name.clone())
                    .unwrap_or_default();
                edit::ensure_rows(&mut self.song);
                self.open_prompt(PromptKind::RenameScene(self.row), "rename section", name);
            }
            Act::DuplicateSection => {
                self.checkpoint();
                if let Some(r) = edit::duplicate_row(&mut self.song, self.row) {
                    self.row = r;
                }
                self.changed();
                self.say("section duplicated — change what plays in the copy");
            }
            Act::RemoveSection => {
                if self.song.effective_rows().len() < 2 {
                    self.say("a song keeps at least one section");
                    return;
                }
                self.checkpoint();
                edit::ensure_rows(&mut self.song);
                if self.row < self.song.rows.len() {
                    self.song.rows.remove(self.row);
                }
                self.changed();
                self.say("section removed — undo brings it back");
            }
            Act::MuteHere => {
                self.checkpoint();
                edit::toggle_row_mute(&mut self.song, self.row, self.track);
                self.changed();
            }
            Act::RenameTrack => {
                let name = self
                    .song
                    .insts
                    .get(self.track)
                    .map(|i| i.name.clone())
                    .unwrap_or_default();
                self.open_prompt(PromptKind::RenameTrack(self.track), "rename track", name);
            }
            Act::RemoveTrack => self.remove_track(),
            Act::CreateClip => self.open_clip(self.row, self.track),
            Act::Hold => {
                self.set_cell(Cell::Hold);
                self.advance(1);
            }
            Act::Rest => {
                self.set_cell(Cell::Rest);
                self.advance(1);
            }
            Act::Chord => {
                self.set_cell(Cell::Chord(None));
                self.advance(1);
            }
        }
    }

    fn knob_value(&self, name: &str) -> Option<f32> {
        let inst = self.song.insts.get(self.track)?;
        if let Some(v) = inst.opt(name) {
            return Some(v);
        }
        let sound = sounds::find(&inst.sound)?;
        if let Some(k) = sound.patch.knobs().iter().find(|k| k.name == name) {
            return Some(k.value);
        }
        Some(sounds::channel_default(name, sound))
    }

    /// Knobs of the selected track: its sound's, then the mixer's.
    /// Each is (name, value, min, max, help).
    pub fn knobs(&self) -> Vec<(&'static str, f32, f32, f32, &'static str)> {
        let Some(inst) = self.song.insts.get(self.track) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(sound) = sounds::find(&inst.sound) {
            for k in sound.patch.knobs() {
                out.push((
                    k.name,
                    inst.opt(k.name).unwrap_or(k.value),
                    k.min,
                    k.max,
                    k.help,
                ));
            }
        }
        for (name, min, max, help) in CHANNEL_KNOBS {
            if *name == "level" {
                continue;
            }
            out.push((
                *name,
                self.knob_value(name).unwrap_or(0.0),
                *min,
                *max,
                *help,
            ));
        }
        out
    }

    fn set_knob(&mut self, track: usize, name: &str, value: f32, min: f32, max: f32) {
        let stepped = matches!(name, "oct" | "mono" | "tune");
        let value = if stepped {
            value.round()
        } else {
            (value * 1000.0).round() / 1000.0
        }
        .clamp(min, max);
        if self.song.insts.get(track).is_none() {
            return;
        }
        // One undo step per gesture, not per mouse-move.
        if self.drag.is_none() {
            self.checkpoint();
        }
        self.song.set_inst_opt(track, name, value);
        self.changed();
    }

    /// Walk the selected instrument's `duckby` through the other instruments,
    /// with "any kick" between the last and the first.
    fn step_duck_by(&mut self, delta: i32) {
        let Some(inst) = self.song.insts.get(self.track) else {
            return;
        };
        let mut names: Vec<Option<String>> = vec![None];
        names.extend(
            (self.song.insts.iter())
                .filter(|i| i.name != inst.name)
                .map(|i| Some(i.name.clone())),
        );
        let at = names.iter().position(|n| *n == inst.duck_by).unwrap_or(0);
        let next = (at as i32 + delta).rem_euclid(names.len() as i32) as usize;
        self.checkpoint();
        self.song.insts[self.track].duck_by = names.swap_remove(next);
        self.changed();
    }

    /// How the selected section moves a knob of the selected instrument.
    pub fn motion(&self, knob: &str) -> Option<&crate::model::Sweep> {
        let inst = &self.song.insts.get(self.track)?.name;
        let row = self.song.rows.get(self.row)?;
        row.sweeps
            .iter()
            .find(|s| s.inst == *inst && s.knob == knob)
    }

    fn open_motion(&mut self, knob: &'static str) {
        let now = crate::write::number(self.knob_value(knob).unwrap_or(0.0));
        let text = self
            .motion(knob)
            .map_or_else(|| format!("{now}>"), ToString::to_string);
        self.open_prompt(
            PromptKind::Motion(knob),
            &format!("move {knob} over this section (0.2>0.9:slow)"),
            text,
        );
    }

    /// Hold or move a knob across the selected section; empty lets it go.
    fn set_motion(&mut self, knob: &'static str, text: &str) {
        let Some(inst) = self.song.insts.get(self.track).cloned() else {
            return;
        };
        let sweep = if text.is_empty() {
            None
        } else {
            let checked = crate::parse::parse_motion(text).and_then(|(points, curve)| {
                if let Some(sound) = sounds::find(&inst.sound) {
                    crate::parse::check_motion(sound, knob, &points)?;
                }
                Ok(crate::model::Sweep {
                    inst: inst.name.clone(),
                    knob: knob.to_string(),
                    points,
                    curve,
                })
            });
            match checked {
                Ok(s) => Some(s),
                Err(e) => {
                    self.say(e);
                    return;
                }
            }
        };
        self.checkpoint();
        edit::ensure_rows(&mut self.song);
        let Some(row) = self.song.rows.get_mut(self.row) else {
            return;
        };
        row.sweeps
            .retain(|s| !(s.inst == inst.name && s.knob == knob));
        let said = match &sweep {
            Some(s) => format!("{} {knob} goes {s} over `{}`", inst.name, row.name),
            None => format!("{} {knob} stays put in `{}`", inst.name, row.name),
        };
        row.sweeps.extend(sweep);
        self.changed();
        self.say(said);
    }

    fn set_fx(&mut self, word: &str, key: &str, value: String) {
        match self.song.fx.iter_mut().find(|(w, _)| w == word) {
            Some((_, pairs)) => match pairs.iter_mut().find(|(k, _)| k == key) {
                Some(p) => p.1 = value,
                None => pairs.push((key.to_string(), value)),
            },
            None => self
                .song
                .fx
                .push((word.to_string(), vec![(key.to_string(), value)])),
        }
    }

    pub fn master_gain(&self) -> f32 {
        self.song
            .fx
            .iter()
            .find(|(w, _)| w == "master")
            .and_then(|(_, p)| p.iter().find(|(k, _)| k == "gain"))
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0.0)
    }

    // ── mouse ────────────────────────────────────────────────────────────

    fn hits_at(&self, x: u16, y: u16) -> impl Iterator<Item = &Hit> {
        self.hits.iter().rev().filter(move |h| {
            x >= h.rect.x
                && x < h.rect.x + h.rect.width
                && y >= h.rect.y
                && y < h.rect.y + h.rect.height
        })
    }

    fn mouse(&mut self, m: MouseEvent) {
        if self.hover != Some((m.column, m.row)) {
            self.hover_at = Instant::now();
        }
        self.hover = Some((m.column, m.row));
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let same_spot = (self.click).is_some_and(|(x, y, _)| (x, y) == (m.column, m.row));
                self.click = Some((m.column, m.row, Instant::now()));
                let top = self.hits_at(m.column, m.row).next().cloned();
                if let Some(h) = top {
                    let double = self.last_click.as_ref().is_some_and(|(t, at)| {
                        *t == h.target && at.elapsed() < Duration::from_millis(450)
                    });
                    self.last_click = Some((h.target.clone(), Instant::now()));
                    let slides = matches!(
                        h.target,
                        Target::Fader(_) | Target::Knob { .. } | Target::BrowserScroll(_)
                    );
                    if slides && double && same_spot && self.overlay == Overlay::None {
                        // As in any mixer: twice on a fader puts it back.
                        self.right_click(&h.target);
                        return;
                    }
                    self.click(&h, m.column, m.row, double);
                    if slides {
                        self.drag = Some(h);
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(h) = self.drag.clone() {
                    self.slide(&h, m.column, m.row);
                }
            }
            MouseEventKind::Up(_) => self.drag = None,
            MouseEventKind::Down(MouseButton::Right) => {
                let top = self.hits_at(m.column, m.row).next().cloned();
                if let Some(h) = top {
                    self.right_click(&h.target);
                }
            }
            MouseEventKind::ScrollUp => self.wheel(m.column, m.row, 1),
            MouseEventKind::ScrollDown => self.wheel(m.column, m.row, -1),
            _ => {}
        }
    }

    /// Set a fader or slider from the pointer position.
    fn slide(&mut self, h: &Hit, x: u16, y: u16) {
        let vertical = || {
            let span = f32::from(h.rect.height.max(2) - 1);
            1.0 - ((f32::from(y) - f32::from(h.rect.y)) / span).clamp(0.0, 1.0)
        };
        match &h.target {
            Target::Fader(track) => {
                // The fader runs -30..+6 dB.
                let track = *track;
                let value = (vertical() * 36.0 - 30.0).round();
                self.set_knob(track, "level", value, -40.0, 12.0);
            }
            Target::Knob { name, min, max } => {
                let span = f32::from(h.rect.width.max(2) - 1);
                let t = ((f32::from(x) - f32::from(h.rect.x)) / span).clamp(0.0, 1.0);
                let (name, min, max, track) = (*name, *min, *max, self.track);
                self.set_knob(track, name, knob_at(name, t, min, max), min, max);
            }
            Target::BrowserScroll(max) => {
                let from_top = (1.0 - vertical()) * *max as f32;
                self.browser_scroll = from_top.round() as usize;
            }
            _ => {}
        }
    }

    fn click(&mut self, h: &Hit, x: u16, y: u16, double: bool) {
        if let Target::Press { code, ctrl, edit } = h.target {
            // The key acts on what is under the list of keys.
            if matches!(self.overlay, Overlay::Help | Overlay::Welcome) {
                self.overlay = Overlay::None;
                if code == KeyCode::Esc {
                    return;
                }
            }
            if edit {
                self.view = View::Notes;
                self.editing = true;
            }
            let mods = if ctrl {
                KeyModifiers::CONTROL
            } else {
                KeyModifiers::NONE
            };
            self.key(KeyEvent::new(code, mods));
            return;
        }
        if let Some(mut p) = self.prompt.take() {
            if let Target::PromptText(text) = &h.target {
                p.text.clone_from(text);
                self.keep_prompt(p);
                return;
            }
            if p.kind != PromptKind::Ask {
                self.prompt = Some(p);
                return;
            }
            match h.target {
                Target::AskMode(new) => self.ask_new = new,
                Target::AskExample(i) => {
                    let ideas = if self.ask_new { ASK_NEW } else { ASK_CHANGES };
                    if let Some(idea) = ideas.get(i) {
                        p.text = (*idea).to_string();
                    }
                }
                Target::AskSend => {
                    self.finish_prompt(p);
                    return;
                }
                Target::Inert => {}
                // A click outside the box puts it away and keeps the words.
                _ => {
                    self.last_ask = p.text;
                    return;
                }
            }
            self.prompt = Some(p);
            return;
        }
        // A song opens; a device leaves the list up, to hear it and choose more.
        let choosing = matches!(
            h.target,
            Target::OpenFile(_)
                | Target::Output(_)
                | Target::Buffer(_)
                | Target::Keyboard(_)
                | Target::Inert
        );
        if self.overlay != Overlay::None && !choosing {
            self.overlay = Overlay::None;
            return;
        }
        if self.viz.is_some() {
            let scene = match h.target {
                Target::VizScene(i) => i,
                _ => (self.viz_state.borrow().shown() + 1) % viz::SCENES.len(),
            };
            self.set_scene(scene);
            return;
        }
        match h.target.clone() {
            Target::Play => self.toggle_play(),
            Target::Stop => self.send(Cmd::Stop),
            Target::Loop => self.toggle_loop(),
            Target::Bpm => self.tap(),
            Target::Ask => self.open_ask(),
            Target::Open => self.open_list(),
            Target::OpenFile(i) => self.open_file(i),
            Target::Pad(i) => self.hit_pad(i),
            Target::Key(pitch) => self.press_key(pitch),
            Target::PadRecord => self.toggle_pad_rec(),
            Target::Viz => self.set_scene(self.last_scene),
            Target::Export => self.export(),
            Target::BpmScale(double) => self.scale_tempo(double),
            Target::Grid | Target::SectionBpm => {
                self.wheel_target(&h.target.clone(), 1);
            }
            Target::AskMode(_) | Target::AskExample(_) | Target::AskSend => {}
            Target::KeyRoot => {
                self.wheel_target(&Target::KeyRoot, 1);
            }
            Target::Scale => {
                self.wheel_target(&Target::Scale, 1);
            }
            Target::Swing => {
                self.checkpoint();
                self.song.swing = 0.5;
                self.changed();
                self.say("swing off: ◂ ▸ or scrolling brings it back");
            }
            Target::Title => {
                self.open_prompt(PromptKind::Title, "song title", self.song.title.clone());
            }
            Target::ClearSearch => {
                self.filter.clear();
                self.browser_scroll = 0;
            }
            Target::Samples => self.samples_shut = !self.samples_shut,
            Target::KnobName(name) => self.right_click(&Target::Knob {
                name,
                min: 0.0,
                max: 0.0,
            }),
            Target::LevelReset(t) => self.right_click(&Target::Fader(t)),
            Target::Problem(line) => self.go_to_line(line),
            Target::Save => self.save(),
            Target::Undo => self.undo(),
            Target::Tab(v) => self.view = v,
            Target::BrowserToggle => self.browser_open = !self.browser_open,
            Target::Folder(f) => {
                if let Some((name, _)) = self.folders.get(f) {
                    match self.open_folders.iter().position(|o| o == name) {
                        Some(i) => {
                            self.open_folders.remove(i);
                        }
                        None => self.open_folders.push(name.clone()),
                    }
                }
            }
            Target::BrowserRole(r) => match self.collapsed.iter().position(|c| *c == r) {
                Some(i) => {
                    self.collapsed.remove(i);
                }
                None => self.collapsed.push(r),
            },
            Target::Sound(i) => {
                if double {
                    self.add_track(i);
                } else {
                    self.audition_sound(i);
                }
            }
            Target::AddTrack => self.add_track(self.browser_sound),
            Target::SwapSound => self.swap_sound(),
            Target::Search => {
                self.open_prompt(PromptKind::Search, "find a sound", self.filter.clone())
            }
            Target::Track(t) => {
                if double {
                    let name = self
                        .song
                        .insts
                        .get(t)
                        .map(|i| i.name.clone())
                        .unwrap_or_default();
                    self.open_prompt(PromptKind::RenameTrack(t), "rename track", name);
                } else {
                    self.select_track(t);
                }
            }
            Target::Mute(t) => {
                self.solo = None;
                self.mutes ^= 1 << t;
                self.apply_mutes();
            }
            Target::Solo(t) => {
                self.solo = if self.solo == Some(t) { None } else { Some(t) };
                self.apply_mutes();
            }
            Target::Clip { row, track } => {
                self.row = row;
                self.select_track(track);
                self.sync_clip();
                self.view = View::Notes;
                self.editing = false;
                if edit::clip_at(&self.song, row, track).is_none() {
                    if double {
                        self.open_clip(row, track);
                    } else {
                        self.say("empty slot — click it again, or the green button below, to write a clip here");
                    }
                }
            }
            Target::Scene(r) => {
                if double {
                    let name = self
                        .song
                        .effective_rows()
                        .get(r)
                        .map(|x| x.name.clone())
                        .unwrap_or_default();
                    edit::ensure_rows(&mut self.song);
                    self.open_prompt(PromptKind::RenameScene(r), "rename section", name);
                } else {
                    self.launch(r);
                }
            }
            Target::SceneRepeat(r) => {
                self.wheel_target(&Target::SceneRepeat(r), 1);
            }
            Target::AddScene => {
                self.checkpoint();
                if let Some(r) = edit::duplicate_row(&mut self.song, self.row) {
                    self.row = r;
                }
                self.changed();
            }
            Target::PatternTab(p) => {
                if double {
                    let name = self
                        .song
                        .patterns
                        .get(p)
                        .map(|x| x.name.clone())
                        .unwrap_or_default();
                    self.open_prompt(PromptKind::RenamePattern(p), "rename pattern", name);
                } else {
                    self.pattern = p;
                    self.cursor = Cursor::default();
                    self.scroll_x = 0;
                }
            }
            Target::AddPattern => {
                if self.song.insts.is_empty() {
                    self.say("add a track first: pick a sound on the left and click + track");
                    return;
                }
                self.checkpoint();
                if let Some(p) = edit::add_pattern(&mut self.song, "pattern", self.track) {
                    self.pattern = p;
                    self.cursor = Cursor::default();
                }
                self.changed();
                self.say("new pattern — it joins a section when you open an empty slot there, or edit the song block");
            }
            Target::LaneName(l) => {
                self.cursor.lane = l;
                self.clamp();
                if let Some(t) = self.lane_track(l) {
                    self.track = t;
                }
            }
            Target::AddLane => {
                self.checkpoint();
                if let Some(l) = edit::add_lane(&mut self.song, self.pattern, self.track) {
                    self.cursor.lane = l;
                }
                self.changed();
            }
            Target::AddBar => self.add_bar(),
            Target::DropBar => self.drop_bar(),
            Target::Nudge(inner, delta) => {
                self.wheel_target(&inner, delta);
            }
            Target::Act(act) => self.act(act),
            Target::Roll { pitch, bar, step } => {
                self.cursor.bar = bar;
                self.cursor.step = step;
                self.editing = true;
                let cell = match pitch {
                    RollPitch::Degree { degree, octave } => Cell::Notes(vec![Pitch::Degree {
                        degree,
                        alter: 0,
                        octave,
                    }]),
                    RollPitch::Tone(index) => Cell::Notes(vec![Pitch::Tone { index, octave: 0 }]),
                    RollPitch::Chord => Cell::Chord(None),
                };
                // A second click on a note takes it away.
                self.edit_step(|s| {
                    if s.cell == cell {
                        *s = Step::rest();
                    } else {
                        s.cell = cell;
                    }
                });
            }
            Target::Step { lane, bar, step } => {
                self.cursor = Cursor { lane, bar, step };
                self.editing = true;
                if let Some(t) = self.lane_track(lane) {
                    self.track = t;
                }
                if self.lane_is_drum(lane) {
                    // Drums are painted: a click toggles the hit.
                    self.edit_step(|s| {
                        *s = if matches!(s.cell, Cell::Rest | Cell::Hold) {
                            Step::new(Cell::Hit)
                        } else {
                            Step::rest()
                        };
                    });
                } else if double {
                    self.edit_step(|s| {
                        *s = if matches!(s.cell, Cell::Rest) {
                            Step::new(Cell::Hit)
                        } else {
                            Step::rest()
                        };
                    });
                } else {
                    self.audition_step();
                }
            }
            Target::Field(f) => {
                self.wheel_target(&Target::Field(f), 1);
            }
            Target::Fader(_) | Target::Knob { .. } | Target::BrowserScroll(_) => {
                self.slide(h, x, y);
            }
            Target::Motion(knob) => self.open_motion(knob),
            Target::DuckBy => self.step_duck_by(1),
            Target::MasterGain => {
                let back = -self.master_gain();
                self.wheel_target(&Target::MasterGain, back as i32);
            }
            Target::Diags => self.overlay = Overlay::Diags,
            Target::Help => self.overlay = Overlay::Help,
            Target::Devices => self.open_devices(),
            Target::Output(i) => {
                let output = i.checked_sub(1).and_then(|i| self.outputs.get(i).cloned());
                self.use_devices(Prefs {
                    output,
                    ..self.prefs.clone()
                });
            }
            Target::Buffer(buffer) => self.use_devices(Prefs {
                buffer,
                ..self.prefs.clone()
            }),
            Target::Keyboard(i) => self.use_devices(Prefs {
                midi: i.checked_sub(2).and_then(|i| self.inputs.get(i).cloned()),
                midi_off: i == 0,
                ..self.prefs.clone()
            }),
            Target::Press { .. }
            | Target::PromptText(_)
            | Target::VizScene(_)
            | Target::Inert
            | Target::Browser
            | Target::Center
            | Target::Detail
            | Target::Overlay => {}
        }
    }

    /// Select what a line of the song describes.
    fn go_to_line(&mut self, line: usize) {
        if let Some(t) = self.song.insts.iter().position(|i| i.line == line) {
            self.select_track(t);
            self.view = View::Instrument;
        } else if let Some(r) = self.song.rows.iter().position(|r| r.line == line) {
            self.row = r;
            self.sync_clip();
        } else {
            let found = self.song.patterns.iter().enumerate().find_map(|(p, pat)| {
                let lane = pat.lanes.iter().position(|l| l.line == line);
                (lane.is_some() || pat.line == line).then(|| (p, lane.unwrap_or(0)))
            });
            if let Some((p, lane)) = found {
                self.view = View::Notes;
                self.pattern = p;
                self.cursor = Cursor {
                    lane,
                    ..Cursor::default()
                };
                if let Some(t) = self.lane_track(lane) {
                    self.track = t;
                }
                self.clamp();
            }
        }
    }

    fn right_click(&mut self, target: &Target) {
        match target {
            Target::Step { lane, bar, step } => {
                self.cursor = Cursor {
                    lane: *lane,
                    bar: *bar,
                    step: *step,
                };
                self.set_cell(Cell::Rest);
            }
            Target::Clip { row, track } => {
                self.checkpoint();
                edit::toggle_row_mute(&mut self.song, *row, *track);
                self.changed();
            }
            Target::Knob { name, .. } => {
                // Back to the sound's own value.
                let (name, track) = (*name, self.track);
                self.checkpoint();
                if let Some(i) = self.song.insts.get_mut(track) {
                    i.opts.retain(|(k, _)| k != name);
                }
                self.changed();
                self.say(format!("{name} reset"));
            }
            Target::Motion(knob) => self.set_motion(knob, ""),
            Target::Fader(t) => {
                let t = *t;
                self.set_knob(t, "level", 0.0, -40.0, 12.0);
            }
            Target::SectionBpm => {
                self.checkpoint();
                if let Some(row) = self.song.rows.get_mut(self.row) {
                    row.bpm = None;
                }
                self.changed();
                self.say("this section follows the song's tempo again");
            }
            Target::DuckBy => {
                self.checkpoint();
                if let Some(i) = self.song.insts.get_mut(self.track) {
                    i.duck_by = None;
                }
                self.changed();
            }
            Target::Field(StepField::Nudge) => self.edit_step(|s| s.nudge = 0),
            Target::Nudge(inner, _) => self.right_click(&inner.clone()),
            _ => {}
        }
    }

    fn wheel(&mut self, x: u16, y: u16, delta: i32) {
        // The most specific thing under the pointer that scrolls.
        let targets: Vec<Target> = self.hits_at(x, y).map(|h| h.target.clone()).collect();
        for t in targets {
            if self.wheel_target(&t, delta) {
                return;
            }
        }
    }

    fn wheel_target(&mut self, target: &Target, delta: i32) -> bool {
        match target {
            Target::Bpm => {
                self.checkpoint();
                self.song.bpm = (self.song.bpm + delta as f32).clamp(20.0, 400.0).round();
                self.changed();
            }
            Target::SectionBpm => {
                if self.song.rows.is_empty() {
                    self.say("add a section first: the song has no arrangement yet");
                    return true;
                }
                self.checkpoint();
                let song_bpm = self.song.bpm;
                if let Some(row) = self.song.rows.get_mut(self.row) {
                    let v = (row.bpm.unwrap_or(song_bpm) + delta as f32)
                        .clamp(20.0, 400.0)
                        .round();
                    row.bpm = ((v - song_bpm).abs() > 0.5).then_some(v);
                }
                self.changed();
            }
            Target::Grid => self.step_grid(delta),
            Target::Swing => {
                self.checkpoint();
                self.song.swing = ((self.song.swing + delta as f32 * 0.01) * 100.0)
                    .round()
                    .clamp(50.0, 75.0)
                    / 100.0;
                self.changed();
            }
            Target::KeyRoot => {
                self.checkpoint();
                self.song.key.root = (self.song.key.root + delta).rem_euclid(12);
                self.changed();
            }
            Target::Scale => {
                self.checkpoint();
                let n = SCALES.len() as i32;
                let i = SCALES
                    .iter()
                    .position(|(name, _)| *name == self.song.key.scale_name)
                    .unwrap_or(0) as i32;
                let (name, _) = SCALES[(i + delta).rem_euclid(n) as usize];
                if let Some((name, scale)) = scale_by_name(name) {
                    self.song.key.scale_name = name;
                    self.song.key.scale = scale;
                }
                self.changed();
            }
            Target::SceneRepeat(r) => {
                self.checkpoint();
                edit::ensure_rows(&mut self.song);
                if let Some(row) = self.song.rows.get_mut(*r) {
                    row.repeat = (row.repeat as i32 + delta).clamp(1, 64) as u32;
                }
                self.changed();
            }
            Target::Fader(t) => {
                let (t, v) = (
                    *t,
                    self.song
                        .insts
                        .get(*t)
                        .and_then(|i| i.opt("level"))
                        .unwrap_or(0.0),
                );
                self.set_knob(t, "level", v + delta as f32, -40.0, 12.0);
            }
            Target::MasterGain => {
                self.checkpoint();
                let v = (self.master_gain() + delta as f32).clamp(-24.0, 12.0);
                self.set_fx("master", "gain", format!("{v}"));
                self.changed();
            }
            Target::Knob { name, min, max } => {
                let unit = if matches!(*name, "oct" | "mono" | "tune") {
                    1.0
                } else {
                    (max - min) / 50.0
                };
                let v = self.knob_value(name).unwrap_or(*min);
                let (name, min, max, track) = (*name, *min, *max, self.track);
                let v = if sounds::is_ratio_knob(name) {
                    // Around fifty steps from end to end, as on the others.
                    v * (max / min).powf(delta as f32 / 50.0)
                } else {
                    v + delta as f32 * unit
                };
                self.set_knob(track, name, v, min, max);
            }
            Target::DuckBy => self.step_duck_by(delta),
            Target::Step { lane, bar, step } => {
                self.cursor = Cursor {
                    lane: *lane,
                    bar: *bar,
                    step: *step,
                };
                let drum = self.lane_is_drum(*lane);
                let n = self.song.key.scale.len() as i32;
                self.edit_step(|s| edit::nudge_step(s, delta, n, drum));
            }
            Target::Field(f) => {
                let f = *f;
                self.edit_step(|s| match f {
                    StepField::Velocity => {
                        let v = i32::from(s.vel.unwrap_or(100)) + delta * 5;
                        s.vel = Some(v.clamp(1, 127) as u8);
                    }
                    StepField::Chance => {
                        s.chance = (i32::from(s.chance) + delta * 10).clamp(10, 100) as u8
                    }
                    StepField::Ratchet => {
                        s.ratchet = (i32::from(s.ratchet) + delta).clamp(1, 8) as u8
                    }
                    StepField::Glide => s.glide = !s.glide,
                    StepField::Nudge => {
                        s.nudge = (i32::from(s.nudge) + delta * 5).clamp(-45, 45) as i8
                    }
                });
            }
            // Boxes keep the wheel from what they cover.
            Target::Overlay | Target::Inert => {}
            Target::OpenFile(_) => {
                let last = self.files.len().saturating_sub(1) as i32;
                self.file_at = (self.file_at as i32 - delta).clamp(0, last.max(0)) as usize;
            }
            Target::Browser
            | Target::Samples
            | Target::BrowserScroll(_)
            | Target::Sound(_)
            | Target::BrowserRole(_)
            | Target::Folder(_) => {
                self.browser_scroll = (self.browser_scroll as i32 - delta * 3).max(0) as usize;
            }
            Target::Nudge(inner, _) => return self.wheel_target(&inner.clone(), delta),
            Target::Detail | Target::LaneName(_) | Target::Roll { .. } => {
                self.scroll_x = (self.scroll_x as i32 - delta).max(0) as usize;
            }
            Target::Center | Target::Clip { .. } | Target::Track(_) => {
                self.track_scroll = (self.track_scroll as i32 - delta).max(0) as usize;
            }
            _ => return false,
        }
        true
    }

    // ── actions ──────────────────────────────────────────────────────────

    fn toggle_loop(&mut self) {
        self.loop_row = !self.loop_row;
        self.send(Cmd::Mode(if self.loop_row {
            PlayMode::Row
        } else {
            PlayMode::Song
        }));
        self.say(if self.loop_row {
            "looping the current section"
        } else {
            "playing the song through"
        });
    }

    fn add_track(&mut self, sound: usize) {
        let Some(sound) = self.sound_at(sound) else {
            return;
        };
        if self.song.insts.len() >= crate::engine::MAX_CHANNELS {
            self.say("the song is full: 32 tracks");
            return;
        }
        self.checkpoint();
        self.track = edit::add_track(&mut self.song, sound);
        self.changed();
        let name = self
            .song
            .insts
            .get(self.track)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        self.say(format!(
            "added track `{name}` — click an empty slot in a section to give it a clip"
        ));
    }

    fn swap_sound(&mut self) {
        let Some(sound) = self.sound_at(self.browser_sound) else {
            return;
        };
        if self.song.insts.is_empty() {
            return;
        }
        self.checkpoint();
        edit::set_sound(&mut self.song, self.track, sound);
        self.changed();
        let name = self
            .song
            .insts
            .get(self.track)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        self.say(format!("`{name}` now plays {}", sound.name));
    }

    fn add_bar(&mut self) {
        let lane = self.cursor.lane;
        let steps = (self.song.beats_per_bar * 4) as usize;
        if self
            .song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(lane))
            .is_none()
        {
            return;
        }
        self.checkpoint();
        if let Some(l) = self
            .song
            .patterns
            .get_mut(self.pattern)
            .and_then(|p| p.lanes.get_mut(lane))
        {
            let n = l.bars.last().map_or(steps, Vec::len);
            l.bars.push(vec![Step::rest(); n]);
        }
        self.changed();
    }

    fn drop_bar(&mut self) {
        let lane = self.cursor.lane;
        if self
            .song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(lane))
            .is_none_or(|l| l.bars.len() < 2)
        {
            self.say("a lane keeps at least one bar");
            return;
        }
        self.checkpoint();
        if let Some(l) = self
            .song
            .patterns
            .get_mut(self.pattern)
            .and_then(|p| p.lanes.get_mut(lane))
        {
            l.bars.pop();
        }
        self.changed();
    }

    /// Show the songs around this one.
    fn open_list(&mut self) {
        let dir = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        self.files = find_songs(dir);
        self.file_at = self
            .files
            .iter()
            .position(|f| f.path == self.path)
            .unwrap_or(0);
        self.file_armed = None;
        self.overlay = Overlay::Open;
    }

    /// Open a song from the list. Unsaved changes need a second click.
    fn open_file(&mut self, index: usize) {
        let Some(file) = self.files.get(index).cloned() else {
            return;
        };
        self.file_at = index;
        if self.dirty && self.file_armed != Some(index) {
            self.file_armed = Some(index);
            self.say("this song has unsaved changes: ctrl-s saves them, or choose again to open without saving");
            return;
        }
        let text = match std::fs::read_to_string(&file.path) {
            Ok(t) => t,
            Err(e) => {
                self.say(format!("cannot read {}: {e}", file.shown));
                return;
            }
        };
        let (song, mut diags) = parse(&text);
        let errors = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count();
        if errors > 0 {
            self.say(format!(
                "{} has {errors} errors and cannot be opened; `doinu check` lists them",
                file.shown
            ));
            return;
        }
        if self.playing {
            self.send(Cmd::Stop);
        }
        sounds::set_song_dir(
            file.path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        );
        self.set_samples(sounds::list_samples());
        diags.extend(lint(&song));
        self.song = song;
        self.path = file.path;
        self.stamp = modified(&self.path);
        self.last_written = text;
        self.undo.clear();
        self.redo.clear();
        (self.row, self.track, self.pattern, self.cursor) = (0, 0, 0, Cursor::default());
        (self.mutes, self.solo) = (0, None);
        self.apply_mutes();
        self.clamp();
        self.program = Arc::new(compile(&self.song));
        let program = Arc::clone(&self.program);
        self.send(Cmd::Load(program));
        self.diags = diags;
        self.dirty = false;
        self.file_armed = None;
        self.overlay = Overlay::None;
        self.arrived = Some(Instant::now());
        self.say(format!("opened {}", file.shown));
    }

    /// The notes an instrument is sounding right now: what the song plays
    /// at the playhead, and keys struck by hand a moment ago.
    pub fn sounding(&self, chan: usize) -> Vec<i32> {
        let mut out: Vec<i32> = self
            .key_hits
            .iter()
            .filter(|(c, _, at)| *c == chan && at.elapsed() < Duration::from_millis(350))
            .map(|(_, p, _)| *p)
            .collect();
        if self.playing
            && let Some(row) = self.program.rows.get(self.play_row)
        {
            let now = f64::from(self.play_beat);
            out.extend(
                row.events
                    .iter()
                    .take_while(|e| e.beat <= now)
                    .filter(|e| usize::from(e.chan) == chan && now < e.beat + f64::from(e.beats))
                    .map(|e| e.pitch as i32),
            );
        }
        out
    }

    /// The notes the step under the cursor holds, when it belongs to `chan`.
    pub fn cursor_notes(&self, chan: usize) -> Vec<i32> {
        let c = self.cursor;
        let Some(lane) = self
            .song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(c.lane))
        else {
            return Vec::new();
        };
        if self.song.inst(&lane.inst) != Some(chan) {
            return Vec::new();
        }
        let Some(step) = lane.bars.get(c.bar).and_then(|b| b.get(c.step)) else {
            return Vec::new();
        };
        let mut pitches = Vec::new();
        resolver(&self.song, chan, lane).cell(&step.cell, &self.song.key.tonic(), &mut pitches);
        pitches
    }

    /// A key of the on-screen piano: hear it, and while writing notes for
    /// this instrument, put it on the step under the cursor and move on.
    fn press_key(&mut self, pitch: i32) {
        let track = self.track;
        if self.song.insts.get(track).is_none() {
            return;
        }
        self.send(Cmd::Note {
            chan: track,
            pitch: pitch as f32,
            vel: 0.8,
            seconds: 0.4,
        });
        self.key_hits
            .retain(|(_, _, at)| at.elapsed() < Duration::from_millis(400));
        self.key_hits.push((track, pitch, Instant::now()));
        if self.view == View::Notes {
            self.write_key(pitch);
        }
    }

    /// Put a key on the step under the cursor and move on.
    fn write_key(&mut self, pitch: i32) {
        let track = self.track;
        let c = self.cursor;
        let Some(lane) = self
            .song
            .patterns
            .get(self.pattern)
            .and_then(|p| p.lanes.get(c.lane))
        else {
            return;
        };
        if self.song.inst(&lane.inst) != Some(track) || self.lane_is_drum_at(lane) {
            return;
        }
        let note = self.spell(track, lane, pitch);
        self.editing = true;
        if edit::step_mut(&mut self.song, self.pattern, c.lane, c.bar, c.step).is_none() {
            return;
        }
        self.checkpoint();
        if let Some(step) = edit::step_mut(&mut self.song, self.pattern, c.lane, c.bar, c.step) {
            step.cell = Cell::Notes(vec![note]);
        }
        self.changed();
        self.advance(1);
    }

    /// In the key a note is written as a degree, so the song still transposes.
    fn spell(&self, track: usize, lane: &crate::model::Lane, pitch: i32) -> Pitch {
        let res = resolver(&self.song, track, lane);
        let rel = pitch - res.base - self.song.key.root_offset() - res.transpose;
        let n = self.song.key.scale.len() as i32;
        (1..=n)
            .find(|d| self.song.key.degree(*d) == rel.rem_euclid(12))
            .map_or(Pitch::Abs(pitch - res.transpose), |degree| Pitch::Degree {
                degree,
                alter: 0,
                octave: rel.div_euclid(12),
            })
    }

    fn toggle_pad_rec(&mut self) {
        self.pad_rec = !self.pad_rec;
        self.say(if self.pad_rec {
            "recording: press play and hit the pads — each hit lands on the nearest step of the playing section"
        } else {
            "recording off: the pads only make sound"
        });
    }

    /// Strike a pad: sound its instrument and, when recording, write the
    /// hit into the playing section at the nearest step.
    fn hit_pad(&mut self, track: usize) {
        let Some(inst) = self.song.insts.get(track) else {
            return;
        };
        let drum =
            sounds::find(&inst.sound).is_none_or(|s| s.role.is_drum() || s.patch.is_unpitched());
        let pitch = if drum {
            60.0
        } else {
            (12 * (crate::compile::inst_octave(&self.song, track) + 1)
                + self.song.key.root_offset()) as f32
        };
        self.send(Cmd::Note {
            chan: track,
            pitch,
            vel: 0.85,
            seconds: 0.35,
        });
        if let Some(slot) = self.pad_hit.get_mut(track) {
            *slot = Some(Instant::now());
        }
        self.track = track;
        if !(self.pad_rec && self.playing) {
            return;
        }
        let (row, beat) = (
            self.play_row,
            self.audio
                .as_ref()
                .map_or(self.play_beat, |a| a.shared.heard_beat()),
        );
        self.checkpoint();
        let cell = if drum {
            Cell::Hit
        } else {
            Cell::Notes(vec![Pitch::Tone {
                index: 1,
                octave: 0,
            }])
        };
        self.record(track, row, beat, cell, None);
    }

    /// Write a hit or a note at the step nearest to `beat` of a section,
    /// making room for it when the instrument is not in that section yet.
    fn record(
        &mut self,
        track: usize,
        row: usize,
        beat: f32,
        cell: Cell,
        vel: Option<u8>,
    ) -> Option<Written> {
        let (pattern, lane) = edit::clip_at(&self.song, row, track).or_else(|| {
            let pattern = edit::create_clip(&mut self.song, row, track)?;
            Some((pattern, edit::add_lane(&mut self.song, pattern, track)?))
        })?;
        let bpb = self.song.beats_per_bar as f32;
        let l = (self.song.patterns.get_mut(pattern)).and_then(|p| p.lanes.get_mut(lane))?;
        let step = nearest_step(l, beat / bpb)?;
        let s = l.bars.iter_mut().flatten().nth(step)?;
        match (&mut s.cell, cell) {
            // Keys struck together are a chord, not the last of them.
            (Cell::Notes(there), Cell::Notes(new)) if vel.is_some() => {
                for n in new {
                    if !there.contains(&n) {
                        there.push(n);
                    }
                }
            }
            (_, cell) => *s = Step::new(cell),
        }
        if vel.is_some() {
            s.vel = vel;
        }
        self.changed();
        Some(Written {
            pattern,
            lane,
            step,
        })
    }

    // ── devices ──────────────────────────────────────────────────────────

    fn open_devices(&mut self) {
        if !self.headless {
            self.outputs = crate::devices::outputs();
            self.inputs = crate::live::inputs();
        }
        self.overlay = Overlay::Devices;
    }

    /// Take a new choice of devices into use and remember it.
    fn use_devices(&mut self, prefs: Prefs) {
        let sound = (&prefs.output, prefs.buffer) != (&self.prefs.output, self.prefs.buffer);
        self.prefs = prefs;
        if self.headless {
            return;
        }
        if let Some(Err(e)) = Prefs::path().map(|p| self.prefs.save(&p)) {
            self.say(format!("the choice is not remembered: {e}"));
        }
        self.keyboards = None;
        if sound || self.audio.is_none() {
            // Let go of the old device before asking for the new one.
            self.audio = None;
            match Audio::start(&self.prefs) {
                Ok(a) => {
                    self.say(format!("playing through {}", a.device));
                    self.audio = Some(a);
                    self.audio_error = None;
                    self.send(Cmd::Load(Arc::clone(&self.program)));
                    self.apply_mutes();
                }
                Err(e) => {
                    self.say(format!("no audio: {e:#}"));
                    self.audio_error = Some(format!("{e:#}"));
                }
            }
            self.playing = false;
        }
        self.connect_keyboards();
    }

    fn connect_keyboards(&mut self) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        if audio.fell_back {
            self.message = format!(
                "{} is not connected; playing through {}",
                self.prefs.output.as_deref().unwrap_or("the chosen device"),
                audio.device
            );
            self.message_at = Instant::now();
        }
        // A ring serves one set of keyboards; a new set needs a new one.
        let ring = match audio.live.take() {
            Some(r) => r,
            None => {
                let (tx, rx) = rtrb::RingBuffer::new(256);
                audio.send(Cmd::Keyboards(rx));
                tx
            }
        };
        let (tx, rx) = mpsc::channel();
        self.played = Some(rx);
        self.held.clear();
        self.keyboards = Some(Keyboards::open(
            &self.prefs,
            ring,
            &audio.shared,
            &self.target,
            tx,
        ));
    }

    /// The keyboards being listened to.
    pub fn listening(&self) -> Vec<&str> {
        self.keyboards.as_ref().map_or(Vec::new(), Keyboards::names)
    }

    fn poll_keyboards(&mut self) {
        self.target.store(self.track as u32, Ordering::Relaxed);
        let played: Vec<Played> = (self.played.as_ref())
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for p in played {
            self.played_note(p);
        }
    }

    /// A key of a MIDI keyboard moved: show it and, when recording or
    /// writing steps, put it in the song.
    fn played_note(&mut self, p: Played) {
        match p.note {
            LiveNote::On { chan, pitch, vel } => {
                self.key_hits
                    .retain(|(_, _, at)| at.elapsed() < Duration::from_millis(400));
                self.key_hits.push((chan, i32::from(pitch), Instant::now()));
                if let Some(slot) = self.pad_hit.get_mut(chan) {
                    *slot = Some(Instant::now());
                }
                let mut written = None;
                if self.pad_rec && self.playing {
                    // A chord is one thing to undo.
                    if self.held.is_empty() {
                        self.checkpoint();
                    }
                    let cell = self.written_as(chan, p.row, i32::from(pitch));
                    let vel = (vel * 127.0).round().clamp(1.0, 127.0) as u8;
                    written = self.record(chan, p.row, p.beat, cell, Some(vel));
                } else if self.editing && !self.playing && self.view == View::Notes {
                    self.write_key(i32::from(pitch));
                }
                self.held.push((pitch, chan, written));
            }
            LiveNote::Off { pitch, chan } => {
                let Some(i) = self.held.iter().position(|h| (h.0, h.1) == (pitch, chan)) else {
                    return;
                };
                if let (_, _, Some(w)) = self.held.remove(i) {
                    self.hold_until(w, p.beat);
                }
            }
        }
    }

    /// How a key is written for an instrument: a hit for a drum, a degree
    /// when it is in the song's key, else the note itself.
    fn written_as(&self, track: usize, row: usize, pitch: i32) -> Cell {
        let drum = (self.song.insts.get(track))
            .and_then(|i| sounds::find(&i.sound))
            .is_none_or(|s| s.patch.is_unpitched());
        if drum {
            return Cell::Hit;
        }
        let new = crate::model::Lane {
            inst: self.song.insts[track].name.clone(),
            bars: Vec::new(),
            opts: Vec::new(),
            line: 0,
        };
        let lane = edit::clip_at(&self.song, row, track)
            .and_then(|(p, l)| self.song.patterns.get(p)?.lanes.get(l))
            .unwrap_or(&new);
        Cell::Notes(vec![self.spell(track, lane, pitch)])
    }

    /// A key let go: the steps from its note to here hold it.
    fn hold_until(&mut self, w: Written, beat: f32) {
        let bpb = self.song.beats_per_bar as f32;
        let Some(l) = (self.song.patterns.get_mut(w.pattern)).and_then(|p| p.lanes.get_mut(w.lane))
        else {
            return;
        };
        let Some(end) = nearest_step(l, beat / bpb) else {
            return;
        };
        let steps = l.bars.iter().map(Vec::len).sum::<usize>();
        let mut at = (w.step + 1) % steps.max(1);
        let mut changed = false;
        while at != end && at != w.step {
            let Some(s) = l.bars.iter_mut().flatten().nth(at) else {
                break;
            };
            // Another note already starts here.
            if !matches!(s.cell, Cell::Rest | Cell::Hold) {
                break;
            }
            *s = Step::new(Cell::Hold);
            changed = true;
            at = (at + 1) % steps;
        }
        if changed {
            self.changed();
        }
    }

    /// Show a full-screen picture; keep the iris open when only the scene changes.
    fn set_scene(&mut self, scene: usize) {
        self.last_scene = scene;
        {
            // Opening the visuals lets them wander; picking one holds it.
            let mut st = self.viz_state.borrow_mut();
            st.pin(scene, self.viz.is_none());
        }
        let since = self.viz.map_or_else(Instant::now, |(_, at)| at);
        self.viz = Some((scene, since));
    }

    /// Click the tempo in time: after a few taps it follows your hand.
    fn tap(&mut self) {
        let now = Instant::now();
        if self
            .taps
            .last()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(2))
        {
            self.taps.clear();
        }
        self.taps.push(now);
        if self.taps.len() > 8 {
            self.taps.remove(0);
        }
        let n = self.taps.len();
        if n < 3 {
            self.say(format!(
                "tap the tempo: {} more click{} in time",
                3 - n,
                if n == 2 { "" } else { "s" }
            ));
            return;
        }
        let span = now.duration_since(self.taps[0]).as_secs_f32();
        let bpm = (60.0 * (n - 1) as f32 / span.max(0.05))
            .round()
            .clamp(20.0, 400.0);
        self.checkpoint();
        self.song.bpm = bpm;
        self.changed();
        self.say(format!(
            "tempo {bpm} from your taps — keep tapping to refine it"
        ));
    }

    fn scale_tempo(&mut self, double: bool) {
        let bpm = if double {
            self.song.bpm * 2.0
        } else {
            self.song.bpm / 2.0
        };
        if !(20.0..=400.0).contains(&bpm) {
            self.say("that would take the tempo outside 20 to 400");
            return;
        }
        self.checkpoint();
        self.song.bpm = bpm.round();
        self.changed();
        self.say(if double { "double time" } else { "half time" });
    }

    /// Steps in the bar under the cursor.
    pub fn grid_steps(&self) -> Option<usize> {
        let c = self.cursor;
        let lane = self.song.patterns.get(self.pattern)?.lanes.get(c.lane)?;
        lane.bars.get(c.bar).map(Vec::len)
    }

    /// Move the lane under the cursor to the next finer or coarser grid,
    /// snapping its notes.
    fn step_grid(&mut self, delta: i32) {
        let Some(now) = self.grid_steps() else {
            return;
        };
        let at = edit::GRIDS
            .iter()
            .position(|g| *g >= now)
            .unwrap_or(edit::GRIDS.len() - 1);
        let next = (at as i32 + delta.signum()).clamp(0, edit::GRIDS.len() as i32 - 1) as usize;
        let n = edit::GRIDS[next];
        if n == now {
            return;
        }
        self.checkpoint();
        let (pattern, lane) = (self.pattern, self.cursor.lane);
        let mut lost = 0;
        if let Some(l) = self
            .song
            .patterns
            .get_mut(pattern)
            .and_then(|p| p.lanes.get_mut(lane))
        {
            for bar in &mut l.bars {
                lost += edit::regrid(bar, n);
            }
        }
        self.cursor.step = self.cursor.step * n / now.max(1);
        self.changed();
        let kind = if n % 3 == 0 { " (triplets)" } else { "" };
        self.say(if lost == 0 {
            format!("{n} steps a bar{kind}: every note snapped to the new grid")
        } else {
            format!("{n} steps a bar{kind}: {lost} notes fell on taken steps and were dropped — ctrl-z brings them back")
        });
    }

    fn open_ask(&mut self) {
        if self.ai.is_some() {
            self.cancel_ai();
            return;
        }
        let text = std::mem::take(&mut self.last_ask);
        self.open_prompt(PromptKind::Ask, "Ask Claude", text);
    }

    fn cancel_ai(&mut self) {
        if let Some(job) = self.ai.take() {
            job.cancel.store(true, Ordering::Relaxed);
            self.say("stopped asking Claude — the song is as it was");
        }
    }

    /// Text arriving all at once, from the clipboard.
    fn paste(&mut self, text: &str) {
        if let Some(p) = &mut self.prompt {
            let room = p.limit().saturating_sub(p.text.chars().count());
            p.text
                .extend(text.chars().filter(|c| !c.is_control()).take(room));
            if p.kind == PromptKind::Search {
                self.filter.clone_from(&p.text);
            }
        }
    }

    /// Hand a request to Claude Code on its own thread.
    fn start_ai(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            self.say("type what you want to hear first — or click one of the ideas");
            self.open_prompt(PromptKind::Ask, "Ask Claude", String::new());
            return;
        }
        self.last_ask.clone_from(&text);
        if self.headless {
            self.say("asking Claude needs the real program");
            return;
        }
        let current = (!self.ask_new).then(|| write(&self.song));
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let req = ai::Request {
                prompt: text,
                polish: current.is_none(),
                current,
            };
            let stages = tx.clone();
            let result = ai::compose(&ai::ClaudeCode::from_env(), &req, &flag, &mut |stage| {
                stages.send(AiMsg::Stage(stage)).ok();
            });
            tx.send(AiMsg::Done(result)).ok();
        });
        self.ai = Some(AiJob {
            rx,
            cancel,
            started: Instant::now(),
            stage: ai::Stage::Writing {
                round: 1,
                fixing: 0,
            },
        });
        self.say("Claude is on it — keep playing; the song changes when the answer arrives");
    }

    /// Take whatever the composing thread has sent.
    fn poll_ai(&mut self) {
        let Some(job) = &mut self.ai else {
            return;
        };
        let mut done = None;
        loop {
            match job.rx.try_recv() {
                Ok(AiMsg::Stage(stage)) => job.stage = stage,
                Ok(AiMsg::Done(result)) => {
                    done = Some(result);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    done = Some(Err("the request stopped without an answer".into()));
                    break;
                }
            }
        }
        let Some(result) = done else {
            return;
        };
        let took = job.started.elapsed().as_secs();
        self.ai = None;
        match result {
            Ok(outcome) => {
                let (song, _) = parse(&outcome.source);
                self.checkpoint();
                self.song = song;
                self.last_ask.clear();
                self.row = 0;
                self.track = 0;
                self.pattern = 0;
                self.cursor = Cursor::default();
                self.editing = false;
                self.changed();
                self.sync_clip();
                self.arrived = Some(Instant::now());
                let open = match outcome.left.len() {
                    0 => String::new(),
                    n => format!(
                        " · {n} thing{} left to check",
                        if n == 1 { "" } else { "s" }
                    ),
                };
                self.say(format!(
                    "✦ {} ({took}s, {} draft{}){open} — space plays it, ctrl-z brings the old song back",
                    outcome.summary,
                    outcome.rounds,
                    if outcome.rounds == 1 { "" } else { "s" }
                ));
            }
            Err(e) if e == "cancelled" => {}
            Err(e) => self.say(format!("✦ {e}")),
        }
    }

    /// Write the mix, stems and MIDI beside the song, off the interface thread.
    fn export(&mut self) {
        if self.export.is_some() || self.headless {
            self.say("still exporting…");
            return;
        }
        let (tx, rx) = mpsc::channel();
        let song = self.song.clone();
        let dir = self.path.with_extension("export");
        std::thread::spawn(move || {
            let text = crate::export::export(&song, &dir, crate::bounce::Settings::default())
                .map_or_else(
                    |e| format!("export failed: {e}"),
                    |e| {
                        format!(
                            "exported the mix ({:.1} LUFS), {} stems and MIDI to {}",
                            e.bounce.master.loudness.integrated,
                            e.stems.len(),
                            dir.display()
                        )
                    },
                );
            tx.send(text).ok();
        });
        self.export = Some(rx);
        self.say("exporting the mix, a stem per instrument and MIDI…");
    }

    fn poll_export(&mut self) {
        let Some(rx) = &self.export else {
            return;
        };
        match rx.try_recv() {
            Ok(text) => {
                self.export = None;
                self.say(text);
            }
            Err(mpsc::TryRecvError::Disconnected) => self.export = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn undo(&mut self) {
        match self.undo.pop() {
            Some(prev) => {
                self.redo.push(std::mem::replace(&mut self.song, prev));
                self.changed();
                self.say("undone");
            }
            None => self.say("nothing to undo"),
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.song, next));
            self.changed();
            self.say("redone");
        }
    }

    fn delete_selection(&mut self) {
        if self.editing && self.view == View::Notes {
            self.set_cell(Cell::Rest);
        } else {
            self.remove_track();
        }
    }

    /// Asks once, then removes the selected track.
    fn remove_track(&mut self) {
        let armed = self
            .delete_armed
            .is_some_and(|(t, at)| t == self.track && at.elapsed() < Duration::from_secs(4));
        let name = self
            .song
            .insts
            .get(self.track)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        if name.is_empty() {
            return;
        }
        if !armed {
            self.delete_armed = Some((self.track, Instant::now()));
            self.say(format!("remove track `{name}` and all its clips? click remove (or press delete) again to confirm"));
            return;
        }
        self.delete_armed = None;
        self.checkpoint();
        edit::remove_track(&mut self.song, self.track);
        self.changed();
        self.sync_clip();
        self.say(format!("track `{name}` removed — undo brings it back"));
    }

    fn open_prompt(&mut self, kind: PromptKind, label: &str, text: String) {
        self.prompt = Some(Prompt {
            kind,
            label: label.to_string(),
            text,
        });
    }

    fn finish_prompt(&mut self, p: Prompt) {
        if p.kind == PromptKind::Ask {
            self.start_ai(p.text);
            return;
        }
        let text = p.text.trim().to_string();
        let valid = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !crate::parse::KEYWORDS.contains(&s)
        };
        match p.kind {
            PromptKind::Ask => {}
            PromptKind::Motion(knob) => self.set_motion(knob, &text),
            PromptKind::Search => {
                self.filter = text;
                self.browser_scroll = 0;
            }
            PromptKind::Title => {
                self.checkpoint();
                self.song.title = text;
                self.changed();
            }
            PromptKind::RenamePattern(i) => {
                if !valid(&text) || self.song.pattern(&text).is_some() {
                    self.say("a pattern name is letters, digits and `_`, and not already taken");
                    return;
                }
                let Some(old) = self.song.patterns.get(i).map(|p| p.name.clone()) else {
                    return;
                };
                self.checkpoint();
                self.song.patterns[i].name.clone_from(&text);
                for name in self.song.rows.iter_mut().flat_map(|r| {
                    r.patterns
                        .iter_mut()
                        .chain(&mut r.starts)
                        .chain(&mut r.ends)
                }) {
                    if *name == old {
                        name.clone_from(&text);
                    }
                }
                self.changed();
            }
            PromptKind::RenameScene(i) => {
                if !valid(&text) {
                    self.say("a section name is letters, digits and `_`");
                    return;
                }
                self.checkpoint();
                edit::ensure_rows(&mut self.song);
                if let Some(r) = self.song.rows.get_mut(i) {
                    r.name = text;
                }
                self.changed();
            }
            PromptKind::RenameTrack(i) => {
                if !valid(&text) || self.song.inst(&text).is_some() {
                    self.say("a track name is letters, digits and `_`, and not already taken");
                    return;
                }
                let Some(old) = self.song.insts.get(i).map(|x| x.name.clone()) else {
                    return;
                };
                self.checkpoint();
                self.song.insts[i].name.clone_from(&text);
                for lane in self.song.patterns.iter_mut().flat_map(|p| &mut p.lanes) {
                    if lane.inst == old {
                        lane.inst.clone_from(&text);
                    }
                }
                for m in self.song.rows.iter_mut().flat_map(|r| &mut r.mutes) {
                    if *m == old {
                        m.clone_from(&text);
                    }
                }
                for by in self
                    .song
                    .insts
                    .iter_mut()
                    .filter_map(|i| i.duck_by.as_mut())
                {
                    if *by == old {
                        by.clone_from(&text);
                    }
                }
                for s in self.song.rows.iter_mut().flat_map(|r| &mut r.sweeps) {
                    if s.inst == old {
                        s.inst.clone_from(&text);
                    }
                }
                self.changed();
            }
        }
    }

    // ── keyboard ─────────────────────────────────────────────────────────

    fn key(&mut self, k: KeyEvent) {
        if k.kind == KeyEventKind::Release {
            return;
        }
        if let Some(mut p) = self.prompt.take() {
            match k.code {
                KeyCode::Enter => self.finish_prompt(p),
                KeyCode::Esc => {
                    if p.kind == PromptKind::Search {
                        self.filter.clear();
                    }
                    if p.kind == PromptKind::Ask {
                        self.last_ask = p.text;
                    }
                }
                KeyCode::Backspace => {
                    p.text.pop();
                    self.keep_prompt(p);
                }
                KeyCode::Tab if p.kind == PromptKind::Ask => {
                    self.ask_new = !self.ask_new;
                    self.prompt = Some(p);
                }
                KeyCode::Char(c)
                    if p.text.chars().count() < p.limit()
                        && !k.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    p.text.push(c);
                    self.keep_prompt(p);
                }
                _ => self.prompt = Some(p),
            }
            return;
        }
        if self.overlay == Overlay::Open {
            let n = self.files.len();
            match k.code {
                KeyCode::Up | KeyCode::Char('k') if n > 0 => {
                    self.file_at = (self.file_at + n - 1) % n
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab if n > 0 => {
                    self.file_at = (self.file_at + 1) % n
                }
                KeyCode::Enter => self.open_file(self.file_at),
                KeyCode::Char('s') if k.modifiers.contains(KeyModifiers::CONTROL) => self.save(),
                KeyCode::Up | KeyCode::Down => {}
                _ => self.overlay = Overlay::None,
            }
            return;
        }
        if self.overlay != Overlay::None {
            self.overlay = Overlay::None;
            return;
        }
        if let Some((_, since)) = self.viz {
            let n = viz::SCENES.len();
            let scene = self.viz_state.borrow().shown();
            match k.code {
                KeyCode::Char(' ') => self.toggle_play(),
                KeyCode::Right | KeyCode::Down | KeyCode::Tab => self.set_scene((scene + 1) % n),
                KeyCode::Left | KeyCode::Up => self.set_scene((scene + n - 1) % n),
                KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < n => {
                    self.set_scene(c as usize - '1' as usize);
                }
                KeyCode::Char('0') => self.set_scene(9),
                KeyCode::Char('a') => {
                    let mut st = self.viz_state.borrow_mut();
                    let (at, auto) = (st.shown(), !st.auto);
                    st.pin(at, auto);
                }
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.should_quit = true
                }
                _ => {
                    self.viz = None;
                    let _ = since;
                }
            }
            return;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.view == View::Pads && !ctrl {
            match k.code {
                KeyCode::Char(c) => {
                    if let Some(i) = PAD_KEYS.find(c.to_ascii_lowercase()) {
                        self.hit_pad(i);
                        return;
                    }
                }
                KeyCode::Enter => {
                    self.toggle_pad_rec();
                    return;
                }
                KeyCode::Esc => {
                    self.view = View::Notes;
                    return;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Char('c') if ctrl => self.should_quit = true,
            KeyCode::Char('o') if ctrl => self.open_list(),
            KeyCode::Char('s') if ctrl => self.save(),
            KeyCode::Char('z') if ctrl => self.undo(),
            KeyCode::Char('y') if ctrl => self.redo(),
            KeyCode::Char('r') if ctrl => self.watch_file(true),
            KeyCode::Char('p') if ctrl => self.open_ask(),
            KeyCode::Char('e') if ctrl => self.export(),
            KeyCode::Char('a') if ctrl => self.open_devices(),
            KeyCode::Char('c') if !self.editing => self.open_ask(),
            KeyCode::Char('v') if !self.editing => self.set_scene(self.last_scene),
            KeyCode::Char('q') => {
                if !self.dirty
                    || self
                        .quit_armed
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                {
                    self.should_quit = true;
                } else {
                    self.quit_armed = Some(Instant::now());
                    self.say("unsaved changes — ctrl-s saves, q again quits without saving");
                }
            }
            KeyCode::Char(' ') => self.toggle_play(),
            KeyCode::Tab => {
                self.view = match self.view {
                    View::Notes => View::Mixer,
                    View::Mixer => View::Instrument,
                    View::Instrument => View::Strip,
                    View::Strip => View::Pads,
                    View::Pads => View::Notes,
                }
            }
            KeyCode::Char('?') | KeyCode::F(1) => self.overlay = Overlay::Help,
            KeyCode::Char('/') => {
                self.open_prompt(PromptKind::Search, "find a sound", self.filter.clone())
            }
            KeyCode::Char('b') => self.browser_open = !self.browser_open,
            KeyCode::Char('w') if !self.editing => self.overlay = Overlay::Welcome,
            KeyCode::Char('l') => self.toggle_loop(),
            KeyCode::Char('t') => {
                self.open_prompt(PromptKind::Title, "song title", self.song.title.clone())
            }
            KeyCode::Delete | KeyCode::Backspace => self.delete_selection(),
            _ if self.editing && self.view == View::Notes => self.pattern_key(k),
            _ => self.session_key(k),
        }
    }

    fn keep_prompt(&mut self, p: Prompt) {
        if p.kind == PromptKind::Search {
            // Filter as you type.
            self.filter.clone_from(&p.text);
            self.browser_scroll = 0;
        }
        self.prompt = Some(p);
    }

    fn session_key(&mut self, k: KeyEvent) {
        let rows = self.song.effective_rows().len();
        let before = (self.row, self.track);
        match k.code {
            KeyCode::Left => self.select_track(self.track.saturating_sub(1)),
            KeyCode::Right => self.select_track(self.track + 1),
            KeyCode::Up => self.row = self.row.saturating_sub(1),
            KeyCode::Down => self.row = (self.row + 1).min(rows.saturating_sub(1)),
            KeyCode::Enter => self.open_clip(self.row, self.track),
            KeyCode::Char('p') => self.launch(self.row),
            KeyCode::Char('m') => {
                self.solo = None;
                self.mutes ^= 1 << self.track;
                self.apply_mutes();
            }
            KeyCode::Char('s') => {
                self.solo = if self.solo == Some(self.track) {
                    None
                } else {
                    Some(self.track)
                };
                self.apply_mutes();
            }
            KeyCode::Char('x') => {
                self.checkpoint();
                edit::toggle_row_mute(&mut self.song, self.row, self.track);
                self.changed();
            }
            KeyCode::Char('d') => {
                self.checkpoint();
                if let Some(r) = edit::duplicate_row(&mut self.song, self.row) {
                    self.row = r;
                }
                self.changed();
            }
            KeyCode::Char('a') => self.add_track(self.browser_sound),
            KeyCode::Char('+' | '=') => {
                self.wheel_target(&Target::Bpm, 1);
            }
            KeyCode::Char('-') => {
                self.wheel_target(&Target::Bpm, -1);
            }
            _ => {}
        }
        if before != (self.row, self.track) {
            self.sync_clip();
        }
    }

    fn pattern_key(&mut self, k: KeyEvent) {
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let lanes = self
            .song
            .patterns
            .get(self.pattern)
            .map_or(0, |p| p.lanes.len());
        let drum = self.lane_is_drum(self.cursor.lane);
        let n = self.song.key.scale.len() as i32;
        match k.code {
            KeyCode::Left => self.advance(-1),
            KeyCode::Right => self.advance(1),
            KeyCode::Up if shift => self.edit_step(|s| edit::nudge_step(s, 1, n, drum)),
            KeyCode::Down if shift => self.edit_step(|s| edit::nudge_step(s, -1, n, drum)),
            KeyCode::Up => {
                self.cursor.lane = self.cursor.lane.saturating_sub(1);
                self.clamp();
            }
            KeyCode::Down => {
                self.cursor.lane = (self.cursor.lane + 1).min(lanes.saturating_sub(1));
                self.clamp();
            }
            KeyCode::Enter => self.audition_step(),
            KeyCode::Esc => self.editing = false,
            KeyCode::Char('x') => {
                self.set_cell(Cell::Hit);
                self.advance(1);
            }
            KeyCode::Char('X') => {
                self.edit_step(|s| {
                    *s = Step::new(Cell::Hit);
                    s.vel = Some(127);
                });
                self.advance(1);
            }
            KeyCode::Char('o') => {
                self.edit_step(|s| {
                    *s = Step::new(Cell::Hit);
                    s.vel = Some(55);
                });
                self.advance(1);
            }
            KeyCode::Char('.') => {
                self.set_cell(Cell::Rest);
                self.advance(1);
            }
            KeyCode::Char('_') => {
                self.set_cell(Cell::Hold);
                self.advance(1);
            }
            KeyCode::Char('@') => {
                self.set_cell(Cell::Chord(None));
                self.advance(1);
            }
            KeyCode::Char(c @ '1'..='7') => {
                let degree = c as i32 - '0' as i32;
                self.set_cell(Cell::Notes(vec![Pitch::Degree {
                    degree,
                    alter: 0,
                    octave: 0,
                }]));
                self.advance(1);
            }
            KeyCode::Char('\'') => self.edit_step(|s| edit::nudge_step(s, n, n, drum)),
            KeyCode::Char(',') => self.edit_step(|s| edit::nudge_step(s, -n, n, drum)),
            KeyCode::Char('+' | '=') => self.edit_step(|s| edit::nudge_step(s, 1, n, drum)),
            KeyCode::Char('-') => self.edit_step(|s| edit::nudge_step(s, -1, n, drum)),
            KeyCode::Char('!') => {
                self.edit_step(|s| s.vel = if s.vel == Some(127) { None } else { Some(127) })
            }
            KeyCode::Char('~') => self.edit_step(|s| s.glide = !s.glide),
            KeyCode::Char('c') => self.edit_step(|s| {
                s.chance = match s.chance {
                    100 => 75,
                    75 => 50,
                    50 => 25,
                    _ => 100,
                };
            }),
            KeyCode::Char('r') => {
                self.edit_step(|s| s.ratchet = if s.ratchet >= 4 { 1 } else { s.ratchet + 1 })
            }
            KeyCode::Char('[' | ']') => {
                let double = k.code == KeyCode::Char(']');
                let c = self.cursor;
                let exists = self
                    .song
                    .patterns
                    .get(self.pattern)
                    .and_then(|p| p.lanes.get(c.lane))
                    .and_then(|l| l.bars.get(c.bar))
                    .is_some();
                if !exists {
                    return;
                }
                self.checkpoint();
                if let Some(bar) = self
                    .song
                    .patterns
                    .get_mut(self.pattern)
                    .and_then(|p| p.lanes.get_mut(c.lane))
                    .and_then(|l| l.bars.get_mut(c.bar))
                {
                    edit::resize_bar(bar, double, drum);
                }
                self.changed();
            }
            KeyCode::Char('n') => self.add_bar(),
            KeyCode::Char('N') => self.drop_bar(),
            KeyCode::PageDown => {
                self.pattern = (self.pattern + 1).min(self.song.patterns.len().saturating_sub(1));
                self.cursor = Cursor::default();
            }
            KeyCode::PageUp => {
                self.pattern = self.pattern.saturating_sub(1);
                self.cursor = Cursor::default();
            }
            _ => {}
        }
    }

    /// Read what the audio thread published since the last frame.
    fn poll_audio(&mut self) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        audio.collect();
        let shared = Arc::clone(&audio.shared);
        self.playing = shared.playing.load(Ordering::Relaxed);
        self.play_row = shared.row.load(Ordering::Relaxed) as usize;
        self.play_beat = shared.beat();
        self.voices = shared.voices.load(Ordering::Relaxed);
        self.limiter = shared.limiter_gain();
        for (i, m) in self.meters.iter_mut().enumerate() {
            let peak = shared.take_chan_peak(i);
            *m = peak.max(*m * 0.82);
            self.holds[i] = peak.max(self.holds[i] * 0.97);
        }
        self.reduction = shared.chan_reduction(self.track);
        let (l, r) = shared.take_master_peak();
        self.master = (l.max(self.master.0 * 0.85), r.max(self.master.1 * 0.85));
        shared.scope(&mut self.scope);
        if shared.take_lost() {
            // Unplugged: carry on with whatever there is now.
            self.audio = None;
            self.use_devices(self.prefs.clone());
        }
    }
}

/// Where a knob's slider stands, 0..1, for a value.
fn knob_place(name: &str, value: f32, min: f32, max: f32) -> f32 {
    if max <= min {
        0.0
    } else if sounds::is_ratio_knob(name) {
        ((value / min).ln() / (max / min).ln()).clamp(0.0, 1.0)
    } else {
        ((value - min) / (max - min)).clamp(0.0, 1.0)
    }
}

/// The value a knob has with its slider at `t`.
fn knob_at(name: &str, t: f32, min: f32, max: f32) -> f32 {
    if sounds::is_ratio_knob(name) {
        min * (max / min).powf(t)
    } else {
        min + t * (max - min)
    }
}

/// The step of a lane nearest to a time in bars, counted through the lane.
/// Past the last step's middle is the first step again: the lane loops.
fn nearest_step(lane: &crate::model::Lane, bars: f32) -> Option<usize> {
    let count = lane.bars.len();
    if count == 0 {
        return None;
    }
    let at = bars.rem_euclid(count as f32);
    let bar = (at as usize).min(count - 1);
    let steps = lane.bars[bar].len();
    let before: usize = lane.bars[..bar].iter().map(Vec::len).sum();
    let total: usize = lane.bars.iter().map(Vec::len).sum();
    (total > 0).then(|| (before + (at.fract() * steps as f32).round() as usize) % total)
}

fn modified(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Open the tracker on a file, creating it from a starter song if it is new.
pub fn run(file: Option<PathBuf>) -> Result<i32> {
    // A folder, or no file at all, starts on the list of songs found there.
    let folder = match &file {
        None => Some(PathBuf::from(".")),
        Some(f) if f.is_dir() => Some(f.clone()),
        Some(_) => None,
    };
    let found = folder.as_deref().map(find_songs).unwrap_or_default();
    let path = match (&folder, found.first()) {
        (Some(_), Some(first)) => first.path.clone(),
        (Some(dir), None) => dir.join("untitled.doinu"),
        (None, _) => file.unwrap_or_default(),
    };
    let exists = path.exists();
    let source = if exists {
        std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?
    } else {
        STARTER.to_string()
    };
    let mut app = App::new(path, &source, true);
    app.dirty = !exists;
    if found.len() > 1 {
        app.open_list();
    }
    // On a narrow terminal the song matters more than the sound list.
    if ratatui::crossterm::terminal::size().is_ok_and(|(w, _)| w < 110) {
        app.browser_open = false;
    }

    let mut terminal = ratatui::init();
    // The interface is built for the mouse; if capture is refused it still
    // works from the keyboard.
    drop(execute!(
        std::io::stdout(),
        EnableMouseCapture,
        EnableBracketedPaste
    ));
    let result = main_loop(&mut terminal, &mut app);
    drop(execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    ));
    ratatui::restore();
    result.map(|()| 0)
}

fn main_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let mut last_watch = Instant::now();
    while !app.should_quit {
        app.poll_audio();
        app.poll_keyboards();
        app.poll_ai();
        app.poll_export();
        if last_watch.elapsed() > Duration::from_millis(300) {
            last_watch = Instant::now();
            app.watch_file(false);
        }
        let mut hits = std::mem::take(&mut app.hits);
        hits.clear();
        terminal.draw(|f| draw::draw(app, f, &mut hits))?;
        app.hits = hits;

        // About thirty frames a second while idle, sooner when there is input.
        if event::poll(Duration::from_millis(33))? {
            loop {
                match event::read()? {
                    Event::Key(k) => app.key(k),
                    Event::Mouse(m) => app.mouse(m),
                    Event::Paste(text) => app.paste(&text),
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        let mut hits = Vec::new();
        terminal.draw(|f| draw::draw(app, f, &mut hits)).unwrap();
        app.hits = hits;
        let buf = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn both_views_draw_at_any_size() {
        for (w, h) in [
            (40, 10),
            (70, 20),
            (83, 24),
            (100, 30),
            (160, 48),
            (240, 70),
        ] {
            let mut app = App::new(
                PathBuf::from("/nonexistent/x.doinu"),
                crate::cli::style_source("lofi").unwrap(),
                false,
            );
            let old = Instant::now()
                .checked_sub(Duration::from_secs(5))
                .unwrap_or_else(Instant::now);
            (app.row, app.track) = (1, 3);
            app.sync_clip();
            for view in [
                View::Notes,
                View::Mixer,
                View::Instrument,
                View::Strip,
                View::Pads,
            ] {
                app.view = view;
                screen(&mut app, w, h);
                app.view_seen.set((view, old));
            }
            app.view = View::Notes;
            app.view_seen.set((View::Notes, old));
            let session = screen(&mut app, w, h);
            app.view = View::Mixer;
            app.view_seen.set((View::Mixer, old));
            let mixer = screen(&mut app, w, h);
            app.view = View::Strip;
            app.view_seen.set((View::Strip, old));
            for (k, v) in [
                ("eqlow", -6.0),
                ("eqmid", 9.0),
                ("eqhigh", 4.0),
                ("comp", -20.0),
            ] {
                app.song.set_inst_opt(3, k, v);
            }
            app.reduction = 5.0;
            let strip = screen(&mut app, w, h);
            if h >= 48 {
                assert!(
                    strip.contains("eqmid") && strip.contains("-5.0 dB"),
                    "{strip}"
                );
                assert!(strip.contains("ducked by"), "{strip}");
            }
            if let Ok(dir) = std::env::var("DOINU_SCREENS") {
                std::fs::write(format!("{dir}/strip-{w}x{h}.txt"), &strip).unwrap();
            }
            app.view = View::Instrument;
            app.view_seen.set((View::Instrument, old));
            let pattern = format!("{mixer}\n\n{}", screen(&mut app, w, h));
            if w >= 100 && h >= 30 {
                assert!(
                    session.contains("SONG")
                        && session.contains("SOUNDS")
                        && session.contains("Notes"),
                    "{session}"
                );
                assert!(
                    pattern.contains("Mute") && pattern.contains("Change sound"),
                    "{pattern}"
                );
            }
            if let Ok(dir) = std::env::var("DOINU_SCREENS") {
                std::fs::write(format!("{dir}/session-{w}x{h}.txt"), &session).unwrap();
                std::fs::write(format!("{dir}/pattern-{w}x{h}.txt"), &pattern).unwrap();
            }
        }
    }

    /// Click, right-click and scroll every control there is, in both views,
    /// and require that the song is still one the parser accepts.
    #[test]
    fn every_control_survives_being_used() {
        for view in [
            View::Notes,
            View::Mixer,
            View::Instrument,
            View::Strip,
            View::Pads,
        ] {
            let mut app = App::new(PathBuf::from("/nonexistent/x.doinu"), STARTER, false);
            app.view = view;
            screen(&mut app, 150, 44);
            let count = app.hits.len();
            assert!(count > 60, "only {count} controls");
            app.view_seen.set((
                view,
                Instant::now()
                    .checked_sub(Duration::from_secs(5))
                    .unwrap_or_else(Instant::now),
            ));
            for i in 0..count {
                app.view = view;
                app.overlay = Overlay::None;
                app.prompt = None;
                screen(&mut app, 150, 44);
                let Some(h) = app.hits.get(i).cloned() else {
                    continue;
                };
                let (x, y) = (h.rect.x + h.rect.width / 2, h.rect.y + h.rect.height / 2);
                for kind in [
                    MouseEventKind::Down(MouseButton::Left),
                    MouseEventKind::Drag(MouseButton::Left),
                    MouseEventKind::Up(MouseButton::Left),
                    MouseEventKind::ScrollUp,
                    MouseEventKind::ScrollDown,
                    MouseEventKind::Down(MouseButton::Right),
                    MouseEventKind::Down(MouseButton::Left),
                ] {
                    app.mouse(mouse(kind, x, y));
                    screen(&mut app, 150, 44);
                }
                let text = write(&app.song);
                let (_, diags) = parse(&text);
                let errors: Vec<&Diag> = diags
                    .iter()
                    .filter(|d| d.severity == Severity::Error)
                    .collect();
                assert!(
                    errors.is_empty(),
                    "after {:?}: {errors:?}\n{text}",
                    h.target
                );
            }
        }
    }

    fn outcome(source: &str) -> ai::Outcome {
        ai::Outcome {
            source: source.to_string(),
            summary: "a chiptune".into(),
            rounds: 2,
            left: Vec::new(),
        }
    }

    #[test]
    fn the_ask_box_opens_takes_an_idea_and_keeps_the_words() {
        let mut app = App::new(PathBuf::from("x.doinu"), STARTER, false);
        app.overlay = Overlay::None;
        app.key(KeyEvent::from(KeyCode::Char('c')));
        let shown = screen(&mut app, 120, 40);
        assert!(
            shown.contains("Ask Claude") && shown.contains("Compose"),
            "{shown}"
        );
        if let Ok(dir) = std::env::var("DOINU_SCREENS") {
            std::fs::write(format!("{dir}/ask-120x40.txt"), &shown).unwrap();
        }
        // Switch to a new song and click its first idea.
        for target in [Target::AskMode(true), Target::AskExample(0)] {
            let hit = app
                .hits
                .iter()
                .rev()
                .find(|h| h.target == target)
                .cloned()
                .unwrap();
            app.mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                hit.rect.x,
                hit.rect.y,
            ));
            screen(&mut app, 120, 40);
        }
        assert_eq!(
            app.prompt.as_ref().map(|p| p.text.as_str()),
            Some(ASK_NEW[0])
        );
        app.paste(" with\nrain");
        app.key(KeyEvent::from(KeyCode::Esc));
        assert!(app.prompt.is_none());
        app.key(KeyEvent::from(KeyCode::Char('c')));
        assert_eq!(
            app.prompt.as_ref().map(|p| p.text.clone()),
            Some(format!("{} withrain", ASK_NEW[0]))
        );
        // Small windows still fit the box.
        for (w, h) in [(70, 20), (83, 24)] {
            assert!(screen(&mut app, w, h).contains("Compose"));
        }
    }

    #[test]
    fn claudes_song_replaces_this_one_and_undo_brings_it_back() {
        let mut app = App::new(PathBuf::from("x.doinu"), STARTER, false);
        let before = app.song.title.clone();
        let (tx, rx) = mpsc::channel();
        app.ai = Some(AiJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            stage: ai::Stage::Writing {
                round: 1,
                fixing: 0,
            },
        });
        tx.send(AiMsg::Stage(ai::Stage::Checking { round: 2 }))
            .unwrap();
        app.poll_ai();
        assert_eq!(
            app.ai.as_ref().map(|j| j.stage.clone()),
            Some(ai::Stage::Checking { round: 2 })
        );
        assert!(
            screen(&mut app, 120, 40).contains("stop"),
            "the button offers to stop"
        );
        tx.send(AiMsg::Done(Ok(outcome(
            crate::cli::style_source("chiptune").unwrap(),
        ))))
        .unwrap();
        app.poll_ai();
        assert!(app.ai.is_none());
        assert_ne!(app.song.title, before);
        assert!(app.message.contains("a chiptune"), "{}", app.message);
        screen(&mut app, 120, 40);
        app.undo();
        assert_eq!(app.song.title, before);
        // A failure leaves the song alone and says why.
        let (tx, rx) = mpsc::channel();
        app.ai = Some(AiJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            stage: ai::Stage::Writing {
                round: 1,
                fixing: 0,
            },
        });
        tx.send(AiMsg::Done(Err("Claude Code failed: not signed in".into())))
            .unwrap();
        app.poll_ai();
        assert_eq!(app.song.title, before);
        assert!(app.message.contains("not signed in"));
    }

    #[test]
    fn the_grid_button_requantizes_and_tempo_follows_taps() {
        let src = "bpm 100\nkey C minor\ninst b bass.sub\npattern a\n  b 1 _ . 3 . . 5 _\nsong\n  one: a\n";
        let mut app = App::new(PathBuf::from("x.doinu"), src, false);
        assert_eq!(app.grid_steps(), Some(8));
        app.wheel_target(&Target::Grid, 1);
        assert_eq!(app.grid_steps(), Some(12));
        app.wheel_target(&Target::Grid, 1);
        assert_eq!(app.grid_steps(), Some(16));
        app.wheel_target(&Target::Grid, -1);
        app.wheel_target(&Target::Grid, -1);
        let text = write(&app.song);
        let lane = text
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .find(|l| l.starts_with("b "));
        assert_eq!(
            lane.as_deref(),
            Some("b 1 _ . 3 . . 5 _"),
            "there and back: {text}"
        );

        app.wheel_target(&Target::SectionBpm, 1);
        assert_eq!(app.song.rows[0].bpm, Some(101.0));
        assert!(write(&app.song).contains("bpm=101"));
        app.right_click(&Target::SectionBpm);
        assert_eq!(app.song.rows[0].bpm, None);

        app.scale_tempo(false);
        assert_eq!(app.song.bpm, 50.0);
        let now = Instant::now();
        app.taps = (0..3)
            .rev()
            .filter_map(|i| now.checked_sub(Duration::from_millis(500 * (i + 1))))
            .collect();
        app.tap();
        assert!((app.song.bpm - 120.0).abs() <= 2.0, "{}", app.song.bpm);
    }

    #[test]
    fn a_wav_beside_the_song_becomes_a_track() {
        let dir = std::env::temp_dir().join(format!("doinu-tui-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("samples")).unwrap();
        let tone: Vec<f32> = (0..9600)
            .flat_map(|i| [(i as f32 * 0.06).sin() * 0.5; 2])
            .collect();
        crate::wav::write_wav(
            &dir.join("samples/My Loop.wav"),
            &tone,
            48000,
            crate::wav::Depth::Pcm16,
        )
        .unwrap();
        crate::wav::write_wav(
            &dir.join("samples/808-clap.wav"),
            &tone,
            48000,
            crate::wav::Depth::Pcm16,
        )
        .unwrap();
        let mut app = App::new(dir.join("song.doinu"), STARTER, false);
        // A name with a space cannot be written in a song, so it is not offered.
        assert!(
            !app.samples.iter().any(|f| f.contains(' ')),
            "{:?}",
            app.samples
        );
        let at = app
            .samples
            .iter()
            .position(|f| f == "808-clap.wav")
            .expect("the clap is offered");
        let index = sounds::library().len() + at;
        app.audition_sound(index);
        app.add_track(index);
        let inst = app.song.insts.last().unwrap().clone();
        assert_eq!(inst.sound, "sample:808-clap.wav");
        let text = write(&app.song);
        let (_, diags) = parse(&text);
        assert!(
            diags.iter().all(|d| d.severity != Severity::Error),
            "{diags:?}\n{text}"
        );
        app.track = app.song.insts.len() - 1;
        app.view = View::Instrument;
        let shown = screen(&mut app, 120, 44);
        if let Ok(dir) = std::env::var("DOINU_SCREENS") {
            std::fs::write(format!("{dir}/sample-120x44.txt"), &shown).unwrap();
        }
        assert!(
            shown.contains("YOUR SAMPLES") && shown.contains("plays 0–100%"),
            "{shown}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_visuals_fill_the_window_and_step_aside() {
        use ratatui::style::Color;
        let mut app = App::new(
            PathBuf::from("x.doinu"),
            crate::cli::style_source("house").unwrap(),
            false,
        );
        app.overlay = Overlay::None;
        app.key(KeyEvent::from(KeyCode::Char('v')));
        assert!(app.viz.is_some());
        // Something to react to: a few instruments sounding and a waveform.
        for (i, m) in app.meters.iter_mut().enumerate() {
            *m = [0.5, 0.1, 0.3, 0.0, 0.25, 0.4][i % 6];
        }
        app.master = (0.4, 0.4);
        for (i, v) in app.scope.iter_mut().enumerate() {
            *v = (i as f32 * 0.21).sin() * 0.6 + (i as f32 * 0.05).sin() * 0.3;
        }
        (app.playing, app.play_beat) = (true, 2.2);
        let old = Instant::now()
            .checked_sub(Duration::from_secs(9))
            .unwrap_or_else(Instant::now);
        // The pointer rests, so no buttons cover the picture.
        app.hover_at = old;
        for scene in 0..viz::SCENES.len() {
            app.viz = Some((scene, old));
            app.viz_state.borrow_mut().pin(scene, false);
            let (w, h) = (160u16, 50u16);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            let mut hits = Vec::new();
            // The picture builds up over frames, so let it run for a while.
            for _ in 0..70 {
                app.play_beat += 0.07;
                // A kick on the beat, a snare on every other, hats between.
                let part = app.play_beat.fract();
                let bar = app.play_beat as usize % 2;
                app.meters[0] = if part < 0.2 { 0.6 } else { 0.02 };
                app.meters[1] = if bar == 1 && part < 0.2 { 0.5 } else { 0.0 };
                app.meters[2] = if (0.5..0.6).contains(&part) { 0.3 } else { 0.0 };
                for (i, v) in app.scope.iter_mut().enumerate() {
                    *v = (i as f32 * 0.21 + app.play_beat * 5.0).sin() * 0.6;
                }
                hits.clear();
                terminal.draw(|f| draw::draw(&app, f, &mut hits)).unwrap();
            }
            let buf = terminal.backend().buffer();
            let mut ppm = format!("P3\n{w} {}\n255\n", h * 2);
            let mut colours = std::collections::HashSet::new();
            for half in 0..h * 2 {
                for x in 0..w {
                    let cell = &buf[(x, half / 2)];
                    assert_eq!(cell.symbol(), "▀", "scene {scene} left a gap at {x},{half}");
                    let c = if half % 2 == 0 { cell.fg } else { cell.bg };
                    let Color::Rgb(r, g, b) = c else {
                        panic!("not a colour: {c:?}")
                    };
                    colours.insert((r / 16, g / 16, b / 16));
                    ppm.push_str(&format!("{r} {g} {b} "));
                }
                ppm.push('\n');
            }
            assert!(
                colours.len() > 25,
                "scene {scene} is nearly one colour: {}",
                colours.len()
            );
            if let Ok(dir) = std::env::var("DOINU_SCREENS") {
                std::fs::write(format!("{dir}/viz-{}.ppm", viz::SCENES[scene]), ppm).unwrap();
            }
        }
        // A click moves on to the next picture; escape gives the tracker back.
        app.viz = Some((0, old));
        app.viz_state.borrow_mut().pin(0, false);
        screen(&mut app, 120, 40);
        app.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 5, 5));
        assert_eq!(app.viz.map(|v| v.0), Some(1));
        app.key(KeyEvent::from(KeyCode::Esc));
        assert!(app.viz.is_none());
        assert!(screen(&mut app, 120, 40).contains("SONG"));
    }

    #[test]
    fn another_song_opens_from_the_list() {
        let dir = std::env::temp_dir().join(format!("doinu-open-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("ep")).unwrap();
        let song = |title: &str, bpm: u32| {
            format!(
                "title {title}\nbpm {bpm}\nkey D minor\ninst kick kick.909\npattern a\n  kick x... x... x... x...\nsong\n  one: a\n"
            )
        };
        std::fs::write(dir.join("one.doinu"), song("First", 100)).unwrap();
        std::fs::write(dir.join("ep/two.doinu"), song("Second", 84)).unwrap();
        std::fs::write(dir.join("broken.doinu"), "inst k kick.nope\n").unwrap();
        let mut app = App::new(dir.join("one.doinu"), &song("First", 100), false);
        app.overlay = Overlay::None;
        app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        let shown = screen(&mut app, 120, 40);
        assert!(
            shown.contains("Second") && shown.contains("84 bpm · D minor"),
            "{shown}"
        );
        let two = app.files.iter().position(|f| f.title == "Second").unwrap();
        let broken = app
            .files
            .iter()
            .position(|f| f.shown == "broken.doinu")
            .unwrap();
        // A song with errors stays shut and says why.
        app.open_file(broken);
        assert_eq!(app.song.title, "First");
        assert!(app.message.contains("errors"), "{}", app.message);
        // Unsaved changes are not dropped by one click.
        app.dirty = true;
        app.open_file(two);
        assert_eq!(app.song.title, "First");
        screen(&mut app, 120, 40);
        let hit = (app.hits.iter().rev())
            .find(|h| h.target == Target::OpenFile(two))
            .cloned()
            .unwrap();
        app.mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            hit.rect.x,
            hit.rect.y,
        ));
        assert_eq!(app.song.title, "Second");
        assert!(!app.dirty && app.overlay == Overlay::None && app.path.ends_with("ep/two.doinu"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_piano_shows_and_writes_notes() {
        let src = "bpm 120\nkey C major\ninst keys keys.rhodes oct=4\npattern a\n  keys 1 . . . 5 . . .\nsong\n  one: a\n";
        let mut app = App::new(PathBuf::from("x.doinu"), src, false);
        app.overlay = Overlay::None;
        // Let the panel finish sliding in.
        let old = Instant::now()
            .checked_sub(Duration::from_secs(9))
            .unwrap_or_else(Instant::now);
        app.view_seen.set((View::Notes, old));
        let shown = screen(&mut app, 130, 46);
        assert!(shown.contains("C4"), "the keyboard is labelled: {shown}");
        // While it plays, the key of the sounding note is reported.
        (app.playing, app.play_row, app.play_beat) = (true, 0, 0.2);
        assert_eq!(app.sounding(0), vec![60]);
        app.play_beat = 2.1;
        assert_eq!(app.sounding(0), vec![67]);
        app.playing = false;
        // Clicking keys writes them on the step under the cursor and moves on.
        app.cursor = Cursor {
            lane: 0,
            bar: 0,
            step: 1,
        };
        let key = |app: &App, pitch: i32| {
            app.hits
                .iter()
                .rev()
                .find(|h| h.target == Target::Key(pitch))
                .map(|h| h.rect)
                .expect("a key")
        };
        for pitch in [64, 61] {
            screen(&mut app, 130, 46);
            let at = key(&app, pitch);
            // The foot of a white key is clear of the black ones.
            let y = if pitch == 64 {
                at.y + at.height - 1
            } else {
                at.y
            };
            app.mouse(mouse(MouseEventKind::Down(MouseButton::Left), at.x + 1, y));
        }
        let line = write(&app.song);
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(line.contains("keys 1 3 C#4 . 5"), "{line}");
        // The lane tools act on the whole line.
        let flat = |app: &App| {
            write(&app.song)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        app.act(Act::Lane(edit::LaneTool::OctaveUp));
        assert!(flat(&app).contains("keys 1' 3' C#5 . 5'"), "{}", flat(&app));
        app.act(Act::Lane(edit::LaneTool::Reverse));
        assert!(
            flat(&app).contains(". . . 5' . C#5 3' 1'"),
            "{}",
            flat(&app)
        );
    }

    #[test]
    fn pads_play_and_record_onto_the_grid() {
        let src = "bpm 120\nkey C minor\ninst kick kick.909\ninst bass bass.sub\npattern a\n  kick x... .... .... ....\nsong\n  one: a\n";
        let mut app = App::new(PathBuf::from("x.doinu"), src, false);
        app.overlay = Overlay::None;
        app.view = View::Pads;
        let shown = screen(&mut app, 120, 40);
        assert!(shown.contains("Rec") && shown.contains("kick"), "{shown}");
        // Without recording a pad only sounds.
        app.key(KeyEvent::from(KeyCode::Char('1')));
        assert!(!app.dirty);
        app.key(KeyEvent::from(KeyCode::Enter));
        (app.playing, app.play_row, app.play_beat) = (true, 0, 2.02);
        app.key(KeyEvent::from(KeyCode::Char('1')));
        // A bass hit just before the bar line belongs to the first step.
        app.play_beat = 3.97;
        app.key(KeyEvent::from(KeyCode::Char('2')));
        let text: Vec<String> = write(&app.song)
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        assert!(
            text.iter().any(|l| l == "kick x... .... x... ...."),
            "{text:?}"
        );
        assert!(text.iter().any(|l| l.starts_with("bass @1 ")), "{text:?}");
        app.key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.view, View::Notes);
    }

    #[test]
    fn typing_steps_writes_the_pattern() {
        let mut app = App::new(PathBuf::from("/nonexistent/x.doinu"), STARTER, false);
        app.view = View::Notes;
        app.editing = true;
        app.pattern = 1;
        for c in "1.5_".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let body = crate::write::lane_body(&app.song.patterns[1].lanes[0]);
        assert!(body.starts_with("1 . 5 _"), "{body}");
        app.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert!(crate::write::lane_body(&app.song.patterns[1].lanes[0]).starts_with("1 . 5 @1"));
    }

    #[test]
    fn the_starter_song_is_valid() {
        let (song, diags) = parse(STARTER);
        assert!(diags.is_empty(), "{diags:?}");
        let warnings: Vec<Diag> = lint(&song)
            .into_iter()
            .filter(|d| d.severity == Severity::Warning)
            .collect();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_knob_moves_over_a_section_and_follows_its_instrument() {
        let mut app = App::new(PathBuf::from("/nonexistent/x.doinu"), STARTER, false);
        app.overlay = Overlay::None;
        app.view = View::Instrument;
        app.track = app.song.inst("bass").unwrap();
        app.row = 1;
        let knob = app.knobs()[0].0;
        screen(&mut app, 180, 44);
        let hit = (app.hits.iter())
            .find(|h| h.target == Target::Motion(knob))
            .cloned()
            .unwrap();
        let down = MouseEventKind::Down(MouseButton::Left);
        app.mouse(mouse(down, hit.rect.x, hit.rect.y));
        app.prompt.as_mut().unwrap().text = "0.2>0.8:slow".into();
        app.key(KeyEvent::from(KeyCode::Enter));
        app.view_seen.set((
            View::Instrument,
            Instant::now()
                .checked_sub(Duration::from_secs(5))
                .unwrap_or_else(Instant::now),
        ));
        let shown = screen(&mut app, 180, 44);
        assert!(
            shown.contains("∿0.2"),
            "{knob} {:?}\n{shown}",
            app.motion(knob)
        );

        // Nonsense is refused and changes nothing.
        app.set_motion(knob, "0.2>loud");
        app.set_motion(knob, "0.2>99");
        assert_eq!(app.motion(knob).unwrap().points, [0.2, 0.8]);

        let rename = Prompt {
            kind: PromptKind::RenameTrack(app.track),
            label: String::new(),
            text: "low".into(),
        };
        app.finish_prompt(rename);
        assert!(app.motion(knob).is_some());
        let clean = |app: &App| {
            let (_, diags) = parse(&write(&app.song));
            assert!(
                diags.iter().all(|d| d.severity != Severity::Error),
                "{diags:?}"
            );
        };
        clean(&app);
        // A sound without that knob drops the motion with it.
        let track = app.track;
        edit::set_sound(&mut app.song, track, sounds::find("kick.909").unwrap());
        clean(&app);
        app.set_motion("level", "-12>0");
        app.track = usize::from(track == 0);
        while app.song.insts[app.track].duck_by.as_deref() != Some("low") {
            app.step_duck_by(1);
        }
        clean(&app);
        edit::remove_track(&mut app.song, track);
        assert!(app.song.rows.iter().all(|r| r.sweeps.is_empty()));
        assert!(app.song.insts.iter().all(|i| i.duck_by.is_none()));
        clean(&app);
    }

    #[test]
    fn a_keyboard_records_chords_with_length_and_loudness() {
        let mut app = App::new(PathBuf::from("/nonexistent/x.doinu"), STARTER, false);
        app.overlay = Overlay::None;
        let track = app.song.inst("bass").unwrap();
        app.track = track;
        app.row = 1;
        (app.playing, app.pad_rec) = (true, true);
        let (pattern, lane) = edit::clip_at(&app.song, 1, track).unwrap();
        for bar in &mut app.song.patterns[pattern].lanes[lane].bars {
            *bar = vec![Step::rest(); 16];
        }
        let before = app.undo.len();
        let key = |app: &mut App, pitch: u8, on: bool, beat: f32| {
            let note = if on {
                LiveNote::On {
                    chan: track,
                    pitch,
                    vel: 0.5,
                }
            } else {
                LiveNote::Off { chan: track, pitch }
            };
            app.played_note(Played { note, row: 1, beat });
        };
        // Two keys, a little late, held for one beat.
        key(&mut app, 45, true, 1.05);
        key(&mut app, 48, true, 1.07);
        key(&mut app, 45, false, 2.02);
        key(&mut app, 48, false, 2.03);
        let cells = |app: &App| -> Vec<Step> {
            app.song.patterns[pattern].lanes[lane]
                .bars
                .iter()
                .flatten()
                .cloned()
                .collect()
        };
        let c = cells(&app);
        assert!(
            matches!(&c[4].cell, Cell::Notes(n) if n.len() == 2),
            "{:?}",
            c[4]
        );
        assert_eq!(c[4].vel, Some(64));
        assert!(c[5..8].iter().all(|s| s.cell == Cell::Hold));
        assert_eq!(c[8].cell, Cell::Rest);
        // One chord, one undo.
        assert_eq!(app.undo.len(), before + 1);
        // Heard just before the section began: the end of the loop.
        key(&mut app, 45, true, -0.25);
        assert!(matches!(cells(&app).last().unwrap().cell, Cell::Notes(_)));
        let (_, diags) = parse(&write(&app.song));
        assert!(
            diags.iter().all(|d| d.severity != Severity::Error),
            "{diags:?}"
        );
    }

    #[test]
    fn the_device_list_shows_and_takes_choices() {
        let mut app = App::new(PathBuf::from("/nonexistent/x.doinu"), STARTER, false);
        app.overlay = Overlay::None;
        app.outputs = vec!["Built-in".into(), "Scarlett 2i2".into()];
        app.inputs = vec!["Keystation".into()];
        app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        let shown = screen(&mut app, 120, 40);
        assert!(
            shown.contains("Scarlett 2i2") && shown.contains("Keystation"),
            "{shown}"
        );
        if let Ok(dir) = std::env::var("DOINU_SCREENS") {
            std::fs::write(format!("{dir}/devices-120x40.txt"), &shown).unwrap();
        }
        for target in [
            Target::Output(2),
            Target::Buffer(Some(64)),
            Target::Keyboard(2),
        ] {
            screen(&mut app, 120, 40);
            let hit = app
                .hits
                .iter()
                .rev()
                .find(|h| h.target == target)
                .cloned()
                .unwrap();
            app.mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                hit.rect.x,
                hit.rect.y,
            ));
        }
        assert_eq!(
            app.prefs,
            Prefs {
                output: Some("Scarlett 2i2".into()),
                buffer: Some(64),
                midi: Some("Keystation".into()),
                midi_off: false,
            }
        );
    }

    fn click_on(app: &mut App, target: &Target) {
        screen(app, 150, 48);
        let hit = (app.hits.iter().rev().find(|h| h.target == *target)).cloned();
        let hit = hit.unwrap_or_else(|| panic!("nothing on screen for {target:?}"));
        // What is on top there must be the thing itself.
        let (x, y) = (hit.rect.x, hit.rect.y);
        assert_eq!(app.hits_at(x, y).next().map(|h| &h.target), Some(target));
        app.mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
        app.mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y));
    }

    fn quiet_app() -> App {
        let mut app = App::new(PathBuf::from("/nonexistent/x.doinu"), STARTER, false);
        app.overlay = Overlay::None;
        app
    }

    /// The whole of the keyboard's reach, without a keyboard.
    #[test]
    fn everything_can_be_done_with_the_mouse() {
        let mut app = quiet_app();
        click_on(&mut app, &press(KeyCode::Char('d')));
        assert_eq!(app.song.rows.len(), 3);
        click_on(&mut app, &Target::Undo);
        assert_eq!(app.song.rows.len(), 2);
        let redo = Target::Press {
            code: KeyCode::Char('y'),
            ctrl: true,
            edit: false,
        };
        click_on(&mut app, &redo);
        assert_eq!(app.song.rows.len(), 3);

        // Text boxes confirm, cancel and take suggestions.
        click_on(&mut app, &Target::Title);
        assert!(app.prompt.is_some());
        click_on(&mut app, &press(KeyCode::Esc));
        assert!(app.prompt.is_none());
        app.view = View::Mixer;
        app.track = 3;
        app.view = View::Instrument;
        app.view_seen.set((View::Instrument, app.started));
        std::thread::sleep(Duration::from_millis(250));
        click_on(&mut app, &Target::Motion("reverb"));
        let ideas: Vec<Target> = {
            screen(&mut app, 150, 48);
            (app.hits.iter().map(|h| h.target.clone()))
                .filter(|t| matches!(t, Target::PromptText(_)))
                .collect()
        };
        assert!(ideas.len() > 5, "{ideas:?}");
        click_on(&mut app, &ideas[0]);
        click_on(&mut app, &press(KeyCode::Enter));
        assert!(app.motion("reverb").is_some());

        // A knob's name puts it back.
        app.set_knob(3, "reverb", 0.9, 0.0, 1.0);
        click_on(&mut app, &Target::KnobName("reverb"));
        assert_eq!(app.song.insts[3].opt("reverb"), None);

        // Help is a page of buttons, and keys for the notes go to the notes.
        click_on(&mut app, &Target::Help);
        let accent = Target::Press {
            code: KeyCode::Char('!'),
            ctrl: false,
            edit: true,
        };
        click_on(&mut app, &accent);
        assert!(app.overlay == Overlay::None && app.editing);

        // The visuals show their buttons while the pointer moves.
        app.editing = false;
        click_on(&mut app, &Target::Viz);
        click_on(&mut app, &Target::VizScene(4));
        assert_eq!(app.viz_state.borrow().shown(), 4);
        click_on(&mut app, &press(KeyCode::Esc));
        assert!(app.viz.is_none());
        app.dirty = false;
        click_on(&mut app, &press(KeyCode::Char('q')));
        assert!(app.should_quit);
    }

    /// Every button inside every box, at a small and a large size.
    #[test]
    fn boxes_can_be_used_and_closed_with_the_mouse() {
        for (w, h) in [(84, 24), (150, 48)] {
            for overlay in [
                Overlay::Welcome,
                Overlay::Help,
                Overlay::Diags,
                Overlay::Open,
                Overlay::Devices,
            ] {
                let open = || {
                    let mut app = quiet_app();
                    app.outputs = vec!["Built-in".into()];
                    app.overlay = overlay;
                    // Past the panel's opening animation, which hides controls.
                    if let Some(at) = Instant::now().checked_sub(Duration::from_secs(5)) {
                        app.view_seen.set((app.view, at));
                    }
                    app
                };
                let mut app = open();
                let shown = screen(&mut app, w, h);
                if let Ok(dir) = std::env::var("DOINU_SCREENS") {
                    std::fs::write(format!("{dir}/{overlay:?}-{w}x{h}.txt"), &shown).unwrap();
                }
                let from = (app.hits.iter())
                    .position(|h| h.target == Target::Overlay)
                    .unwrap();
                let count = app.hits.len();
                let esc = press(KeyCode::Esc);
                assert!(app.hits[from..].iter().any(|h| h.target == esc), "{shown}");
                for i in from..count {
                    let mut app = open();
                    screen(&mut app, w, h);
                    let hit = app.hits[i].clone();
                    app.mouse(mouse(
                        MouseEventKind::Down(MouseButton::Left),
                        hit.rect.x,
                        hit.rect.y,
                    ));
                    if hit.target == esc {
                        assert_eq!(app.overlay, Overlay::None);
                    }
                    screen(&mut app, w, h);
                    let (_, diags) = parse(&write(&app.song));
                    let bad = diags.iter().find(|d| d.severity == Severity::Error);
                    assert!(bad.is_none(), "{:?}: {bad:?}", hit.target);
                }
            }
        }
    }

    #[test]
    fn a_problem_leads_to_where_it_is() {
        let mut app = quiet_app();
        let line = app.song.patterns[1].lanes[0].line;
        app.go_to_line(line);
        assert_eq!((app.pattern, app.view), (1, View::Notes));
        app.go_to_line(app.song.insts[2].line);
        assert_eq!((app.track, app.view), (2, View::Instrument));
    }
}
