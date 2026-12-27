//! The command line: everything an agent does without opening the tracker.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};

use crate::analyze::{lint, mix_report, mix_warnings};
use crate::audio::{Audio, Cmd};
use crate::bounce::{Bounce, Settings, StemPlan};
use crate::compile::compile;
use crate::engine::PlayMode;
use crate::model::{Diag, Severity, Song};
use crate::parse::parse;
use crate::render::render;
use crate::sounds::{self, CHANNEL_KNOBS, Role};
use crate::theory::Key;
use crate::wav::{Depth, write_wav};
use crate::write::{number, write};

pub const GUIDE: &str = include_str!("../GUIDE.md");

pub const USAGE: &str = "\
doinu — a terminal tracker and agentic music station

  doinu [FILE]              open the tracker (creates FILE if it is new)
  doinu guide               how to write a song: the whole language, for agents
  doinu sounds [QUERY]      list the sound library; give a name for its knobs
  doinu styles              list the starter songs
  doinu new STYLE [-o FILE] [--key \"D minor\"] [--bpm N]
                            write a starter song in a style
  doinu check FILE          parse and lint; every mistake with its line and fix
  doinu analyze FILE        render and report the mix in numbers
  doinu review FILE         a teacher's and a producer's notes: melody against
                            the chords, leaps, dynamics, register, arrangement
  doinu render FILE [-o OUT.wav] [AUDIO]
                            bounce the finished mix to a WAV file
  doinu play FILE [--watch] play in the terminal; --watch reloads on save
  doinu ask FILE \"PROMPT\" [--new] [--polish]
                            have Claude Code write or change the song from a
                            sentence; every draft is checked before it is kept
  doinu stems FILE [-o DIR] [--each] [--premaster] [--returns] [AUDIO]
                            bounce drums, bass, chords and melody to separate
                            WAV files that add up to the mix. --each: one per
                            instrument; --premaster: without the master chain;
                            --returns: reverb and delay as stems of their own
  doinu midi FILE [-o OUT.mid]
                            a track per instrument, tempo map, section markers
  doinu export FILE [-o DIR] [AUDIO]
                            everything a DAW session needs in one folder: mix,
                            premaster, a stem per instrument, a .dawproject
                            session, MIDI, a sheet
                            AUDIO: --rate 44100|48000|88200|96000
                            --bits 16|24|32f   --lufs -14 (master to a loudness)
                            --ceiling -1 (highest true peak, dBTP)
  doinu sample FILE.wav     describe a recording and how to use it in a song
  doinu chop FILE.wav [--slices N] [-o DIR]
                            cut a recording into separate WAV files: at its
                            hits, or into N equal parts
  doinu devices             list sound cards and MIDI keyboards; choose them in the
                            tracker (⚙, ctrl-a)
  doinu packs               list free sample packs and which are installed
  doinu packs get NAME… | --starter | --all
                            download packs into ~/.doinu/samples
  doinu packs remove NAME   delete an installed pack
";

/// A starter song: name, one-line description, source.
pub const STYLES: &[(&str, &str, &str)] = &[
    (
        "lofi",
        "dusty hip-hop: swung drums, electric piano, upright bass",
        include_str!("../songs/lofi.doinu"),
    ),
    (
        "house",
        "four-on-the-floor, organ bass, chord stabs",
        include_str!("../songs/house.doinu"),
    ),
    (
        "techno",
        "driving kick, acid line, sparse and dark",
        include_str!("../songs/techno.doinu"),
    ),
    (
        "synthwave",
        "80s drive: gated snare, eighth-note bass, wide pads",
        include_str!("../songs/synthwave.doinu"),
    ),
    (
        "trap",
        "808 bass, rolling hats, half-time snare",
        include_str!("../songs/trap.doinu"),
    ),
    (
        "dnb",
        "fast breakbeat, reese bass, airy pads",
        include_str!("../songs/dnb.doinu"),
    ),
    (
        "ambient",
        "no drums: slow pads, bells, long reverb",
        include_str!("../songs/ambient.doinu"),
    ),
    (
        "chiptune",
        "8-bit leads, arpeggios, noise drums",
        include_str!("../songs/chiptune.doinu"),
    ),
    (
        "funk",
        "syncopated bass, clavinet, tight drums",
        include_str!("../songs/funk.doinu"),
    ),
    (
        "ballad",
        "piano, strings and a gentle beat in 4/4",
        include_str!("../songs/ballad.doinu"),
    ),
];

fn read(path: &Path) -> Result<String> {
    // Samples are looked up beside the song that names them.
    sounds::set_song_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    );
    std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
}

