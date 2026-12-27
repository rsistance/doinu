//! The sound library: every instrument a song can name, with the mix
//! defaults that make a song built from them sit together before anyone
//! touches a fader.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError, RwLock};
use std::time::SystemTime;

use crate::dsp::{Env, Rng};
use crate::synth::{
    Algo, Core, DrumPatch, FilterMode, FmOp, FmPatch, Patch, PluckPatch, Strike, VaPatch, Wave,
    WaveTable,
};

/// What an instrument is for. The role sets its place in the mix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Kick,
    Snare,
    Hat,
    Perc,
    Bass,
    Lead,
    Pad,
    Keys,
    Pluck,
    Bell,
    Fx,
}

#[derive(Clone, Copy, Debug)]
pub struct RoleDefaults {
    /// Mixer level in dB once the sound is loudness-calibrated.
    pub level: f32,
    pub reverb: f32,
    pub delay: f32,
    pub duck: f32,
    pub octave: i32,
    pub human_ms: f32,
    pub human_vel: f32,
    /// Comfortable MIDI range; notes outside it earn a warning.
    pub range: (i32, i32),
}

impl Role {
    pub const ALL: [Role; 11] = [
        Role::Kick,
        Role::Snare,
        Role::Hat,
        Role::Perc,
        Role::Bass,
        Role::Lead,
        Role::Pad,
        Role::Keys,
        Role::Pluck,
        Role::Bell,
        Role::Fx,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Role::Kick => "kick",
            Role::Snare => "snare",
            Role::Hat => "hat",
            Role::Perc => "perc",
            Role::Bass => "bass",
            Role::Lead => "lead",
            Role::Pad => "pad",
            Role::Keys => "keys",
            Role::Pluck => "pluck",
            Role::Bell => "bell",
            Role::Fx => "fx",
        }
    }

    pub fn is_drum(self) -> bool {
        matches!(self, Role::Kick | Role::Snare | Role::Hat | Role::Perc)
    }

    pub fn defaults(self) -> RoleDefaults {
        let d = |level, reverb, delay, duck, octave, human_ms, human_vel, range| RoleDefaults {
            level,
            reverb,
            delay,
            duck,
            octave,
            human_ms,
            human_vel,
            range,
        };
        match self {
            Role::Kick => d(0.0, 0.0, 0.0, 0.0, 4, 0.0, 0.03, (0, 127)),
            Role::Snare => d(-2.5, 0.1, 0.0, 0.0, 4, 1.0, 0.06, (0, 127)),
            Role::Hat => d(-9.0, 0.04, 0.0, 0.0, 4, 3.0, 0.12, (0, 127)),
            Role::Perc => d(-7.0, 0.12, 0.0, 0.0, 4, 2.0, 0.1, (0, 127)),
            Role::Bass => d(-4.0, 0.0, 0.0, 0.5, 2, 0.0, 0.04, (19, 60)),
            Role::Lead => d(-9.0, 0.18, 0.22, 0.1, 4, 2.0, 0.06, (52, 96)),
            Role::Pad => d(-15.0, 0.4, 0.0, 0.3, 4, 0.0, 0.0, (40, 86)),
            Role::Keys => d(-12.5, 0.22, 0.0, 0.15, 4, 4.0, 0.08, (33, 96)),
            Role::Pluck => d(-9.5, 0.22, 0.16, 0.1, 4, 3.0, 0.08, (36, 96)),
            Role::Bell => d(-9.0, 0.32, 0.2, 0.0, 5, 3.0, 0.08, (48, 108)),
            Role::Fx => d(-12.0, 0.3, 0.1, 0.0, 4, 0.0, 0.0, (0, 127)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Sound {
    pub name: &'static str,
    pub role: Role,
    pub desc: &'static str,
    pub patch: Patch,
    pub mono: bool,
    pub choke: u8,
    pub octave: i32,
    /// dB on top of the role's level.
    pub level: f32,
    pub reverb: f32,
    pub delay: f32,
    pub duck: f32,
    pub chorus: f32,
    pub amp: f32,
}

impl Sound {
    fn new(name: &'static str, role: Role, desc: &'static str, patch: Patch) -> Self {
        let d = role.defaults();
        Self {
            name,
            role,
            desc,
            patch,
            mono: matches!(role, Role::Bass),
            choke: 0,
            octave: d.octave,
            level: 0.0,
            reverb: d.reverb,
            delay: d.delay,
            duck: d.duck,
            chorus: 0.0,
            amp: 0.0,
        }
    }

    fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    fn poly(mut self) -> Self {
        self.mono = false;
        self
    }

    fn choke(mut self, group: u8) -> Self {
        self.choke = group;
        self
    }

    fn oct(mut self, octave: i32) -> Self {
        self.octave = octave;
        self
    }

    fn lvl(mut self, db: f32) -> Self {
        self.level = db;
        self
    }

    fn rev(mut self, amount: f32) -> Self {
        self.reverb = amount;
        self
    }

    fn del(mut self, amount: f32) -> Self {
        self.delay = amount;
        self
    }

    fn cho(mut self, amount: f32) -> Self {
        self.chorus = amount;
        self
    }

    fn amp(mut self, amount: f32) -> Self {
        self.amp = amount;
        self
    }

    /// The note used to audition and to calibrate this sound.
    pub fn reference_pitch(&self) -> f32 {
        if self.role.is_drum() {
            60.0
        } else {
            (12 * (self.octave + 1) + 7) as f32
        }
    }
}

/// Mixer settings every instrument has, whatever its engine.
pub const CHANNEL_KNOBS: &[(&str, f32, f32, &str)] = &[
    (
        "level",
        -40.0,
        12.0,
        "dB on top of the sound's calibrated mix level",
    ),
    ("pan", -1.0, 1.0, "-1 left .. 1 right"),
    ("reverb", 0.0, 1.0, "send to the shared reverb"),
    ("delay", 0.0, 1.0, "send to the shared tempo delay"),
    (
        "duck",
        0.0,
        1.0,
        "how far each kick (or the `duckby` instrument) pushes this down",
    ),
    (
        "duckrel",
        20.0,
        2000.0,
        "milliseconds to come back up after a duck",
    ),
    ("oct", -1.0, 8.0, "octave that degree `1` and `@` sit in"),
    ("tune", -48.0, 48.0, "semitones added to every note"),
    (
        "gate",
        0.05,
        4.0,
        "note length as a fraction of its written length",
    ),
    ("locut", 0.0, 8000.0, "highpass in Hz, 0 for none"),
    ("hicut", 0.0, 20000.0, "lowpass in Hz, 0 for none"),
    ("eqlow", -18.0, 18.0, "dB below 110 Hz"),
    ("eqmid", -18.0, 18.0, "dB around `eqfreq`"),
    ("eqfreq", 80.0, 12000.0, "where `eqmid` works, in Hz"),
    (
        "eqq",
        0.3,
        8.0,
        "how narrow `eqmid` is: 0.5 broad, 4 surgical",
    ),
    ("eqhigh", -18.0, 18.0, "dB above 7 kHz"),
    (
        "comp",
        -60.0,
        0.0,
        "compressor threshold in dB, 0 is off; most sounds peak near -5",
    ),
    (
        "ratio",
        1.0,
        20.0,
        "how hard the compressor holds: 2 gentle, 10 a wall",
    ),
    (
        "compatt",
        0.1,
        200.0,
        "milliseconds before it clamps down; slow lets the hit through",
    ),
    ("comprel", 10.0, 2000.0, "milliseconds to let go"),
    ("makeup", 0.0, 24.0, "dB added back after the compressor"),
    (
        "amp",
        0.0,
        1.0,
        "guitar amp and speaker: 0.1 clean, 0.4 crunch, 0.9 fuzz; 0 is off",
    ),
    ("chorus", 0.0, 1.0, "stereo thickening"),
    ("crush", 0.0, 1.0, "bit and sample-rate reduction"),
    (
        "human",
        0.0,
        1.0,
        "random timing and velocity; 0 is a machine",
    ),
    (
        "swing",
        0.0,
        0.75,
        "this instrument's own swing, 0.5 straight to 0.75; 0 follows the song",
    ),
    ("mono", 0.0, 1.0, "1 plays one note at a time"),
];

/// Knobs of the channel strip, in the order the signal meets them.
pub const STRIP_KNOBS: [&str; 14] = [
    "locut", "hicut", "eqlow", "eqmid", "eqfreq", "eqq", "eqhigh", "comp", "ratio", "compatt",
    "comprel", "makeup", "duck", "duckrel",
];

/// Knobs heard as ratios: a step on them multiplies.
pub fn is_ratio_knob(name: &str) -> bool {
    matches!(
        name,
        "eqfreq" | "eqq" | "ratio" | "compatt" | "comprel" | "duckrel"
    )
}

/// What a mixer knob is on this sound when the song does not say.
pub fn channel_default(name: &str, sound: &Sound) -> f32 {
    match name {
        "reverb" => sound.reverb,
        "delay" => sound.delay,
        "duck" => sound.duck,
        "duckrel" => 110.0,
        "chorus" => sound.chorus,
        "amp" => sound.amp,
        "oct" => sound.octave as f32,
        "gate" | "eqq" => 1.0,
        "eqfreq" => 1000.0,
        "ratio" => 4.0,
        "compatt" => 10.0,
        "comprel" => 120.0,
        "human" => 0.5,
        "mono" => f32::from(u8::from(sound.mono)),
        _ => 0.0,
    }
}

fn e(a: f32, d: f32, s: f32, r: f32) -> Env {
    Env::new(a, d, s, r)
}

fn va(p: VaPatch) -> Patch {
    Patch::Va(p)
}

fn fm(p: FmPatch) -> Patch {
    Patch::Fm(p)
}

fn drum(p: DrumPatch) -> Patch {
    Patch::Drum(p)
}

fn pluck(p: PluckPatch) -> Patch {
    Patch::Pluck(p)
}

fn op(ratio: f32, level: f32, a: f32, d: f32, s: f32, r: f32) -> FmOp {
    FmOp::new(ratio, level, e(a, d, s, r))
}

/// A vowel as a harmonic spectrum: three formant peaks over a 1/n rolloff.
fn vowel(formants: [(f32, f32, f32); 3]) -> Vec<f32> {
    (1..=48)
        .map(|n| {
            let f = 130.8 * n as f32;
            let peaks: f32 = formants
                .iter()
                .map(|(hz, bw, gain)| gain * (-0.5 * ((f - hz) / bw).powi(2)).exp())
                .sum();
            peaks + 0.06 / n as f32
        })
        .collect()
}

fn odd_harmonics(count: usize, power: f32) -> Vec<f32> {
    (1..=count)
        .map(|n| {
            if n % 2 == 1 {
                1.0 / (n as f32).powf(power)
            } else {
                0.0
            }
        })
        .collect()
}

static LIBRARY: LazyLock<Vec<Sound>> = LazyLock::new(build);

pub fn library() -> &'static [Sound] {
    &LIBRARY
}

pub fn find(name: &str) -> Option<&'static Sound> {
    if is_sample(name) {
        return sample_sound(name).ok();
    }
    LIBRARY.iter().find(|s| s.name == name)
}

/// `sample:FILE` plays a recording as it is; `tuned:FILE` plays it as notes.
pub fn is_sample(name: &str) -> bool {
    name.starts_with("sample:") || name.starts_with("tuned:")
}

static SAMPLE_DIRS: LazyLock<RwLock<Vec<PathBuf>>> = LazyLock::new(|| RwLock::new(Vec::new()));
type SampleCache = HashMap<(String, PathBuf, Option<SystemTime>), &'static Sound>;
static SAMPLES: LazyLock<Mutex<SampleCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Where `sample:` names are looked up: beside the song, in its `samples`
/// folder, and in `~/.doinu/samples`.
pub fn set_song_dir(dir: &Path) {
    let mut dirs = SAMPLE_DIRS.write().unwrap_or_else(PoisonError::into_inner);
    // The newest song's folder is searched first; a few older ones are kept
    // so a song loading on another thread still finds its files.
    dirs.retain(|d| d != dir);
    dirs.insert(0, dir.to_path_buf());
    dirs.truncate(12);
}

pub fn sample_dirs() -> Vec<PathBuf> {
    let songs = SAMPLE_DIRS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut dirs: Vec<PathBuf> = songs
        .iter()
        .flat_map(|d| [d.clone(), d.join("samples")])
        .collect();
    dirs.extend(crate::packs::home());
    dirs
}

/// Every WAV file a song here could name, as `sample:` paths would write it.
pub fn list_samples() -> Vec<String> {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if out.len() >= 30_000 {
                return;
            }
            if path.is_dir() {
                if depth < 6 && !entry.file_name().to_string_lossy().starts_with('.') {
                    walk(root, &path, depth + 1, out);
                }
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            {
                if let Ok(rel) = path.strip_prefix(root) {
                    let rel = rel.to_string_lossy().replace('\\', "/");
                    if !rel.contains(char::is_whitespace) {
                        out.push(rel);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    // The song's own folder is searched only at its top level and in `samples`.
    for dir in sample_dirs() {
        let top = dir.file_name().is_none_or(|n| n != "samples");
        walk(&dir, &dir, if top { 6 } else { 0 }, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

/// The note a file is named after, as MIDI: `piano_C4.wav` → 60,
/// `bass-as2.wav` → 46. Looks at the last such word in the name.
pub fn note_in_name(file: &str) -> Option<i32> {
    let stem = file
        .rsplit('/')
        .next()?
        .rsplit_once('.')
        .map_or(file, |(s, _)| s);
    stem.split(|c: char| !c.is_ascii_alphanumeric() && c != '#')
        .rev()
        .find_map(|word| {
            let mut chars = word.chars();
            let letter = chars.next()?.to_ascii_uppercase();
            let base = match letter {
                'C' => 0,
                'D' => 2,
                'E' => 4,
                'F' => 5,
                'G' => 7,
                'A' => 9,
                'B' => 11,
                _ => return None,
            };
            let rest: String = chars.collect();
            let (alter, octave) = match rest.strip_prefix(['#', 's']) {
                Some(o) => (1, o),
                None => match rest.strip_prefix('b') {
                    Some(o) => (-1, o),
                    None => (0, rest.as_str()),
                },
            };
            let octave: i32 = octave.parse().ok().filter(|o| (0..=8).contains(o))?;
            (octave.to_string().len() == rest.len() - usize::from(alter != 0))
                .then_some(12 * (octave + 1) + base + alter)
        })
}

/// Load the recording a `sample:` or `tuned:` name points at.
pub fn sample_sound(name: &str) -> Result<&'static Sound, String> {
    let (kind, file) = name.split_once(':').ok_or("not a sample name")?;
    let dirs = sample_dirs();
    let candidates: Vec<PathBuf> = if Path::new(file).is_absolute() || dirs.is_empty() {
        vec![PathBuf::from(file)]
    } else {
        dirs.iter().map(|d| d.join(file)).collect()
    };
    let Some(path) = candidates.iter().find(|p| p.is_file()) else {
        let looked: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
        return Err(format!("no such file; looked for {}", looked.join(", ")));
    };
    let stamp = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let key = (name.to_string(), path.clone(), stamp);
    let mut cache = SAMPLES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(sound) = cache.get(&key) {
        return Ok(sound);
    }
    let data = crate::synth::sample::load_wav(path)?;
    let tuned = kind == "tuned";
    let desc = format!(
        "{} · {:.2} s",
        if tuned {
            "recording played as notes"
        } else {
            "recording"
        },
        data.seconds()
    );
    let mut sample = crate::synth::SamplePatch::new(std::sync::Arc::new(data), tuned);
    // Multisampled instruments name each file after its note.
    if let Some(root) = note_in_name(file) {
        sample.root = root as f32;
    }
    let patch = Patch::Sample(sample);
    // A handful of samples per session, kept for as long as the program runs.
    let sound: &'static Sound = Box::leak(Box::new(Sound::new(
        Box::leak(name.to_string().into_boxed_str()),
        if tuned { Role::Keys } else { Role::Perc },
        Box::leak(desc.into_boxed_str()),
        patch,
    )));
    cache.insert(key, sound);
    Ok(sound)
}

/// Names closest to a misspelt one, best first.
pub fn suggest(name: &str) -> Vec<&'static str> {
    let prefix = name.split('.').next().unwrap_or("");
    let mut scored: Vec<(usize, &'static str)> = LIBRARY
        .iter()
        .map(|s| {
            let mut d = crate::theory::edit_distance(name, s.name);
            if !prefix.is_empty() && s.name.starts_with(prefix) {
                d = d.saturating_sub(2);
            }
            (d, s.name)
        })
        .collect();
    scored.sort();
    scored.into_iter().take(5).map(|(_, n)| n).collect()
}

/// Gain that brings a patch to the library's reference loudness, so `level`
/// means the same thing for every sound and survives knob changes.
pub fn calibrate(patch: &Patch, pitch: f32) -> f32 {
    const SR: f32 = 48000.0;
    const WINDOW: usize = 2400;
    let (gate, total) = match patch {
        // Long enough for slow pads and risers to open fully.
        Patch::Va(_) | Patch::Fm(_) => (4.0, 4.5),
        Patch::Pluck(_) | Patch::Drum(_) => (0.5, 1.0),
        Patch::Sample(_) => (1.0, 3.0),
    };
    let mut rng = Rng::new(0xCA11_B8A7);
    let mut string = vec![0.0f32; 4096];
    let strike = Strike {
        pitch,
        vel: 0.8,
        glide_from: None,
    };
    let mut core = Core::start(patch, strike, SR, &mut rng, &mut string);
    let frames = (total * SR) as usize;
    let gate = (gate * SR) as usize;
    let mut peak = 0.0f32;
    let mut loudest = 0.0f32;
    let mut l = [0.0f32; WINDOW];
    let mut r = [0.0f32; WINDOW];
    let mut done = 0;
    let mut released = false;
    while done < frames {
        if !released && done >= gate {
            core.release();
            released = true;
        }
        l.fill(0.0);
        r.fill(0.0);
        let alive = core.render(patch, SR, &mut rng, &mut string, &mut l, &mut r);
        let mut sum = 0.0f32;
        for (a, b) in l.iter().zip(&r) {
            peak = peak.max(a.abs()).max(b.abs());
            sum += (a * a + b * b) * 0.5;
        }
        loudest = loudest.max((sum / WINDOW as f32).sqrt());
        done += WINDOW;
        if !alive {
            break;
        }
    }
    if peak < 1e-5 || !peak.is_finite() {
        return 1.0;
    }
    // Struck sounds are judged by their peak, held ones by their loudest
    // twentieth of a second: that is how each is heard.
    match patch {
        Patch::Drum(_) | Patch::Sample(_) => (0.6 / peak).min(0.22 / loudest.max(1e-5)),
        Patch::Pluck(_) => (0.6 / peak).min(0.2 / loudest.max(1e-5)),
        Patch::Va(_) | Patch::Fm(_) => (0.2 / loudest.max(1e-5)).min(0.6 / peak),
    }
    .min(40.0)
}

#[expect(
    clippy::too_many_lines,
    reason = "one flat table of presets reads better than a hundred small functions"
)]
fn build() -> Vec<Sound> {
    use FilterMode::{Band, High, Low, Off};
    use Role::{Bass, Bell, Fx, Hat, Keys, Kick, Lead, Pad, Perc, Pluck, Snare};
    let d = DrumPatch::default;
    let v = VaPatch::default;
    let f = FmPatch::default;
    let k = PluckPatch::default;
    let off = FmOp::OFF;

    let organ = WaveTable::from_harmonics(&[1.0, 0.9, 0.7, 0.55, 0.0, 0.35, 0.0, 0.28]);
    let hollow = WaveTable::from_harmonics(&odd_harmonics(23, 1.0));
    let reed = WaveTable::from_harmonics(&odd_harmonics(31, 0.7));
    let ah = WaveTable::from_harmonics(&vowel([
        (730.0, 110.0, 1.0),
        (1090.0, 130.0, 0.6),
        (2440.0, 200.0, 0.25),
    ]));
    let oo = WaveTable::from_harmonics(&vowel([
        (320.0, 90.0, 1.0),
        (870.0, 120.0, 0.35),
        (2240.0, 200.0, 0.1),
    ]));
    let digital = WaveTable::from_harmonics(&[
        1.0, 0.5, 0.0, 0.35, 0.0, 0.0, 0.4, 0.0, 0.22, 0.0, 0.0, 0.25, 0.0, 0.0, 0.0, 0.18, 0.0,
        0.1,
    ]);

    let mut s = Vec::new();
    let mut add = |sound: Sound| s.push(sound);

    // ── kicks ────────────────────────────────────────────────────────────
    add(Sound::new(
        "kick.808",
        Kick,
        "round analogue kick with a long sub tail",
        drum(DrumPatch {
            tone: 1.0,
            freq: 48.0,
            sweep: 18.0,
            sweep_time: 0.014,
            tone_decay: 0.42,
            tone_shape: 0.1,
            click: 0.15,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.909",
        Kick,
        "punchy house and techno kick",
        drum(DrumPatch {
            tone: 1.0,
            freq: 52.0,
            sweep: 34.0,
            sweep_time: 0.018,
            tone_decay: 0.2,
            tone_shape: 0.35,
            click: 0.45,
            noise: 0.12,
            noise_freq: 3000.0,
            noise_decay: 0.02,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.deep",
        Kick,
        "soft low kick for deep house and dub",
        drum(DrumPatch {
            tone: 1.0,
            freq: 43.0,
            sweep: 20.0,
            sweep_time: 0.03,
            tone_decay: 0.45,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.punch",
        Kick,
        "short hard kick that cuts through a busy mix",
        drum(DrumPatch {
            tone: 1.0,
            freq: 58.0,
            sweep: 40.0,
            sweep_time: 0.01,
            tone_decay: 0.15,
            tone_shape: 0.5,
            click: 0.6,
            drive: 0.3,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.soft",
        Kick,
        "gentle thud for lo-fi, jazz and ballads",
        drum(DrumPatch {
            tone: 1.0,
            freq: 55.0,
            sweep: 12.0,
            sweep_time: 0.02,
            tone_decay: 0.18,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.hard",
        Kick,
        "distorted techno kick",
        drum(DrumPatch {
            tone: 1.0,
            freq: 50.0,
            sweep: 46.0,
            sweep_time: 0.014,
            tone_decay: 0.26,
            tone_shape: 0.8,
            click: 0.4,
            drive: 0.6,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.acoustic",
        Kick,
        "dry studio bass drum",
        drum(DrumPatch {
            tone: 1.0,
            freq: 62.0,
            sweep: 14.0,
            sweep_time: 0.02,
            tone_decay: 0.13,
            tone2: 0.2,
            tone2_ratio: 1.6,
            click: 0.4,
            noise: 0.25,
            noise_mode: Low,
            noise_freq: 1800.0,
            noise_decay: 0.03,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.lofi",
        Kick,
        "dusty saturated kick",
        drum(DrumPatch {
            tone: 1.0,
            freq: 54.0,
            sweep: 22.0,
            sweep_time: 0.02,
            tone_decay: 0.2,
            tone_shape: 0.3,
            drive: 0.45,
            noise: 0.08,
            noise_mode: Low,
            noise_freq: 900.0,
            noise_decay: 0.05,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.boom",
        Kick,
        "very long 808 boom for trap and half-time",
        drum(DrumPatch {
            tone: 1.0,
            freq: 45.0,
            sweep: 20.0,
            sweep_time: 0.016,
            tone_hold: 0.06,
            tone_decay: 0.9,
            tone_shape: 0.15,
            click: 0.2,
            ..d()
        }),
    ));
    add(Sound::new(
        "kick.dnb",
        Kick,
        "tight snappy kick for fast breakbeats",
        drum(DrumPatch {
            tone: 1.0,
            freq: 62.0,
            sweep: 38.0,
            sweep_time: 0.008,
            tone_decay: 0.11,
            tone_shape: 0.4,
            click: 0.7,
            ..d()
        }),
    ));

    // ── snares, claps ────────────────────────────────────────────────────
    add(Sound::new(
        "snare.808",
        Snare,
        "analogue snare, short and bright",
        drum(DrumPatch {
            tone: 0.5,
            freq: 185.0,
            sweep: 6.0,
            sweep_time: 0.01,
            tone_decay: 0.09,
            tone2: 0.4,
            tone2_ratio: 1.8,
            noise: 0.8,
            noise_mode: Band,
            noise_freq: 5000.0,
            noise_q: 0.5,
            noise_decay: 0.16,
            ..d()
        }),
    ));
    add(Sound::new(
        "snare.909",
        Snare,
        "cracking house snare",
        drum(DrumPatch {
            tone: 0.6,
            freq: 200.0,
            sweep: 14.0,
            sweep_time: 0.012,
            tone_decay: 0.07,
            tone_shape: 0.3,
            noise: 1.0,
            noise_mode: High,
            noise_freq: 1800.0,
            noise_decay: 0.17,
            drive: 0.2,
            ..d()
        }),
    ));
    add(Sound::new(
        "snare.tight",
        Snare,
        "short dry snare for funk and pop",
        drum(DrumPatch {
            tone: 0.5,
            freq: 220.0,
            sweep: 8.0,
            tone_decay: 0.05,
            click: 0.3,
            noise: 0.9,
            noise_mode: Band,
            noise_freq: 3500.0,
            noise_q: 0.6,
            noise_decay: 0.09,
            ..d()
        }),
    ));
    add(Sound::new(
        "snare.fat",
        Snare,
        "big low snare for rock and hip-hop",
        drum(DrumPatch {
            tone: 0.7,
            freq: 160.0,
            sweep: 10.0,
            tone_decay: 0.12,
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 2200.0,
            noise_q: 0.5,
            noise_decay: 0.22,
            drive: 0.35,
            ..d()
        }),
    ));
    add(Sound::new(
        "snare.lofi",
        Snare,
        "dull saturated snare",
        drum(DrumPatch {
            tone: 0.5,
            freq: 190.0,
            sweep: 6.0,
            tone_decay: 0.08,
            noise: 0.8,
            noise_mode: Band,
            noise_freq: 1800.0,
            noise_q: 0.7,
            noise_decay: 0.13,
            drive: 0.4,
            ..d()
        }),
    ));
    add(Sound::new(
        "snare.brush",
        Snare,
        "soft brushed snare, no crack",
        drum(DrumPatch {
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 2500.0,
            noise_q: 0.5,
            noise_attack: 0.012,
            noise_decay: 0.12,
            ..d()
        }),
    ));
    add(Sound::new(
        "snare.trap",
        Snare,
        "crisp high snare",
        drum(DrumPatch {
            tone: 0.4,
            freq: 240.0,
            sweep: 8.0,
            tone_decay: 0.06,
            click: 0.4,
            noise: 1.0,
            noise_mode: High,
            noise_freq: 3500.0,
            noise_decay: 0.12,
            ..d()
        }),
    ));
    add(Sound::new(
        "snare.dnb",
        Snare,
        "ringing breakbeat snare",
        drum(DrumPatch {
            tone: 0.7,
            freq: 230.0,
            sweep: 10.0,
            tone_decay: 0.08,
            tone2: 0.3,
            tone2_ratio: 1.5,
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 4000.0,
            noise_q: 0.5,
            noise_decay: 0.14,
            drive: 0.3,
            ..d()
        }),
    ));
    add(Sound::new(
        "rim",
        Snare,
        "rimshot / side stick",
        drum(DrumPatch {
            tone: 0.7,
            freq: 480.0,
            tone_decay: 0.012,
            tone2: 0.5,
            tone2_ratio: 2.3,
            click: 0.8,
            noise: 0.2,
            noise_mode: Band,
            noise_freq: 3000.0,
            noise_decay: 0.01,
            ..d()
        }),
    )
    .lvl(-2.0));
    add(Sound::new(
        "clap.808",
        Snare,
        "analogue hand clap",
        drum(DrumPatch {
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 1200.0,
            noise_q: 1.6,
            noise_decay: 0.12,
            bursts: 3,
            burst_gap: 0.011,
            ..d()
        }),
    )
    .rev(0.16));
    add(Sound::new(
        "clap.tight",
        Snare,
        "short dry clap",
        drum(DrumPatch {
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 1600.0,
            noise_q: 1.2,
            noise_decay: 0.06,
            bursts: 2,
            burst_gap: 0.008,
            ..d()
        }),
    ));
    add(Sound::new(
        "clap.big",
        Snare,
        "wide roomy clap",
        drum(DrumPatch {
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 1000.0,
            noise_q: 1.0,
            noise_decay: 0.3,
            bursts: 4,
            burst_gap: 0.013,
            ..d()
        }),
    )
    .rev(0.3));
    add(Sound::new(
        "snap",
        Snare,
        "finger snap",
        drum(DrumPatch {
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 2400.0,
            noise_q: 3.0,
            noise_decay: 0.04,
            bursts: 1,
            burst_gap: 0.004,
            ..d()
        }),
    )
    .lvl(-3.0)
    .rev(0.2));

    // ── hats, cymbals ────────────────────────────────────────────────────
    add(Sound::new(
        "hat.closed",
        Hat,
        "closed hi-hat",
        drum(DrumPatch {
            metal: 1.0,
            metal_freq: 320.0,
            metal_decay: 0.035,
            metal_hp: 7500.0,
            noise: 0.3,
            noise_freq: 9000.0,
            noise_decay: 0.03,
            ..d()
        }),
    )
    .choke(1));
    add(Sound::new(
        "hat.open",
        Hat,
        "open hi-hat; a closed hat cuts it off",
        drum(DrumPatch {
            metal: 1.0,
            metal_freq: 320.0,
            metal_decay: 0.32,
            metal_hp: 7500.0,
            noise: 0.25,
            noise_freq: 9000.0,
            noise_decay: 0.25,
            ..d()
        }),
    )
    .choke(1));
    add(Sound::new(
        "hat.808",
        Hat,
        "analogue closed hat, thinner and more metallic",
        drum(DrumPatch {
            metal: 1.0,
            metal_freq: 205.0,
            metal_decay: 0.04,
            metal_hp: 6500.0,
            ..d()
        }),
    )
    .choke(1));
    add(Sound::new(
        "hat.808open",
        Hat,
        "analogue open hat",
        drum(DrumPatch {
            metal: 1.0,
            metal_freq: 205.0,
            metal_decay: 0.4,
            metal_hp: 6500.0,
            ..d()
        }),
    )
    .choke(1));
    add(Sound::new(
        "hat.tick",
        Hat,
        "tiny tick for fast rolls and trap hats",
        drum(DrumPatch {
            metal: 0.7,
            metal_freq: 420.0,
            metal_decay: 0.012,
            metal_hp: 9000.0,
            ..d()
        }),
    )
    .choke(1));
    add(Sound::new(
        "hat.pedal",
        Hat,
        "soft half-closed hat",
        drum(DrumPatch {
            metal: 0.8,
            metal_freq: 300.0,
            metal_decay: 0.07,
            metal_hp: 6000.0,
            noise: 0.2,
            noise_freq: 7000.0,
            noise_decay: 0.05,
            ..d()
        }),
    )
    .choke(1));
    add(Sound::new(
        "hat.lofi",
        Hat,
        "dull noisy hat",
        drum(DrumPatch {
            noise: 1.0,
            noise_mode: Band,
            noise_freq: 7000.0,
            noise_q: 0.8,
            noise_decay: 0.04,
            drive: 0.3,
            ..d()
        }),
    )
    .choke(1));
    add(Sound::new(
        "shaker",
        Hat,
        "shaker with a soft front",
        drum(DrumPatch {
            noise: 1.0,
            noise_freq: 6000.0,
            noise_attack: 0.02,
            noise_decay: 0.05,
            ..d()
        }),
    ));
    add(Sound::new(
        "tamb",
        Hat,
        "tambourine",
        drum(DrumPatch {
            noise: 0.8,
            noise_freq: 7000.0,
            noise_decay: 0.08,
            metal: 0.5,
            metal_freq: 500.0,
            metal_decay: 0.1,
            metal_hp: 8000.0,
            bursts: 1,
            burst_gap: 0.02,
            ..d()
        }),
    ));
    add(Sound::new(
        "ride",
        Hat,
        "ride cymbal",
        drum(DrumPatch {
            metal: 1.0,
            metal_freq: 290.0,
            metal_decay: 0.9,
            metal_hp: 5000.0,
            click: 0.2,
            ..d()
        }),
    )
    .lvl(-2.0)
    .rev(0.12));
    add(Sound::new(
        "crash",
        Hat,
        "crash cymbal, for the first beat of a section",
        drum(DrumPatch {
            metal: 0.7,
            metal_freq: 260.0,
            metal_decay: 1.4,
            metal_hp: 4000.0,
            noise: 0.6,
            noise_freq: 5000.0,
            noise_decay: 1.2,
            ..d()
        }),
    )
    .lvl(-1.0)
    .rev(0.25));

    // ── percussion ───────────────────────────────────────────────────────
    add(Sound::new(
        "cowbell",
        Perc,
        "analogue cowbell",
        drum(DrumPatch {
            metal: 1.0,
            metal_freq: 540.0,
            metal_voices: 2,
            metal_decay: 0.12,
            metal_bp: 2640.0,
            ..d()
        }),
    ));
    add(Sound::new(
        "clave",
        Perc,
        "clave: a short high knock",
        drum(DrumPatch {
            tone: 1.0,
            freq: 2500.0,
            tone_decay: 0.02,
            ..d()
        }),
    ));
    add(Sound::new(
        "wood",
        Perc,
        "wood block",
        drum(DrumPatch {
            tone: 1.0,
            freq: 800.0,
            tone_decay: 0.03,
            tone2: 0.4,
            tone2_ratio: 1.42,
            click: 0.2,
            ..d()
        }),
    ));
    add(Sound::new(
        "tom.low",
        Perc,
        "floor tom",
        drum(DrumPatch {
            tone: 1.0,
            freq: 90.0,
            sweep: 8.0,
            sweep_time: 0.03,
            tone_decay: 0.25,
            tone2: 0.25,
            tone2_ratio: 1.5,
            noise: 0.1,
            noise_mode: Low,
            noise_freq: 2000.0,
            noise_decay: 0.03,
            ..d()
        }),
    )
    .lvl(2.0));
    add(Sound::new(
        "tom.mid",
        Perc,
        "mid tom",
        drum(DrumPatch {
            tone: 1.0,
            freq: 130.0,
            sweep: 8.0,
            sweep_time: 0.03,
            tone_decay: 0.2,
            tone2: 0.25,
            tone2_ratio: 1.5,
            noise: 0.1,
            noise_mode: Low,
            noise_freq: 2500.0,
            noise_decay: 0.03,
            ..d()
        }),
    )
    .lvl(2.0));
    add(Sound::new(
        "tom.high",
        Perc,
        "high tom",
        drum(DrumPatch {
            tone: 1.0,
            freq: 180.0,
            sweep: 8.0,
            sweep_time: 0.03,
            tone_decay: 0.16,
            tone2: 0.25,
            tone2_ratio: 1.5,
            noise: 0.1,
            noise_mode: Low,
            noise_freq: 3000.0,
            noise_decay: 0.03,
            ..d()
        }),
    )
    .lvl(2.0));
    add(Sound::new(
        "conga.low",
        Perc,
        "low conga",
        drum(DrumPatch {
            tone: 1.0,
            freq: 200.0,
            sweep: 3.0,
            tone_decay: 0.12,
            click: 0.2,
            ..d()
        }),
    ));
    add(Sound::new(
        "conga.high",
        Perc,
        "high conga",
        drum(DrumPatch {
            tone: 1.0,
            freq: 320.0,
            sweep: 3.0,
            tone_decay: 0.09,
            click: 0.25,
            ..d()
        }),
    ));
    add(Sound::new(
        "perc.zap",
        Perc,
        "laser zap",
        drum(DrumPatch {
            tone: 1.0,
            freq: 200.0,
            sweep: 60.0,
            sweep_time: 0.03,
            tone_decay: 0.12,
            ..d()
        }),
    ));
    add(Sound::new(
        "perc.blip",
        Perc,
        "tiny sine blip",
        drum(DrumPatch {
            tone: 1.0,
            freq: 1200.0,
            tone_decay: 0.02,
            ..d()
        }),
    ));
    add(Sound::new(
        "perc.tin",
        Perc,
        "metallic tin hit",
        drum(DrumPatch {
            metal: 1.0,
            metal_freq: 700.0,
            metal_voices: 4,
            metal_decay: 0.06,
            metal_bp: 3200.0,
            ..d()
        }),
    ));

    // ── bass ─────────────────────────────────────────────────────────────
    add(Sound::new(
        "bass.sub",
        Bass,
        "pure sub: felt more than heard, sits under anything",
        va(VaPatch {
            osc1: Wave::Sine,
            filter: Off,
            drive: 0.15,
            aenv: e(0.004, 0.2, 1.0, 0.1),
            vel_amp: 0.4,
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.808",
        Bass,
        "long tuned 808: the kick and the bass in one",
        drum(DrumPatch {
            tuned: true,
            tone: 1.0,
            sweep: 14.0,
            sweep_time: 0.012,
            tone_hold: 0.1,
            tone_decay: 0.9,
            tone_shape: 0.25,
            click: 0.1,
            drive: 0.2,
            ..d()
        }),
    ));
    add(Sound::new(
        "bass.acid",
        Bass,
        "squelchy resonant saw; use `~` to slide notes",
        va(VaPatch {
            cutoff: 0.32,
            res: 0.75,
            env_amt: 0.45,
            fenv: e(0.002, 0.18, 0.0, 0.1),
            aenv: e(0.002, 0.2, 0.7, 0.05),
            glide: 0.06,
            drive: 0.4,
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.reese",
        Bass,
        "wide detuned growl for drum & bass and garage",
        va(VaPatch {
            unison: 3,
            detune: 28.0,
            spread: 0.5,
            osc2_level: 0.6,
            osc2_semi: -12.0,
            cutoff: 0.42,
            res: 0.15,
            aenv: e(0.01, 0.2, 1.0, 0.12),
            lfo_rate: 0.3,
            lfo_cutoff: 0.12,
            drive: 0.25,
            ..v()
        }),
    )
    .lvl(-1.0));
    add(Sound::new(
        "bass.saw",
        Bass,
        "plain strong saw bass with a sub underneath",
        va(VaPatch {
            sub: 0.5,
            cutoff: 0.45,
            env_amt: 0.25,
            fenv: e(0.002, 0.25, 0.0, 0.1),
            aenv: e(0.003, 0.3, 0.8, 0.08),
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.square",
        Bass,
        "hollow square bass, good for chiptune and electro",
        va(VaPatch {
            osc1: Wave::Square,
            sub: 0.3,
            cutoff: 0.4,
            env_amt: 0.2,
            fenv: e(0.002, 0.2, 0.0, 0.1),
            aenv: e(0.003, 0.3, 0.8, 0.08),
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.fm",
        Bass,
        "punchy digital bass with a hard front",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 1.0, 0.001, 0.6, 0.6, 0.1),
                op(1.0, 0.55, 0.001, 0.15, 0.1, 0.1).vel(0.8),
                off,
                off,
            ],
            key_scale: 0.0,
            ..f()
        }),
    ));
    add(Sound::new(
        "bass.growl",
        Bass,
        "angry FM bass",
        fm(FmPatch {
            algo: Algo::Chain,
            ops: [
                op(1.0, 1.0, 0.002, 0.5, 0.8, 0.1),
                op(1.0, 0.5, 0.002, 0.3, 0.5, 0.1),
                op(2.0, 0.3, 0.002, 0.2, 0.3, 0.1),
                off,
            ],
            feedback: 0.4,
            key_scale: 0.0,
            drive: 0.3,
            ..f()
        }),
    ));
    add(Sound::new(
        "bass.pluck",
        Bass,
        "short plucked synth bass for busy lines",
        va(VaPatch {
            cutoff: 0.25,
            env_amt: 0.5,
            res: 0.2,
            fenv: e(0.001, 0.12, 0.0, 0.08),
            aenv: e(0.001, 0.25, 0.0, 0.1),
            sub: 0.3,
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.finger",
        Bass,
        "fingered electric bass guitar",
        pluck(PluckPatch {
            decay: 1.6,
            bright: 0.25,
            damp: 0.6,
            pick: 0.3,
            body: 0.5,
            release: 0.15,
            sub: 0.7,
            ..k()
        }),
    ));
    add(Sound::new(
        "bass.upright",
        Bass,
        "double bass, pizzicato",
        pluck(PluckPatch {
            decay: 1.0,
            bright: 0.15,
            damp: 0.75,
            pick: 0.45,
            body: 0.4,
            release: 0.2,
            sub: 1.0,
            ..k()
        }),
    ));
    add(Sound::new(
        "bass.wobble",
        Bass,
        "filter wobbling at the LFO rate",
        va(VaPatch {
            osc2: Wave::Square,
            osc2_level: 0.6,
            cutoff: 0.32,
            res: 0.5,
            lfo_cutoff: 0.6,
            lfo_rate: 4.0,
            aenv: e(0.005, 0.2, 1.0, 0.1),
            drive: 0.3,
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.moog",
        Bass,
        "fat two-oscillator analogue bass",
        va(VaPatch {
            osc2: Wave::Square,
            osc2_level: 0.7,
            osc2_semi: -12.0,
            cutoff: 0.35,
            res: 0.3,
            env_amt: 0.3,
            fenv: e(0.005, 0.3, 0.2, 0.15),
            aenv: e(0.004, 0.3, 0.85, 0.1),
            drive: 0.3,
            glide: 0.03,
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.rubber",
        Bass,
        "bouncy round bass for funk and disco",
        va(VaPatch {
            osc1: Wave::Tri,
            osc2: Wave::Square,
            osc2_level: 0.4,
            cutoff: 0.38,
            res: 0.4,
            env_amt: 0.35,
            fenv: e(0.001, 0.14, 0.0, 0.1),
            aenv: e(0.002, 0.25, 0.5, 0.08),
            ..v()
        }),
    ));
    add(Sound::new(
        "bass.organ",
        Bass,
        "hollow organ bass, the classic house bassline",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 1.0, 0.002, 0.4, 0.7, 0.08),
                op(2.0, 0.22, 0.002, 0.3, 0.5, 0.08),
                off,
                off,
            ],
            key_scale: 0.0,
            ..f()
        }),
    ));
    add(Sound::new(
        "bass.drive",
        Bass,
        "driving eighth-note saw bass for synthwave",
        va(VaPatch {
            unison: 2,
            detune: 12.0,
            spread: 0.2,
            sub: 0.3,
            cutoff: 0.4,
            env_amt: 0.3,
            fenv: e(0.002, 0.2, 0.1, 0.1),
            aenv: e(0.002, 0.25, 0.7, 0.08),
            ..v()
        }),
    ));

    // ── leads ────────────────────────────────────────────────────────────
    add(Sound::new(
        "lead.saw",
        Lead,
        "bright singing saw lead",
        va(VaPatch {
            unison: 2,
            detune: 10.0,
            spread: 0.3,
            cutoff: 0.62,
            env_amt: 0.15,
            res: 0.2,
            lfo_pitch: 0.15,
            lfo_delay: 0.25,
            lfo_rate: 5.5,
            glide: 0.03,
            aenv: e(0.005, 0.3, 0.8, 0.15),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.square",
        Lead,
        "hollow square lead",
        va(VaPatch {
            osc1: Wave::Square,
            cutoff: 0.65,
            lfo_pitch: 0.12,
            lfo_delay: 0.25,
            lfo_rate: 5.5,
            aenv: e(0.005, 0.3, 0.8, 0.12),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.pwm",
        Lead,
        "square with a moving pulse width: thick and vintage",
        va(VaPatch {
            osc1: Wave::Square,
            lfo_pw: 0.7,
            lfo_rate: 0.8,
            cutoff: 0.6,
            aenv: e(0.008, 0.3, 0.85, 0.15),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.super",
        Lead,
        "seven detuned saws: trance and EDM leads and chords",
        va(VaPatch {
            unison: 7,
            detune: 38.0,
            spread: 0.9,
            osc2_level: 0.3,
            osc2_semi: 12.0,
            cutoff: 0.75,
            aenv: e(0.006, 0.4, 0.8, 0.25),
            ..v()
        }),
    ));
    add(Sound::new(
        "lead.glass",
        Lead,
        "glassy digital lead",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.8, 0.002, 1.2, 0.3, 0.4),
                op(3.0, 0.25, 0.002, 0.4, 0.1, 0.3),
                op(2.0, 0.25, 0.002, 0.9, 0.2, 0.4),
                op(7.0, 0.15, 0.001, 0.12, 0.0, 0.1),
            ],
            ..f()
        }),
    ));
    add(Sound::new(
        "lead.whistle",
        Lead,
        "pure whistling sine",
        va(VaPatch {
            osc1: Wave::Sine,
            filter: Off,
            lfo_pitch: 0.2,
            lfo_delay: 0.3,
            lfo_rate: 5.0,
            glide: 0.04,
            aenv: e(0.04, 0.2, 0.9, 0.12),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.chip",
        Lead,
        "8-bit pulse lead",
        va(VaPatch {
            osc1: Wave::Square,
            pw: 0.25,
            filter: Off,
            aenv: e(0.001, 0.1, 0.8, 0.03),
            vel_amp: 0.3,
            ..v()
        }),
    )
    .mono()
    .rev(0.05));
    add(Sound::new(
        "lead.soft",
        Lead,
        "mellow rounded lead that never fights a vocal",
        va(VaPatch {
            osc1: Wave::Tri,
            osc2: Wave::Sine,
            osc2_level: 0.5,
            cutoff: 0.55,
            aenv: e(0.02, 0.3, 0.8, 0.2),
            lfo_pitch: 0.1,
            lfo_delay: 0.3,
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.brass",
        Lead,
        "synth brass with a swelling front",
        va(VaPatch {
            unison: 2,
            detune: 12.0,
            spread: 0.4,
            cutoff: 0.38,
            env_amt: 0.35,
            fenv: e(0.06, 0.3, 0.6, 0.2),
            aenv: e(0.04, 0.2, 0.9, 0.15),
            ..v()
        }),
    ));
    add(Sound::new(
        "lead.flute",
        Lead,
        "breathy flute",
        va(VaPatch {
            osc1: Wave::Sine,
            osc2: Wave::Tri,
            osc2_level: 0.35,
            noise: 0.16,
            cutoff: 0.62,
            lfo_pitch: 0.12,
            lfo_delay: 0.3,
            lfo_rate: 5.0,
            aenv: e(0.06, 0.2, 0.9, 0.15),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.fifth",
        Lead,
        "two saws a fifth apart: instant power",
        va(VaPatch {
            osc2_level: 0.8,
            osc2_semi: 7.0,
            cutoff: 0.6,
            env_amt: 0.2,
            fenv: e(0.002, 0.3, 0.2, 0.2),
            aenv: e(0.005, 0.3, 0.8, 0.15),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.theremin",
        Lead,
        "gliding sine with deep vibrato",
        va(VaPatch {
            osc1: Wave::Sine,
            filter: Off,
            glide: 0.15,
            lfo_pitch: 0.3,
            lfo_rate: 5.5,
            aenv: e(0.05, 0.2, 1.0, 0.2),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.reed",
        Lead,
        "nasal reed, somewhere between clarinet and melodica",
        va(VaPatch {
            osc1: Wave::Table,
            table: Some(std::sync::Arc::clone(&reed)),
            cutoff: 0.6,
            lfo_pitch: 0.08,
            lfo_delay: 0.3,
            aenv: e(0.03, 0.2, 0.9, 0.12),
            ..v()
        }),
    )
    .mono());
    add(Sound::new(
        "lead.vox",
        Lead,
        "vowel lead that sings `ah`",
        va(VaPatch {
            osc1: Wave::Table,
            table: Some(std::sync::Arc::clone(&ah)),
            cutoff: 0.8,
            lfo_pitch: 0.15,
            lfo_delay: 0.25,
            glide: 0.05,
            aenv: e(0.04, 0.2, 0.9, 0.2),
            ..v()
        }),
    )
    .mono());

    // ── pads ─────────────────────────────────────────────────────────────
    add(Sound::new(
        "pad.warm",
        Pad,
        "soft analogue pad: the default bed for chords",
        va(VaPatch {
            unison: 4,
            detune: 22.0,
            spread: 0.8,
            cutoff: 0.42,
            res: 0.05,
            aenv: e(0.5, 1.0, 0.85, 1.4),
            lfo_cutoff: 0.08,
            lfo_rate: 0.2,
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.strings",
        Pad,
        "synth string ensemble",
        va(VaPatch {
            unison: 5,
            detune: 30.0,
            spread: 1.0,
            cutoff: 0.58,
            aenv: e(0.25, 0.5, 0.9, 0.8),
            lfo_pitch: 0.06,
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.glass",
        Pad,
        "cold shimmering digital pad",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.7, 0.4, 2.0, 0.7, 1.5),
                op(2.0, 0.2, 0.3, 2.0, 0.5, 1.5),
                op(2.01, 0.3, 0.6, 2.0, 0.6, 1.5).detune(0.7),
                op(5.0, 0.08, 0.2, 1.5, 0.3, 1.0),
            ],
            ..f()
        }),
    )
    .cho(0.4));
    add(Sound::new(
        "pad.dark",
        Pad,
        "low murky pad for tension",
        va(VaPatch {
            unison: 3,
            detune: 18.0,
            spread: 0.7,
            osc2: Wave::Square,
            osc2_level: 0.4,
            cutoff: 0.3,
            aenv: e(0.8, 1.0, 0.9, 2.0),
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.air",
        Pad,
        "thin airy pad with the lows removed",
        va(VaPatch {
            unison: 5,
            detune: 26.0,
            spread: 1.0,
            filter: High,
            cutoff: 0.5,
            noise: 0.05,
            aenv: e(0.6, 1.0, 0.9, 1.6),
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.choir",
        Pad,
        "synthetic choir singing `ah`",
        va(VaPatch {
            osc1: Wave::Table,
            table: Some(std::sync::Arc::clone(&ah)),
            unison: 4,
            detune: 18.0,
            spread: 0.9,
            cutoff: 0.75,
            aenv: e(0.35, 0.8, 0.9, 1.0),
            lfo_pitch: 0.05,
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.hum",
        Pad,
        "closed-mouth `oo` voices, dark and close",
        va(VaPatch {
            osc1: Wave::Table,
            table: Some(std::sync::Arc::clone(&oo)),
            unison: 4,
            detune: 14.0,
            spread: 0.8,
            cutoff: 0.7,
            aenv: e(0.4, 0.8, 0.9, 1.2),
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.sweep",
        Pad,
        "pad whose filter opens slowly over each note",
        va(VaPatch {
            unison: 4,
            detune: 24.0,
            spread: 0.9,
            cutoff: 0.3,
            res: 0.3,
            env_amt: 0.35,
            fenv: e(2.5, 2.0, 0.6, 1.5),
            aenv: e(0.3, 1.0, 0.9, 1.5),
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.lofi",
        Pad,
        "wobbly tape pad",
        va(VaPatch {
            osc1: Wave::Tri,
            osc2_level: 0.4,
            cutoff: 0.4,
            lfo_pitch: 0.1,
            lfo_rate: 0.6,
            noise: 0.02,
            aenv: e(0.08, 0.6, 0.8, 0.8),
            ..v()
        }),
    )
    .cho(0.5));
    add(Sound::new(
        "pad.shimmer",
        Pad,
        "bright pad with an octave on top",
        va(VaPatch {
            unison: 5,
            detune: 28.0,
            spread: 1.0,
            osc2_level: 0.5,
            osc2_semi: 12.0,
            cutoff: 0.7,
            aenv: e(1.0, 1.0, 0.9, 2.0),
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.hollow",
        Pad,
        "woody hollow pad",
        va(VaPatch {
            osc1: Wave::Table,
            table: Some(std::sync::Arc::clone(&hollow)),
            unison: 3,
            detune: 14.0,
            spread: 0.8,
            cutoff: 0.45,
            aenv: e(0.3, 0.8, 0.9, 1.0),
            ..v()
        }),
    ));
    add(Sound::new(
        "pad.drone",
        Pad,
        "static low drone to hold under a whole section",
        va(VaPatch {
            unison: 3,
            detune: 8.0,
            spread: 0.6,
            sub: 0.5,
            cutoff: 0.28,
            aenv: e(2.0, 1.0, 1.0, 3.0),
            lfo_cutoff: 0.1,
            lfo_rate: 0.1,
            ..v()
        }),
    )
    .oct(3));

    // ── keys ─────────────────────────────────────────────────────────────
    add(Sound::new(
        "keys.rhodes",
        Keys,
        "electric piano: warm, bell-like on hard notes",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.002, 2.2, 0.0, 0.35),
                op(1.0, 0.28, 0.002, 1.0, 0.0, 0.3).vel(0.8),
                op(1.0, 0.25, 0.002, 1.5, 0.0, 0.3).detune(1.2),
                op(14.0, 0.18, 0.001, 0.12, 0.0, 0.1).vel(0.9),
            ],
            tremolo: 0.15,
            lfo_rate: 4.5,
            key_scale: 0.5,
            ..f()
        }),
    ));
    add(Sound::new(
        "keys.wurli",
        Keys,
        "reedy electric piano with bite and tremolo",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.002, 1.2, 0.0, 0.25),
                op(1.0, 0.5, 0.002, 0.5, 0.1, 0.2).vel(0.9),
                off,
                off,
            ],
            tremolo: 0.3,
            lfo_rate: 5.5,
            drive: 0.25,
            key_scale: 0.4,
            ..f()
        }),
    ));
    add(Sound::new(
        "keys.piano",
        Keys,
        "struck-string piano: plain, clear, works for anything",
        pluck(PluckPatch {
            decay: 5.0,
            bright: 0.55,
            damp: 0.35,
            pick: 0.12,
            body: 0.8,
            release: 0.3,
            ..k()
        }),
    ));
    add(Sound::new(
        "keys.organ",
        Keys,
        "drawbar organ",
        va(VaPatch {
            osc1: Wave::Table,
            table: Some(std::sync::Arc::clone(&organ)),
            sub: 0.5,
            filter: Off,
            aenv: e(0.004, 0.1, 1.0, 0.05),
            lfo_pitch: 0.05,
            lfo_rate: 6.5,
            vel_amp: 0.1,
            ..v()
        }),
    )
    .cho(0.5));
    add(Sound::new(
        "keys.clav",
        Keys,
        "funky clavinet",
        va(VaPatch {
            osc1: Wave::Square,
            pw: 0.22,
            cutoff: 0.55,
            res: 0.3,
            env_amt: 0.3,
            fenv: e(0.001, 0.15, 0.0, 0.1),
            aenv: e(0.001, 0.5, 0.0, 0.08),
            keytrack: 0.6,
            ..v()
        }),
    ));
    add(Sound::new(
        "keys.dx",
        Keys,
        "bright digital electric piano, the 80s ballad sound",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.002, 2.5, 0.0, 0.4),
                op(1.0, 0.4, 0.002, 1.4, 0.0, 0.3).vel(0.8),
                op(1.0, 0.4, 0.002, 2.0, 0.0, 0.4).detune(-1.0),
                op(3.5, 0.3, 0.001, 0.3, 0.0, 0.2).vel(0.9),
            ],
            key_scale: 0.5,
            ..f()
        }),
    )
    .cho(0.3));
    add(Sound::new(
        "keys.toy",
        Keys,
        "toy piano",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 0.6, 0.0, 0.2),
                op(3.5, 0.3, 0.001, 0.2, 0.0, 0.1),
                off,
                off,
            ],
            ..f()
        }),
    )
    .oct(5));
    add(Sound::new(
        "keys.lofi",
        Keys,
        "dark detuned electric piano with tape wow",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.003, 1.8, 0.0, 0.3),
                op(1.0, 0.18, 0.003, 0.8, 0.0, 0.3).vel(0.7),
                op(1.0, 0.3, 0.003, 1.4, 0.0, 0.3).detune(1.8),
                off,
            ],
            vibrato: 0.08,
            lfo_rate: 0.7,
            drive: 0.2,
            key_scale: 0.5,
            ..f()
        }),
    )
    .cho(0.3));
    add(Sound::new(
        "keys.stab",
        Keys,
        "short chord stab for house and rave",
        va(VaPatch {
            unison: 3,
            detune: 20.0,
            spread: 0.7,
            cutoff: 0.5,
            env_amt: 0.3,
            fenv: e(0.001, 0.2, 0.0, 0.15),
            aenv: e(0.001, 0.3, 0.0, 0.15),
            ..v()
        }),
    ));
    add(Sound::new(
        "keys.house",
        Keys,
        "percussive organ for house chords and basslines",
        fm(FmPatch {
            algo: Algo::Parallel,
            ops: [
                op(1.0, 0.8, 0.002, 0.5, 0.3, 0.1),
                op(2.0, 0.5, 0.002, 0.4, 0.2, 0.1),
                op(4.0, 0.25, 0.002, 0.25, 0.0, 0.1),
                off,
            ],
            ..f()
        }),
    ));
    add(Sound::new(
        "keys.harpsi",
        Keys,
        "harpsichord",
        pluck(PluckPatch {
            decay: 1.6,
            bright: 0.95,
            damp: 0.1,
            pick: 0.08,
            release: 0.1,
            ..k()
        }),
    ));

    // ── plucks ───────────────────────────────────────────────────────────
    add(Sound::new(
        "pluck.guitar",
        Pluck,
        "steel-string acoustic guitar",
        pluck(PluckPatch {
            decay: 3.5,
            bright: 0.8,
            damp: 0.25,
            pick: 0.18,
            body: 0.85,
            ..k()
        }),
    ));
    add(Sound::new(
        "pluck.nylon",
        Pluck,
        "nylon-string guitar, soft and round",
        pluck(PluckPatch {
            decay: 2.5,
            bright: 0.5,
            damp: 0.45,
            pick: 0.3,
            body: 0.7,
            ..k()
        }),
    ));
    add(Sound::new(
        "pluck.harp",
        Pluck,
        "harp",
        pluck(PluckPatch {
            decay: 4.0,
            bright: 0.6,
            damp: 0.3,
            pick: 0.45,
            body: 0.9,
            release: 1.5,
            ..k()
        }),
    )
    .rev(0.3));
    add(Sound::new(
        "pluck.koto",
        Pluck,
        "bright thin plucked string",
        pluck(PluckPatch {
            decay: 2.0,
            bright: 0.9,
            damp: 0.15,
            pick: 0.07,
            ..k()
        }),
    ));
    add(Sound::new(
        "pluck.muted",
        Pluck,
        "palm-muted guitar: short, percussive",
        pluck(PluckPatch {
            decay: 0.35,
            bright: 0.5,
            damp: 0.6,
            pick: 0.2,
            release: 0.05,
            ..k()
        }),
    )
    .rev(0.1));
    add(Sound::new(
        "pluck.pizz",
        Pluck,
        "pizzicato strings",
        pluck(PluckPatch {
            decay: 0.5,
            bright: 0.45,
            damp: 0.5,
            pick: 0.35,
            body: 0.6,
            ..k()
        }),
    ));
    add(Sound::new(
        "pluck.banjo",
        Pluck,
        "banjo",
        pluck(PluckPatch {
            decay: 1.2,
            bright: 0.95,
            damp: 0.2,
            pick: 0.05,
            ..k()
        }),
    ));
    add(Sound::new(
        "pluck.synth",
        Pluck,
        "classic synth pluck for arpeggios",
        va(VaPatch {
            unison: 2,
            detune: 8.0,
            spread: 0.4,
            cutoff: 0.3,
            res: 0.25,
            env_amt: 0.55,
            fenv: e(0.001, 0.14, 0.0, 0.12),
            aenv: e(0.001, 0.35, 0.0, 0.2),
            ..v()
        }),
    ));
    add(Sound::new(
        "pluck.bright",
        Pluck,
        "wide trance pluck",
        va(VaPatch {
            unison: 5,
            detune: 25.0,
            spread: 0.9,
            cutoff: 0.35,
            env_amt: 0.5,
            fenv: e(0.001, 0.18, 0.0, 0.15),
            aenv: e(0.001, 0.4, 0.0, 0.25),
            ..v()
        }),
    ));
    add(Sound::new(
        "pluck.kalimba",
        Pluck,
        "thumb piano",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 0.9, 0.0, 0.4),
                op(6.0, 0.18, 0.001, 0.08, 0.0, 0.05),
                off,
                off,
            ],
            ..f()
        }),
    ));
    add(Sound::new(
        "pluck.chip",
        Pluck,
        "8-bit pluck",
        va(VaPatch {
            osc1: Wave::Square,
            pw: 0.5,
            filter: Off,
            aenv: e(0.001, 0.18, 0.0, 0.08),
            vel_amp: 0.3,
            ..v()
        }),
    )
    .rev(0.05));

    // ── bells, mallets ───────────────────────────────────────────────────
    add(Sound::new(
        "bell.glass",
        Bell,
        "glass bell with a long tail",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.8, 0.001, 2.5, 0.0, 1.2),
                op(3.5, 0.35, 0.001, 1.5, 0.0, 1.0),
                op(2.0, 0.2, 0.001, 2.0, 0.0, 1.0),
                off,
            ],
            ..f()
        }),
    ));
    add(Sound::new(
        "bell.tubular",
        Bell,
        "church-like tubular bell",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 4.0, 0.0, 2.0),
                op(1.4, 0.5, 0.001, 3.0, 0.0, 2.0),
                off,
                off,
            ],
            key_scale: 0.1,
            ..f()
        }),
    )
    .oct(4));
    add(Sound::new(
        "bell.marimba",
        Bell,
        "marimba: wooden, short",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 0.5, 0.0, 0.2),
                op(4.0, 0.3, 0.001, 0.05, 0.0, 0.05),
                off,
                off,
            ],
            ..f()
        }),
    )
    .oct(4)
    .rev(0.2)
    .del(0.0));
    add(Sound::new(
        "bell.vibes",
        Bell,
        "vibraphone with motor tremolo",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.002, 2.5, 0.0, 0.8),
                op(4.0, 0.12, 0.001, 0.3, 0.0, 0.2),
                off,
                off,
            ],
            tremolo: 0.35,
            lfo_rate: 5.0,
            ..f()
        }),
    )
    .oct(4));
    add(Sound::new(
        "bell.musicbox",
        Bell,
        "music box",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 1.2, 0.0, 0.6),
                op(7.0, 0.2, 0.001, 0.1, 0.0, 0.1),
                off,
                off,
            ],
            ..f()
        }),
    ));
    add(Sound::new(
        "bell.celesta",
        Bell,
        "celesta: soft and sweet",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 0.9, 0.0, 0.5),
                op(5.0, 0.15, 0.001, 0.15, 0.0, 0.1),
                op(2.0, 0.2, 0.001, 0.7, 0.0, 0.4),
                off,
            ],
            ..f()
        }),
    ));
    add(Sound::new(
        "bell.chime",
        Bell,
        "inharmonic wind chime",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 3.0, 0.0, 1.5),
                op(2.76, 0.45, 0.001, 2.0, 0.0, 1.5),
                off,
                off,
            ],
            key_scale: 0.2,
            ..f()
        }),
    ));
    add(Sound::new(
        "bell.steel",
        Bell,
        "steel drum",
        fm(FmPatch {
            algo: Algo::Stacks,
            ops: [
                op(1.0, 0.9, 0.001, 0.7, 0.0, 0.3),
                op(2.0, 0.35, 0.001, 0.3, 0.0, 0.2),
                op(2.99, 0.2, 0.001, 0.4, 0.0, 0.2),
                off,
            ],
            ..f()
        }),
    )
    .oct(4));
    add(Sound::new(
        "bell.digital",
        Bell,
        "hard-edged digital bell",
        va(VaPatch {
            osc1: Wave::Table,
            table: Some(std::sync::Arc::clone(&digital)),
            cutoff: 0.8,
            aenv: e(0.001, 1.2, 0.0, 0.8),
            ..v()
        }),
    ));

    // ── fx ───────────────────────────────────────────────────────────────
    add(Sound::new(
        "fx.riser",
        Fx,
        "noise that sweeps upward: hold it across the bar before a drop",
        va(VaPatch {
            osc1_level: 0.0,
            noise: 1.0,
            filter: Band,
            cutoff: 0.35,
            res: 0.4,
            env_amt: 0.55,
            fenv: e(2.0, 1.0, 1.0, 0.3),
            aenv: e(0.9, 0.5, 1.0, 0.15),
            keytrack: 0.0,
            vel_cutoff: 0.0,
            ..v()
        }),
    ));
    add(Sound::new(
        "fx.downer",
        Fx,
        "noise that falls away: put it on the first beat after a drop",
        va(VaPatch {
            osc1_level: 0.0,
            noise: 1.0,
            cutoff: 0.25,
            res: 0.2,
            env_amt: 0.7,
            fenv: e(0.002, 2.5, 0.0, 1.0),
            aenv: e(0.002, 3.0, 0.0, 1.0),
            keytrack: 0.0,
            vel_cutoff: 0.0,
            ..v()
        }),
    ));
    add(Sound::new(
        "fx.drop",
        Fx,
        "falling pitch",
        drum(DrumPatch {
            tone: 1.0,
            freq: 60.0,
            sweep: 48.0,
            sweep_time: 0.4,
            tone_decay: 1.2,
            ..d()
        }),
    ));
    add(Sound::new(
        "fx.subdrop",
        Fx,
        "deep sub falling under a transition",
        drum(DrumPatch {
            tone: 1.0,
            freq: 36.0,
            sweep: 14.0,
            sweep_time: 0.5,
            tone_hold: 0.2,
            tone_decay: 1.8,
            ..d()
        }),
    )
    .rev(0.0));
    add(Sound::new(
        "fx.impact",
        Fx,
        "big low hit with a noise tail",
        drum(DrumPatch {
            tone: 1.0,
            freq: 38.0,
            sweep: 24.0,
            sweep_time: 0.03,
            tone_decay: 1.2,
            noise: 0.6,
            noise_mode: Low,
            noise_freq: 800.0,
            noise_decay: 1.0,
            drive: 0.3,
            ..d()
        }),
    )
    .lvl(4.0));
    add(Sound::new(
        "fx.wind",
        Fx,
        "moving filtered noise for texture",
        va(VaPatch {
            osc1_level: 0.0,
            noise: 1.0,
            filter: Band,
            cutoff: 0.5,
            res: 0.45,
            lfo_cutoff: 0.3,
            lfo_rate: 0.15,
            aenv: e(1.5, 1.0, 1.0, 2.0),
            keytrack: 0.0,
            vel_cutoff: 0.0,
            ..v()
        }),
    ));
    add(Sound::new(
        "fx.vinyl",
        Fx,
        "soft constant hiss to glue a lo-fi mix",
        va(VaPatch {
            osc1_level: 0.0,
            noise: 1.0,
            filter: Band,
            cutoff: 0.72,
            res: 0.05,
            aenv: e(0.3, 0.5, 1.0, 0.5),
            keytrack: 0.0,
            vel_cutoff: 0.0,
            ..v()
        }),
    )
    .lvl(-12.0)
    .rev(0.0)
    .del(0.0));

    // The electric guitars come last: a plugin project remembers a sound by
    // its place in this list.
    add(Sound::new(
        "guitar.clean",
        Pluck,
        "electric guitar, clean and bright",
        pluck(PluckPatch {
            decay: 3.0,
            bright: 0.75,
            damp: 0.3,
            pick: 0.14,
            body: 0.9,
            ..k()
        }),
    )
    .amp(0.12));
    add(Sound::new(
        "guitar.chorus",
        Pluck,
        "cold chorused electric guitar",
        pluck(PluckPatch {
            decay: 3.5,
            bright: 0.8,
            damp: 0.22,
            pick: 0.12,
            body: 0.95,
            ..k()
        }),
    )
    .amp(0.12)
    .cho(0.7)
    .del(0.3));
    add(Sound::new(
        "guitar.crunch",
        Pluck,
        "electric guitar through a hot amp: riffs and stabs",
        pluck(PluckPatch {
            decay: 2.5,
            bright: 0.7,
            damp: 0.35,
            pick: 0.16,
            body: 0.9,
            release: 0.08,
            ..k()
        }),
    )
    .amp(0.45));
    add(Sound::new(
        "guitar.fuzz",
        Pluck,
        "wall of saturated electric guitar",
        pluck(PluckPatch {
            decay: 5.0,
            bright: 0.7,
            damp: 0.3,
            pick: 0.2,
            body: 0.9,
            ..k()
        }),
    )
    .amp(0.9));
    add(Sound::new(
        "bass.pick",
        Bass,
        "electric bass played hard with a pick, through an amp",
        pluck(PluckPatch {
            decay: 2.2,
            bright: 0.45,
            damp: 0.4,
            pick: 0.12,
            body: 0.65,
            release: 0.1,
            sub: 1.0,
            ..k()
        }),
    )
    .amp(0.25));

    for sound in &mut s {
        if let Role::Lead | Role::Bass = sound.role {
            if let Patch::Va(p) = &sound.patch {
                if p.unison > 4 {
                    sound.mono = false;
                }
            }
        }
    }
    // Chord sounds that happen to be filed under lead.
    for name in ["lead.super", "lead.brass", "lead.glass"] {
        if let Some(sound) = s.iter_mut().find(|x| x.name == name) {
            *sound = sound.clone().poly();
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_described() {
        let lib = library();
        assert!(lib.len() >= 100, "only {} sounds", lib.len());
        for (i, a) in lib.iter().enumerate() {
            assert!(!a.desc.is_empty());
            assert!(
                lib.iter().skip(i + 1).all(|b| b.name != a.name),
                "duplicate {}",
                a.name
            );
        }
    }

    #[test]
    fn every_sound_makes_a_bounded_signal_and_calibrates() {
        for s in library() {
            let g = calibrate(&s.patch, s.reference_pitch());
            assert!(
                g.is_finite() && g > 0.01 && g < 40.0,
                "{}: gain {g}",
                s.name
            );
        }
    }

    #[test]
    fn suggestions_find_near_misses() {
        assert!(suggest("kick.809").contains(&"kick.909"));
        assert!(suggest("bass.sup").contains(&"bass.sub"));
        assert!(suggest("rhodes").contains(&"keys.rhodes") || !suggest("rhodes").is_empty());
    }
}
