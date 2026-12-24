//! Bouncing a song to files: the finished mix, the mix before mastering, and
//! stems that add up to either one.
//!
//! Everything comes out of the same performance. The engine plays the whole
//! song each time — so the kick still ducks a bass that is bounced alone, and
//! chance falls the same way — and only what is recorded differs.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::compile::compile;
use crate::engine::{Capture, Engine, Fired, MoveKnob, PlayMode, Program, Shared, Split};
use crate::master::{CEILING_DB, Master, master};
use crate::model::Song;
use crate::render::RENDER_RATE;
use crate::sounds::Role;
use crate::wav::{Depth, WavWriter, write_wav};

/// Half an hour; longer is a mistake in the arrangement.
const MAX_SECONDS: usize = 1800;
/// Frames over which the very end is faded, so a cut tail does not click.
const FADE: usize = 1024;
const BLOCK: usize = 512;

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub rate: u32,
    /// `None` picks 24 bit for finished audio and float for anything that
    /// has not been through the master.
    pub depth: Option<Depth>,
    /// Loudness to master to; `None` keeps the song's own.
    pub lufs: Option<f32>,
    /// dBTP.
    pub ceiling: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rate: RENDER_RATE,
            depth: None,
            lufs: None,
            ceiling: CEILING_DB,
        }
    }
}

impl Settings {
    pub fn depth(&self, mastered: bool) -> Depth {
        self.depth.unwrap_or(if mastered {
            Depth::Pcm24
        } else {
            Depth::Float32
        })
    }
}

/// Play the program once through at full speed, handing over every block of
/// what was recorded. Returns true when the song was cut at the length limit.
fn perform(
    program: &Arc<Program>,
    rate: u32,
    split: &Split,
    mut sink: impl FnMut(&Capture) -> io::Result<()>,
) -> io::Result<(Vec<Fired>, bool)> {
    let mut engine = Engine::new(rate as f32, Arc::new(Shared::default()));
    drop(engine.load(Arc::clone(program)));
    engine.enable_capture(split);
    engine.play(0, PlayMode::Once);
    let mut block = [0.0f32; BLOCK * 2];
    let (mut frames, mut tail, mut quiet) = (0, 0, 0);
    let mut truncated = false;
    while !program.rows.is_empty() {
        engine.process(&mut block, 2);
        frames += BLOCK;
        let playing = engine.is_playing();
        if let Some(c) = engine.capture_mut() {
            sink(c)?;
            c.clear_audio();
        }
        if !playing {
            // Let reverb and delay tails finish, but not forever.
            let peak = block.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            quiet = if peak < 0.0002 { quiet + 1 } else { 0 };
            tail += BLOCK;
            if quiet > 8 || tail > rate as usize * 12 {
                break;
            }
        }
        if frames >= MAX_SECONDS * rate as usize {
            truncated = playing;
            break;
        }
    }
    let fired = engine
        .capture_mut()
        .map(|c| std::mem::take(&mut c.fired))
        .unwrap_or_default();
    Ok((fired, truncated))
}

/// The song played once: its mix before and after the master chain.
#[derive(Debug)]
pub struct Bounce {
    pub program: Arc<Program>,
    pub settings: Settings,
    /// Interleaved stereo before the master chain.
    pub mix: Vec<f32>,
    pub master: Master,
    /// The notes that sounded.
    pub fired: Vec<Fired>,
    pub truncated: bool,
}

#[derive(Debug)]
pub struct Stem {
    pub path: PathBuf,
    pub peak: f32,
    /// Samples over full scale, cut off by the file format.
    pub clipped: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StemPlan {
    /// One per instrument, not one per group.
    pub each: bool,
    /// Leave the master chain off.
    pub premaster: bool,
    /// Reverb and delay as stems of their own.
    pub returns: bool,
}

impl Bounce {
    pub fn new(song: &Song, settings: Settings) -> io::Result<Self> {
        let program = Arc::new(compile(song));
        let mut mix = Vec::new();
        let (fired, truncated) = perform(&program, settings.rate, &Split::default(), |c| {
            mix.extend_from_slice(&c.mix);
            Ok(())
        })?;
        fade_end(0, mix.len() / 2, &mut mix);
        let master = master(&mix, settings.rate, settings.lufs, settings.ceiling);
        Ok(Self {
            program,
            settings,
            mix,
            master,
            fired,
            truncated,
        })
    }