/// Parse and lint. Returns the song only when it has no errors.
pub fn check_source(src: &str) -> (Option<Song>, Vec<Diag>) {
    let (song, mut diags) = parse(src);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        return (None, diags);
    }
    diags.extend(lint(&song));
    (Some(song), diags)
}

fn print_diags(diags: &[Diag]) {
    for d in diags {
        println!("{d}");
    }
}

fn summary(song: &Song) -> String {
    let rows = song.effective_rows();
    let bars: usize = rows.iter().map(|r| crate::compile::row_bars(song, r)).sum();
    let seconds = song.seconds() as f32;
    format!(
        "{} instruments, {} patterns, {} sections, {bars} bars, {}:{:02} at {} bpm in {} {}",
        song.insts.len(),
        song.patterns.len(),
        rows.len(),
        seconds as u32 / 60,
        seconds as u32 % 60,
        number(song.bpm),
        crate::theory::pc_name(song.key.root),
        song.key.scale_name
    )
}

/// Returns the process exit code.
fn check(path: &Path) -> Result<i32> {
    let (song, diags) = check_source(&read(path)?);
    print_diags(&diags);
    match song {
        Some(song) => {
            println!("ok: {}", summary(&song));
            Ok(0)
        }
        None => {
            let errors = diags
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .count();
            println!(
                "{errors} error{} — fix and run `doinu check` again",
                if errors == 1 { "" } else { "s" }
            );
            Ok(1)
        }
    }
}

fn load_checked(path: &Path) -> Result<Song> {
    let (song, diags) = check_source(&read(path)?);
    print_diags(&diags);
    song.ok_or_else(|| anyhow!("{} has errors", path.display()))
}

/// Everything a second pair of ears would say, for an agent to act on.
fn review_cmd(path: &Path) -> Result<i32> {
    let source =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    sounds::set_song_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    );
    let r = crate::ai::review(&source);
    for (title, lines) in [
        ("errors — the song does not load", &r.errors),
        ("warnings — it sounds worse than it should", &r.warnings),
        ("notes — what would make it better music", &r.craft),
    ] {
        if !lines.is_empty() {
            println!("{title}:");
            for l in lines {
                println!("  - {l}");
            }
            println!();
        }
    }
    if r.errors.is_empty() && r.warnings.is_empty() && r.craft.is_empty() {
        println!("nothing to improve that doinu can measure: now it is a matter of taste");
    }
    Ok(i32::from(!r.errors.is_empty()))
}

fn analyze(path: &Path) -> Result<i32> {
    let song = load_checked(path)?;
    println!("{}", summary(&song));
    let program = Arc::new(compile(&song));
    println!("{}", crate::analyze::harmony_report(&song, &program));
    let r = render(&program, 1800.0);
    println!("{}", mix_report(&program, &r));
    Ok(0)
}

fn ask(path: &Path, prompt: Option<&str>, fresh: bool, polish: bool) -> Result<i32> {
    let prompt = prompt
        .filter(|p| !p.starts_with("--") && !p.trim().is_empty())
        .ok_or_else(|| {
            anyhow!("ask for what? e.g. `doinu ask song.doinu \"a slow lo-fi beat in D minor\"`")
        })?;
    sounds::set_song_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    );
    let current = if fresh {
        None
    } else {
        std::fs::read_to_string(path).ok()
    };
    let req = crate::ai::Request {
        prompt: prompt.to_string(),
        current,
        polish: fresh || polish,
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let started = std::time::Instant::now();
    let outcome = crate::ai::compose(
        &crate::ai::ClaudeCode::from_env(),
        &req,
        &cancel,
        &mut |stage| match stage {
            crate::ai::Stage::Writing { round: 1, .. } => eprintln!("asking Claude…"),
            crate::ai::Stage::Writing { round, fixing } => {
                eprintln!(
                    "draft {} had {fixing} problems; sent back ({:.0}s)",
                    round - 1,
                    started.elapsed().as_secs_f32()
                );
            }
            crate::ai::Stage::Checking { round } => {
                eprintln!(
                    "checking draft {round} ({:.0}s)",
                    started.elapsed().as_secs_f32()
                );
            }
            crate::ai::Stage::Polishing { notes } => {
                eprintln!(
                    "clean; one more pass over {notes} producer's notes ({:.0}s)",
                    started.elapsed().as_secs_f32()
                );
            }
        },
    )
    .map_err(|e| anyhow!(e))?;
    std::fs::write(path, &outcome.source)
        .with_context(|| format!("cannot write {}", path.display()))?;
    println!("{}", outcome.summary);
    if let (Some(song), _) = check_source(&outcome.source) {
        println!("{}", summary(&song));
    }
    println!(
        "wrote {} after {} draft{} in {:.0}s",
        path.display(),
        outcome.rounds,
        if outcome.rounds == 1 { "" } else { "s" },
        started.elapsed().as_secs_f32()
    );
    for w in &outcome.left {
        println!("still open: {w}");
    }
    Ok(0)
}

/// Flags shared by the commands that write audio.
#[derive(Debug, Default)]
struct BounceArgs {
    out: Option<PathBuf>,
    settings: Settings,
    plan: StemPlan,
}

fn bounce_args(command: &str, args: &[String]) -> Result<BounceArgs> {
    let mut b = BounceArgs::default();
    let stems = command == "stems";
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .map(String::as_str)
                .ok_or_else(|| anyhow!("`{a}` needs a value"))
        };
        let within = |v: &str, lo: f32, hi: f32| {
            v.parse::<f32>()
                .ok()
                .filter(|n| (lo..=hi).contains(n))
                .ok_or_else(|| anyhow!("`{a} {v}`: expected {lo} to {hi}"))
        };
        match a.as_str() {
            "-o" | "--out" => b.out = Some(PathBuf::from(value()?)),
            "--rate" => {
                let v = value()?;
                b.settings.rate = [44_100, 48_000, 88_200, 96_000]
                    .into_iter()
                    .find(|r| r.to_string() == v)
                    .ok_or_else(|| {
                        anyhow!("`--rate {v}`: expected 44100, 48000, 88200 or 96000")
                    })?;
            }
            "--bits" => {
                let v = value()?;
                b.settings.depth = Some(
                    Depth::parse(v)
                        .ok_or_else(|| anyhow!("`--bits {v}`: expected 16, 24 or 32f"))?,
                );
            }
            "--lufs" => b.settings.lufs = Some(within(value()?, -40.0, -5.0)?),
            "--ceiling" => b.settings.ceiling = within(value()?, -20.0, 0.0)?,
            "--each" if stems => b.plan.each = true,
            "--premaster" if stems => b.plan.premaster = true,
            "--returns" if stems => b.plan.returns = true,
            other => bail!("`doinu {command}` does not know `{other}` — see `doinu help`"),
        }
    }
    Ok(b)
}

/// What the master did, and where it fell short of what was asked.
fn print_master(b: &Bounce) {
    let (m, s) = (&b.master, &b.settings);
    println!("{}", crate::export::loudness_text(&m.loudness));
    if b.truncated {
        println!("warning: cut at half an hour; the song is longer");
    }
    if let Some(want) = s.lufs {
        if (m.loudness.integrated - want).abs() > 0.3 {
            println!(
                "warning: {want} LUFS is out of reach under a {} dBTP ceiling; this is as close as the limiter gets",
                s.ceiling
            );
        }
        if m.limiting > 6.0 {
            println!(
                "note: the limiter takes off up to {:.1} dB; if the drums sound flat, ask for less loudness",
                m.limiting
            );
        }
    }
}

fn print_stems(stems: &[crate::bounce::Stem]) {
    for s in stems {
        println!(
            "wrote {} (peak {:.1} dB)",
            s.path.display(),
            crate::dsp::gain_to_db(s.peak)
        );
        if s.clipped > 0 {
            println!(
                "warning: {} samples clipped; use `--bits 32f`, which holds any level",
                s.clipped
            );
        }
    }
}

fn stems_cmd(path: &Path, args: BounceArgs) -> Result<i32> {
    let song = load_checked(path)?;
    let dir = args.out.unwrap_or_else(|| path.with_extension("stems"));
    let bounce = Bounce::new(&song, args.settings)?;
    let stems = bounce
        .write_stems(&song, &dir, args.plan)
        .with_context(|| format!("cannot write stems to {}", dir.display()))?;
    print_stems(&stems);
    println!(
        "{} stems, {:.1}s each: put them on separate tracks from bar 1 and they add up to the {}",
        stems.len(),
        bounce.seconds(),
        if args.plan.premaster {
            "mix before mastering"
        } else {
            "finished mix"
        }
    );
    print_master(&bounce);
    Ok(0)
}