    pub fn frames(&self) -> usize {
        self.mix.len() / 2
    }

    pub fn seconds(&self) -> f32 {
        self.frames() as f32 / self.settings.rate as f32
    }

    /// Write the finished mix.
    pub fn write_mix(&self, path: &Path) -> io::Result<()> {
        let mut out = self.mix.clone();
        self.master.apply(0, &mut out);
        write_wav(path, &out, self.settings.rate, self.settings.depth(true)).map(drop)
    }

    /// Write the mix as it was before the master chain. Returns how many
    /// samples were over full scale.
    pub fn write_premaster(&self, path: &Path) -> io::Result<u64> {
        write_wav(
            path,
            &self.mix,
            self.settings.rate,
            self.settings.depth(false),
        )
    }

    /// Write one file per stem into `dir`. All are as long as the mix and
    /// begin where it begins, and together they are the mix.
    pub fn write_stems(&self, song: &Song, dir: &Path, plan: StemPlan) -> io::Result<Vec<Stem>> {
        std::fs::create_dir_all(dir)?;
        let (mut names, bus_of) = assign(song, &self.program, plan.each);
        let split = Split {
            bus_of,
            buses: names.len(),
            returns: plan.returns,
        };
        let sends = |knob: MoveKnob, own: fn(&crate::engine::Channel) -> f32| {
            plan.returns
                && (self.program.channels.iter().any(|c| own(c) > 0.0)
                    || (self.program.rows.iter().flat_map(|r| &r.moves))
                        .any(|m| m.knob == knob && m.points.iter().any(|p| *p > 0.0)))
        };
        let reverb = sends(MoveKnob::Reverb, |c| c.reverb);
        let delay = sends(MoveKnob::Delay, |c| c.delay);
        names.extend(reverb.then(|| "fx-reverb".to_string()));
        names.extend(delay.then(|| "fx-delay".to_string()));

        let depth = self.settings.depth(!plan.premaster);
        let mut files = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let name = crate::packs::clean_name(name);
            let path = dir.join(format!("{:02}-{name}.wav", i + 1));
            let w = WavWriter::create(&path, self.frames(), self.settings.rate, depth)?;
            files.push((path, w, 0.0f32));
        }
        let mut at = 0;
        let mut buf = Vec::new();
        perform(&self.program, self.settings.rate, &split, |c| {
            let returns = [(reverb, &c.reverb[..]), (delay, &c.delay[..])];
            let audio = (0..split.buses)
                .map(|i| c.stem(i))
                .chain(returns.into_iter().filter(|r| r.0).map(|r| r.1));
            for (samples, (_, w, peak)) in audio.zip(&mut files) {
                buf.clear();
                buf.extend_from_slice(samples);
                fade_end(at, self.frames(), &mut buf);
                if !plan.premaster {
                    self.master.apply(at, &mut buf);
                }
                *peak = buf.iter().fold(*peak, |m, s| m.max(s.abs()));
                w.write(&buf)?;
            }
            at += c.mix.len() / 2;
            Ok(())
        })?;
        files
            .into_iter()
            .map(|(path, w, peak)| {
                Ok(Stem {
                    path,
                    peak,
                    clipped: w.finish()?,
                })
            })
            .collect()
    }
}

/// Fade the part of `samples` (which begins at frame `at`) that falls in the
/// last moments of a bounce `frames` long.
fn fade_end(at: usize, frames: usize, samples: &mut [f32]) {
    let from = frames.saturating_sub(FADE);
    for (i, f) in samples.chunks_exact_mut(2).enumerate() {
        if at + i >= from {
            let g = frames.saturating_sub(at + i) as f32 / FADE as f32;
            f[0] *= g.min(1.0);
            f[1] *= g.min(1.0);
        }
    }
}

/// The four groups stem splitters use, plus effects.
fn group(role: Role) -> &'static str {
    match role {
        Role::Kick | Role::Snare | Role::Hat | Role::Perc => "drums",
        Role::Bass => "bass",
        Role::Pad | Role::Keys => "chords",
        Role::Lead | Role::Pluck | Role::Bell => "melody",
        Role::Fx => "fx",
    }
}