fn export_cmd(path: &Path, args: BounceArgs) -> Result<i32> {
    let song = load_checked(path)?;
    let dir = args.out.unwrap_or_else(|| path.with_extension("export"));
    let e = crate::export::export(&song, &dir, args.settings)
        .with_context(|| format!("cannot write to {}", dir.display()))?;
    print_stems(&e.stems);
    println!(
        "wrote mix.wav, premaster.wav, session.dawproject, song.mid and session.txt in {}",
        dir.display()
    );
    print_master(&e.bounce);
    Ok(0)
}

fn devices_cmd() -> Result<i32> {
    use crate::devices::{Prefs, outputs};
    let prefs = Prefs::load();
    let mark = |on: bool| if on { "✓" } else { " " };
    println!("sound cards");
    for (i, name) in outputs().iter().enumerate() {
        let on = prefs.output.as_ref().map_or(i == 0, |o| o == name);
        println!("  {} {name}", mark(on));
    }
    println!("MIDI keyboards");
    let inputs = crate::live::inputs();
    for name in &inputs {
        let on = !prefs.midi_off && prefs.midi.as_ref().is_none_or(|m| m == name);
        println!("  {} {name}", mark(on));
    }
    if inputs.is_empty() {
        println!("    none connected");
    }
    println!(
        "buffer: {}",
        prefs
            .buffer
            .map_or("the device's own size".into(), |b| format!("{b} frames"))
    );
    Ok(0)
}

fn midi_cmd(path: &Path, out: Option<PathBuf>) -> Result<i32> {
    let song = load_checked(path)?;
    let bounce = Bounce::new(&song, Settings::default())?;
    let out = out.unwrap_or_else(|| path.with_extension("mid"));
    std::fs::write(
        &out,
        crate::midi::midi(&song, &bounce.program, &bounce.fired),
    )
    .with_context(|| format!("cannot write {}", out.display()))?;
    println!(
        "wrote {} ({} notes on {} tracks)",
        out.display(),
        bounce.fired.len(),
        bounce.program.channels.len()
    );
    Ok(0)
}

/// What a recording is and the instrument lines that would use it.
pub fn sample_text(path: &Path) -> Result<String> {
    let data =
        crate::synth::sample::load_wav(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let secs = f64::from(data.seconds());
    let peak = data
        .l
        .iter()
        .chain(&data.r)
        .fold(0.0f32, |m, s| m.max(s.abs()));
    // A file inside a sample folder is named by its path from there.
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = sounds::sample_dirs()
        .iter()
        .filter_map(|d| std::fs::canonicalize(d).ok())
        .find_map(|d| {
            full.strip_prefix(&d)
                .ok()
                .map(|rel| rel.to_string_lossy().into_owned())
        })
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let mut o = String::new();
    writeln!(
        o,
        "{name}: {secs:.2} s at {} Hz, peak {:.1} dB",
        data.rate,
        crate::dsp::gain_to_db(peak)
    )
    .ok();
    if let Some(note) = sounds::note_in_name(&name) {
        writeln!(
            o,
            "named after a note ({}): one note of an instrument. Play it across the keyboard:",
            crate::theory::midi_name(note)
        )
        .ok();
        writeln!(o, "  inst keys tuned:{name}").ok();
        writeln!(
            o,
            "knobs: start end attack release pitch loop reverse; `root=` overrides the note"
        )
        .ok();
        return Ok(o);
    }
    if secs < 1.2 {
        writeln!(o, "short enough to be a one-shot hit:").ok();
        writeln!(o, "  inst hit sample:{name}").ok();
        writeln!(
            o,
            "or an instrument, if it has a pitch (root is the note it sounds at, 60 = C4):"
        )
        .ok();
        writeln!(o, "  inst keys tuned:{name} root=60").ok();
    } else {
        // A loop is a whole number of bars at some sensible tempo.
        let guess = [1.0, 2.0, 4.0, 8.0, 16.0]
            .into_iter()
            .map(|bars: f64| (bars, bars * 4.0 * 60.0 / secs))
            .filter(|(_, bpm)| (60.0..=190.0).contains(bpm))
            .min_by(|a, b| (a.1 - 120.0).abs().total_cmp(&(b.1 - 120.0).abs()));
        if guess.is_none() {
            writeln!(o, "too long to be one loop: pick a part with `start=` and `end=` (fractions of the file)").ok();
        }
        let bars = guess.map_or(2.0, |g| g.0);
        if let Some((bars, bpm)) = guess {
            writeln!(o, "as a loop it is most likely {bars} bars at {bpm:.1} bpm").ok();
        }
        writeln!(
            o,
            "play it in time with any song (it is sped up or slowed down to fit):"
        )
        .ok();
        writeln!(o, "  inst loop sample:{name} bars={bars}").ok();
        writeln!(
            o,
            "  pattern looping\n    loop x {}",
            "| _ ".repeat(bars as usize - 1)
        )
        .ok();
        writeln!(
            o,
            "or chop it and replay the pieces in a new order (`1` is the first slice):"
        )
        .ok();
        writeln!(
            o,
            "  inst chop sample:{name} bars={bars} slices={}",
            bars * 4.0
        )
        .ok();
        writeln!(o, "  pattern chopped\n    chop 1 . 3 . 2 2 4 .").ok();
    }
    writeln!(
        o,
        "{} hits found: `hits=1` slices it there (`doinu chop` writes them as files)",
        data.hits.len()
    )
    .ok();
    writeln!(
        o,
        "knobs: start end slices pitch reverse loop attack release bars (`doinu guide`, Samples)"
    )
    .ok();
    Ok(o)
}

fn chop_cmd(path: &Path, slices: Option<usize>, out: Option<PathBuf>) -> Result<i32> {
    let data =
        crate::synth::sample::load_wav(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let mut patch = crate::synth::SamplePatch::new(Arc::new(data), false);
    match slices {
        Some(n) if (2..=64).contains(&n) => patch.set("slices", n as f32),
        Some(_) => bail!("--slices takes 2 to 64"),
        None => patch.set("hits", 1.0),
    }
    let cuts = patch.cuts();
    let stem = path.file_stem().map_or_else(
        || "slice".to_string(),
        |s| crate::packs::clean_name(&s.to_string_lossy()),
    );
    let dir = out.unwrap_or_else(|| path.with_file_name(&stem));
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let data = &patch.data;
    for (i, (lo, hi)) in cuts.iter().enumerate() {
        let (a, b) = (*lo as usize, (*hi as usize).min(data.l.len()));
        let len = b.saturating_sub(a);
        // A few milliseconds of fade at each end, so no slice clicks.
        let fade = (len / 2).min((data.rate * 0.003) as usize).max(1);
        let mut samples = Vec::with_capacity(len * 2);
        for k in 0..len {
            let g = (k as f32 / fade as f32)
                .min(1.0)
                .min((len - k) as f32 / fade as f32);
            samples.extend([data.l[a + k] * g, data.r[a + k] * g]);
        }
        let file = dir.join(format!("{stem}-{:02}.wav", i + 1));
        write_wav(&file, &samples, data.rate as u32, Depth::Pcm24)
            .with_context(|| format!("cannot write {}", file.display()))?;
        println!(
            "{:>3}  {:>7.3}s  {:>6.3}s long  {}",
            i + 1,
            *lo / f64::from(data.rate),
            len as f32 / data.rate,
            file.display()
        );
    }
    let how = if slices.is_some() {
        "equal parts"
    } else {
        "hits"
    };
    println!(
        "{} slices cut at {how}. Or skip the files and slice inside a song:",
        cuts.len()
    );
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match slices {
        Some(n) => println!("  inst chop sample:{name} slices={n}"),
        None => println!(
            "  inst chop sample:{name} hits=1      # steps 1 to {} play the hits",
            cuts.len()
        ),
    }
    Ok(0)
}

fn packs_cmd(args: &[String]) -> Result<i32> {
    use crate::packs::{PACKS, find, home, install, installed};
    let Some(dir) = home() else {
        bail!("no home folder to keep samples in; set DOINU_SAMPLES");
    };
    match args.first().map(String::as_str) {
        None | Some("list") => {
            println!("free sample packs — public domain (CC0 or Unlicense), no credit required\n");
            for p in PACKS {
                let mark = if installed(p) { "✓" } else { " " };
                println!("  {mark} {:<11} {:>4} MB  {}", p.name, p.mb, p.what);
            }
            let total: u32 = PACKS.iter().map(|p| p.mb).sum();
            let starter: u32 = PACKS.iter().filter(|p| p.starter).map(|p| p.mb).sum();
            println!(
                "\n`doinu packs get --starter` fetches the first five ({starter} MB); `--all` everything ({total} MB)."
            );
            println!(
                "They land in {} and show in the tracker's sound list.",
                dir.display()
            );
            Ok(0)
        }
        Some("get") => {
            let wanted: Vec<&crate::packs::Pack> = if args.iter().any(|a| a == "--all") {
                PACKS.iter().collect()
            } else if args.iter().any(|a| a == "--starter") {
                PACKS.iter().filter(|p| p.starter).collect()
            } else {
                args[1..]
                    .iter()
                    .map(|n| {
                        find(n).ok_or_else(|| {
                            anyhow!("no pack named `{n}` — `doinu packs` lists them")
                        })
                    })
                    .collect::<Result<_>>()?
            };
            if wanted.is_empty() {
                bail!("which pack? e.g. `doinu packs get uzu`, or `--starter`");
            }
            let mut failed = 0;
            for p in wanted {
                if installed(p) && !args.iter().any(|a| a == "--force") {
                    println!("{} is already installed", p.name);
                    continue;
                }
                match install(p, &mut |line| println!("{line}")) {
                    Ok(n) => println!(
                        "{}: {n} recordings in {}",
                        p.name,
                        dir.join(p.name).display()
                    ),
                    Err(e) => {
                        failed += 1;
                        eprintln!("{e}");
                    }
                }
            }
            Ok(i32::from(failed > 0))
        }
        Some("remove") => {
            let name = args.get(1).ok_or_else(|| anyhow!("remove which pack?"))?;
            let p = find(name).ok_or_else(|| anyhow!("no pack named `{name}`"))?;
            std::fs::remove_dir_all(dir.join(p.name))
                .with_context(|| format!("{} is not installed", p.name))?;
            println!("removed {}", p.name);
            Ok(0)
        }
        Some(other) => bail!(
            "`doinu packs {other}`? Try `doinu packs`, `doinu packs get NAME`, `doinu packs remove NAME`"
        ),
    }
}

fn sample_cmd(path: &Path) -> Result<i32> {
    print!("{}", sample_text(path)?);
    Ok(0)
}

fn render_cmd(path: &Path, args: BounceArgs) -> Result<i32> {
    let song = load_checked(path)?;
    let bounce = Bounce::new(&song, args.settings)?;
    let out = args.out.unwrap_or_else(|| path.with_extension("wav"));
    bounce
        .write_mix(&out)
        .with_context(|| format!("cannot write {}", out.display()))?;
    println!(
        "wrote {} ({:.1}s, {} Hz, {})",
        out.display(),
        bounce.seconds(),
        args.settings.rate,
        args.settings.depth(true).name()
    );
    print_master(&bounce);
    for w in mix_warnings(&bounce.program, &render(&bounce.program, 1800.0)) {
        println!("mix: {w}");
    }
    Ok(0)
}

/// The library as text. An exact name gives that sound's knobs.
pub fn sounds_text(query: Option<&str>) -> String {
    let mut o = String::new();
    if let Some(sound) = query.and_then(sounds::find) {
        let d = sound.role.defaults();
        writeln!(o, "{} — {}", sound.name, sound.desc).ok();
        writeln!(
            o,
            "role {} · engine {} · octave {} · {}",
            sound.role.name(),
            sound.patch.engine(),
            sound.octave,
            if sound.mono { "mono" } else { "poly" }
        )
        .ok();
        writeln!(
            o,
            "\nknobs (write them after the sound: `inst NAME {} knob=value`)",
            sound.name
        )
        .ok();
        for k in sound.patch.knobs() {
            writeln!(
                o,
                "  {:<9} {:<7} {}..{}  {}",
                k.name,
                number(k.value),
                number(k.min),
                number(k.max),
                k.help
            )
            .ok();
        }
        writeln!(o, "\nmixer (every instrument)").ok();
        for (name, lo, hi, help) in CHANNEL_KNOBS {
            let value = sounds::channel_default(name, sound);
            writeln!(
                o,
                "  {:<9} {:<7} {}..{}  {}",
                name,
                number(value),
                number(*lo),
                number(*hi),
                help
            )
            .ok();
        }
        writeln!(
            o,
            "  duckby=NAME  the instrument that ducks this one; any kick when left out"
        )
        .ok();
        writeln!(
            o,
            "\nmix level before `level`: {} dB (set by its role)",
            number(d.level + sound.level)
        )
        .ok();
        return o;
    }
    let q = query.unwrap_or("").to_ascii_lowercase();
    let mut shown = 0;
    for role in Role::ALL {
        let matching: Vec<&sounds::Sound> = sounds::library()
            .iter()
            .filter(|s| s.role == role)
            .filter(|s| {
                q.is_empty()
                    || s.name.contains(&q)
                    || s.desc.to_ascii_lowercase().contains(&q)
                    || role.name() == q
            })
            .collect();
        if matching.is_empty() {
            continue;
        }
        writeln!(o, "{}", role.name().to_ascii_uppercase()).ok();
        for s in matching {
            writeln!(o, "  {:<15} {}", s.name, s.desc).ok();
            shown += 1;
        }
    }
    if shown == 0 {
        writeln!(
            o,
            "no sound matches `{q}` — closest: {}",
            sounds::suggest(&q).join(", ")
        )
        .ok();
    } else {
        writeln!(
            o,
            "\n{shown} sounds. `doinu sounds NAME` shows one sound's knobs."
        )
        .ok();
    }
    o
}

pub fn style_source(name: &str) -> Option<&'static str> {
    STYLES
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|(.., src)| *src)
}