/// Stem names, and the stem each channel goes to. Instruments the song never
/// plays get no stem of their own.
fn assign(song: &Song, program: &Program, each: bool) -> (Vec<String>, Vec<usize>) {
    let mut names: Vec<String> = Vec::new();
    let mut bus_of = Vec::new();
    for (i, chan) in program.channels.iter().enumerate() {
        let played = (program.rows.iter().flat_map(|r| &r.events)).any(|e| e.chan as usize == i);
        if !played {
            bus_of.push(usize::MAX);
            continue;
        }
        let name = if each {
            song.insts.get(i).map_or(chan.name.as_str(), |s| &s.name)
        } else {
            group(chan.role)
        };
        let bus = names.iter().position(|n| n == name).unwrap_or_else(|| {
            names.push(name.to_string());
            names.len() - 1
        });
        bus_of.push(bus);
    }
    (names, bus_of)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::load;
    use crate::synth::sample::load_wav;

    /// Everything that used to make stems differ from the mix: ducking,
    /// chance, humanised timing, choke groups, noise, sends that move.
    const HARD: &str = "bpm 140\nswing 0.6\ninst k kick.909\ninst h hat.closed human=1 reverb=0.3\ninst o hat.open\ninst b bass.reese duck=0.9 delay=0.3 eqlow=4 eqmid=-6 eqfreq=400\ninst p pad.warm reverb=0.6 comp=-24 makeup=3 duck=0.8 duckby=o duckrel=300\ninst idle lead.saw\npattern a\n  k x . x .\n  h x?50 x?50 x?50 x?50 x x?50 x x?30\n  o . . x?60 .\n  b 1 3?50 5 1'\n  p @ _ . .\nsong\n  one: a x2\n  two: a x2 p.reverb=0>0.9 b.level=0>-40\n";

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("doinu-{name}-{}", std::process::id()))
    }

    fn read(path: &Path) -> Vec<f32> {
        let d = load_wav(path).unwrap();
        d.l.iter().zip(&d.r).flat_map(|(l, r)| [*l, *r]).collect()
    }

    #[test]
    fn stems_add_up_to_the_mix() {
        let song = load(HARD).unwrap();
        let settings = Settings {
            depth: Some(Depth::Float32),
            lufs: Some(-10.0),
            ..Settings::default()
        };
        let bounce = Bounce::new(&song, settings).unwrap();
        let dir = temp("null");
        for bits in 0..8 {
            let plan = StemPlan {
                each: bits & 1 > 0,
                premaster: bits & 2 > 0,
                returns: bits & 4 > 0,
            };
            let dir = dir.join(bits.to_string());
            let stems = bounce.write_stems(&song, &dir, plan).unwrap();
            assert_eq!(
                stems.len(),
                if plan.each { 5 } else { 3 } + if plan.returns { 2 } else { 0 }
            );
            let mix = dir.join("mix.wav");
            if plan.premaster {
                bounce.write_premaster(&mix).unwrap();
            } else {
                bounce.write_mix(&mix).unwrap();
            }
            let mut left = read(&mix);
            let loudest = left.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            for s in &stems {
                assert!(s.peak > 1e-4, "{} is silent", s.path.display());
                let audio = read(&s.path);
                assert_eq!(audio.len(), left.len());
                left.iter_mut().zip(audio).for_each(|(a, b)| *a -= b);
            }
            let residual = left.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            // 80 dB down is inaudible under the mix.
            assert!(residual < loudest * 1e-4, "{plan:?}: {residual}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_target_is_met_and_the_ceiling_holds() {
        let song = load(HARD).unwrap();
        for (rate, lufs) in [(48_000, -16.0), (44_100, -11.0), (96_000, -14.0)] {
            let settings = Settings {
                rate,
                lufs: Some(lufs),
                ..Settings::default()
            };
            let b = Bounce::new(&song, settings).unwrap();
            let mut out = b.mix.clone();
            b.master.apply(0, &mut out);
            let m = crate::meter::measure(&out, rate);
            assert!((m.integrated - lufs).abs() < 0.2, "{rate}: {m:?}");
            assert!(m.true_peak <= CEILING_DB + 0.01, "{rate}: {m:?}");
        }
    }

    #[test]
    fn the_same_notes_sound_at_every_rate() {
        let song = load(HARD).unwrap();
        let notes = |rate| {
            let settings = Settings {
                rate,
                ..Settings::default()
            };
            let b = Bounce::new(&song, settings).unwrap();
            b.fired
                .iter()
                .map(|f| (f.row, f.event.chan, (f.event.beat * 1000.0).round() as i64))
                .collect::<Vec<_>>()
        };
        assert_eq!(notes(44_100), notes(96_000));
    }

    #[test]
    fn a_fade_out_stays_faded_under_the_tail() {
        let song = load("bpm 120\ninst p pad.warm reverb=0 delay=0\npattern a\n  p @\nsong\n  out: a x2 p.level=0>-40\n").unwrap();
        let b = Bounce::new(&song, Settings::default()).unwrap();
        let end = 4 * 48_000 * 2;
        let peak = |s: &[f32]| s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(
            peak(&b.mix[end..]) < peak(&b.mix[..end]) * 0.05,
            "the tail came back at {}",
            peak(&b.mix[end..])
        );
    }

    #[test]
    fn an_empty_song_bounces_to_an_empty_file() {
        let b = Bounce::new(&Song::default(), Settings::default()).unwrap();
        assert_eq!(b.frames(), 0);
    }

    #[test]
    fn a_synth_opens_across_a_section() {
        let song = |motion: &str| {
            load(&format!("bpm 120\ninst b bass.saw human=0\npattern a\n  b 1 1 1 1\nsong\n  s: a x4 {motion}\n")).unwrap()
        };
        // Energy of the difference between neighbours: how bright it is.
        let bright = |s: &[f32]| {
            let e: f32 = s.iter().map(|x| x * x).sum();
            let d: f32 = s.windows(3).map(|w| (w[2] - w[0]).powi(2)).sum();
            d / e.max(1e-9)
        };
        let bar = 2 * 48_000 * 2;
        let ends = |motion: &str| {
            let mix = Bounce::new(&song(motion), Settings::default()).unwrap().mix;
            (bright(&mix[..bar]), bright(&mix[3 * bar..4 * bar]))
        };
        let (a, b) = ends("b.cutoff=0.2>0.9");
        assert!(b > a * 5.0, "{a} {b}");
        let (a, b) = ends("b.cutoff=0.2>0.9>0.2:smooth");
        assert!((a / b).max(b / a) < 2.0, "{a} {b}");
    }

    #[test]
    fn every_knob_of_every_sound_can_move() {
        std::thread::scope(|scope| {
            let sounds = crate::sounds::library();
            for part in sounds.chunks(sounds.len().div_ceil(4)) {
                scope.spawn(move || {
                    for sound in part {
                        let motions: String = (sound.patch.knobs().iter())
                            .filter(|k| !crate::model::FIXED_KNOBS.contains(&k.name))
                            .map(|k| format!(" a.{}={}>{}>{}", k.name, k.min, k.max, k.min))
                            .collect();
                        let song = load(&format!(
                            "bpm 200\ninst a {}\npattern p\n  a x x x x\nsong\n  s: p{motions}\n",
                            sound.name
                        ))
                        .unwrap_or_else(|d| panic!("{}: {d:?}", sound.name));
                        let b = Bounce::new(&song, Settings::default()).unwrap();
                        assert!(b.mix.iter().all(|x| x.is_finite()), "{}", sound.name);
                    }
                });
            }
        });
    }

    #[test]
    fn any_instrument_can_duck_another() {
        let level = |opts: &str| {
            let song = load(&format!("bpm 60\ninst c clap.808 level=-40 human=0\ninst p pad.warm reverb=0 human=0 {opts}\npattern a\n  c . . x .\n  p 1\n")).unwrap();
            let mix = Bounce::new(&song, Settings::default()).unwrap().mix;
            // Just before the clap, just after it, and a second later.
            [1.8f32, 2.06, 2.9].map(|t| {
                let i = (t * 48_000.0) as usize * 2;
                let e: f32 = mix[i..i + 9600].iter().map(|x| x * x).sum();
                (e / 9600.0).sqrt()
            })
        };
        let [before, during, after] = level("duck=0.9 duckby=c duckrel=300");
        let [plain_before, plain_during, plain_after] = level("duck=0.9");
        assert!((before / plain_before - 1.0).abs() < 0.05);
        assert!(during < plain_during * 0.5, "{during} {plain_during}");
        assert!(after > plain_after * 0.8, "{after} {plain_after}");
        let bad = load("inst p pad.warm duckby=p\npattern a\n  p 1\n").unwrap_err();
        assert!(bad[0].message.contains("cannot duck itself"), "{bad:?}");
    }
}