fn new(args: &[String]) -> Result<i32> {
    let mut style = None;
    let mut out = None;
    let mut key = None;
    let mut bpm = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" | "--out" => out = it.next().map(PathBuf::from),
            "--key" => key = it.next().cloned(),
            "--bpm" => bpm = it.next().cloned(),
            other if style.is_none() => style = Some(other.to_string()),
            other => bail!("unexpected argument `{other}`"),
        }
    }
    let Some(style) = style else {
        bail!(
            "which style? one of: {}",
            STYLES
                .iter()
                .map(|(n, ..)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    let Some(src) = style_source(&style) else {
        bail!(
            "no style `{style}` — styles: {}",
            STYLES
                .iter()
                .map(|(n, ..)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    let (mut song, diags) = parse(src);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        bail!("the built-in `{style}` song is broken: {diags:?}");
    }
    if let Some(k) = key {
        song.key = Key::parse(&k)?;
    }
    if let Some(b) = bpm {
        song.bpm = b
            .parse::<f32>()
            .ok()
            .filter(|v| (20.0..=400.0).contains(v))
            .ok_or_else(|| anyhow!("`--bpm {b}`: expected 20 to 400"))?;
    }
    let out = out.unwrap_or_else(|| PathBuf::from(format!("{style}.doinu")));
    if out.exists() {
        bail!(
            "{} already exists; pick another name with -o",
            out.display()
        );
    }
    std::fs::write(&out, write(&song))
        .with_context(|| format!("cannot write {}", out.display()))?;
    println!("wrote {} — {}", out.display(), summary(&song));
    println!(
        "next: `doinu {0}` to open it, `doinu analyze {0}` to read its mix",
        out.display()
    );
    Ok(0)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn play(path: &Path, watch: bool) -> Result<i32> {
    let song = load_checked(path)?;
    let mut audio = Audio::start(&crate::devices::Prefs::load())?;
    let mut program = Arc::new(compile(&song));
    audio.send(Cmd::Load(Arc::clone(&program)));
    audio.send(Cmd::Play {
        row: 0,
        mode: if watch {
            PlayMode::Song
        } else {
            PlayMode::Once
        },
    });
    println!(
        "playing {} on {} — ctrl-c to stop{}",
        path.display(),
        audio.device,
        if watch { ", reloading on save" } else { "" }
    );
    let mut stamp = modified(path);
    let mut started = false;
    let mut idle = 0;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        audio.collect();
        let playing = audio
            .shared
            .playing
            .load(std::sync::atomic::Ordering::Relaxed);
        started |= playing;
        if playing {
            let row = audio.shared.row.load(std::sync::atomic::Ordering::Relaxed) as usize;
            let name = program.rows.get(row).map_or("", |r| r.name.as_str());
            let bar = (audio.shared.beat() / program.beats_per_bar as f32) as u32 + 1;
            print!("\r  {name:<16} bar {bar:<4}");
            // Progress only; a failed flush is not worth stopping the music for.
            drop(std::io::Write::flush(&mut std::io::stdout()));
        } else if started && !watch {
            // Let the tail ring out.
            idle += 1;
            if idle > 30
                && audio
                    .shared
                    .voices
                    .load(std::sync::atomic::Ordering::Relaxed)
                    == 0
            {
                println!();
                return Ok(0);
            }
        }
        if watch {
            let now = modified(path);
            if now != stamp {
                stamp = now;
                let (song, diags) = check_source(&read(path)?);
                println!();
                print_diags(&diags);
                match song {
                    Some(song) => {
                        program = Arc::new(compile(&song));
                        audio.send(Cmd::Load(Arc::clone(&program)));
                        println!("reloaded: {}", summary(&song));
                    }
                    None => println!(
                        "not reloaded: fix the errors above; the last good version keeps playing"
                    ),
                }
            }
        }
    }
}

/// Run a command line. Returns the process exit code.
pub fn run(args: &[String]) -> Result<i32> {
    let path_arg = |i: usize| -> Result<PathBuf> {
        args.get(i)
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("which file? e.g. `doinu {} song.doinu`", args[0]))
    };
    let flag_value = |names: &[&str]| -> Option<PathBuf> {
        args.iter()
            .position(|a| names.contains(&a.as_str()))
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from)
    };
    match args.first().map(String::as_str) {
        None => crate::tui::run(None),
        Some("help" | "-h" | "--help") => {
            print!("{USAGE}");
            Ok(0)
        }
        Some("guide") => {
            print!("{GUIDE}");
            Ok(0)
        }
        Some("sounds") => {
            print!("{}", sounds_text(args.get(1).map(String::as_str)));
            Ok(0)
        }
        Some("styles") => {
            for (name, desc, _) in STYLES {
                println!("  {name:<10} {desc}");
            }
            println!("\n`doinu new STYLE` writes one as a starting point.");
            Ok(0)
        }
        Some("new") => new(&args[1..]),
        Some("check") => check(&path_arg(1)?),
        Some("analyze") => analyze(&path_arg(1)?),
        Some("review") => review_cmd(&path_arg(1)?),
        Some("render") => render_cmd(&path_arg(1)?, bounce_args("render", &args[2..])?),
        Some("export") => export_cmd(&path_arg(1)?, bounce_args("export", &args[2..])?),
        Some("midi") => midi_cmd(&path_arg(1)?, flag_value(&["-o", "--out"])),
        Some("play") => play(&path_arg(1)?, args.iter().any(|a| a == "--watch")),
        Some("ask") => ask(
            &path_arg(1)?,
            args.get(2).map(String::as_str),
            args.iter().any(|a| a == "--new"),
            args.iter().any(|a| a == "--polish"),
        ),
        Some("stems") => stems_cmd(&path_arg(1)?, bounce_args("stems", &args[2..])?),
        Some("devices") => devices_cmd(),
        Some("sample") => sample_cmd(&path_arg(1)?),
        Some("chop") => chop_cmd(
            &path_arg(1)?,
            flag_value(&["--slices"]).and_then(|n| n.to_string_lossy().parse().ok()),
            flag_value(&["-o", "--out"]),
        ),
        Some("packs") => packs_cmd(&args[1..]),
        Some("--version" | "-V" | "version") => {
            println!("doinu {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some(file) if !file.starts_with('-') => crate::tui::run(Some(PathBuf::from(file))),
        Some(other) => {
            eprint!("unknown option `{other}`\n\n{USAGE}");
            Ok(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Severity;

    #[test]
    fn every_style_is_a_clean_song_of_its_own() {
        let mut titles = std::collections::BTreeSet::new();
        for (name, _, src) in STYLES {
            let (song, diags) = crate::parse::parse(src);
            assert!(diags.is_empty(), "{name}: {diags:?}");
            let bad: Vec<_> = crate::analyze::lint(&song)
                .into_iter()
                .filter(|d| d.severity != Severity::Hint)
                .collect();
            assert!(bad.is_empty(), "{name}: {bad:?}");
            assert!(song.rows.len() >= 6, "{name} has no arc");
            assert!(
                titles.insert(song.title.clone()),
                "{name} repeats the title `{}`",
                song.title
            );
            let again = crate::parse::load(&crate::write::write(&song))
                .unwrap_or_else(|d| panic!("{name}: {d:?}"));
            assert_eq!(
                crate::compile::compile(&again).total_beats(),
                crate::compile::compile(&song).total_beats()
            );
        }
    }
}
