//! The whole song as a folder another studio can open: mix, mix before
//! mastering, a stem per instrument, a session, MIDI, and a sheet that says
//! what is what.

use std::fmt::Write as _;
use std::io;
use std::path::Path;

use crate::bounce::{Bounce, Settings, Stem, StemPlan};
use crate::meter::Loudness;
use crate::model::Song;
use crate::write::number;

#[derive(Debug)]
pub struct Export {
    pub bounce: Bounce,
    pub stems: Vec<Stem>,
}

/// One line: what a mastering engineer asks first.
pub fn loudness_text(l: &Loudness) -> String {
    format!(
        "{:.1} LUFS · loudest 3 s {:.1} LUFS · range {:.1} LU · true peak {:.1} dBTP",
        l.integrated, l.short_max, l.range, l.true_peak
    )
}

fn clock(seconds: f64) -> String {
    let tenths = (seconds * 10.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

pub fn session_sheet(song: &Song, bounce: &Bounce, stems: &[Stem]) -> String {
    let mut o = String::new();
    let title = if song.title.is_empty() {
        "untitled"
    } else {
        &song.title
    };
    let s = &bounce.settings;
    writeln!(o, "{title}\n").ok();
    writeln!(
        o,
        "tempo     {} bpm, {}/4",
        number(song.bpm),
        song.beats_per_bar
    )
    .ok();
    writeln!(
        o,
        "key       {} {}",
        crate::theory::pc_name(song.key.root),
        song.key.scale_name
    )
    .ok();
    writeln!(
        o,
        "audio     {} Hz stereo, {} long",
        s.rate,
        clock(f64::from(bounce.seconds()))
    )
    .ok();
    writeln!(o, "loudness  {}", loudness_text(&bounce.master.loudness)).ok();

    writeln!(
        o,
        "\nOpen session.dawproject in Bitwig, Cubase or Studio One and everything is in\nplace. Elsewhere: set the tempo and put the files at the start; all begin at\nbar 1.\n"
    )
    .ok();
    writeln!(o, "mix.wav        finished, {}", s.depth(true).name()).ok();
    writeln!(
        o,
        "premaster.wav  the same without the master chain, {}",
        s.depth(false).name()
    )
    .ok();
    writeln!(
        o,
        "session.dawproject  the stems and notes on tracks, tempo map, sections as markers"
    )
    .ok();
    writeln!(
        o,
        "song.mid       a track per instrument, tempo map, sections as markers"
    )
    .ok();
    writeln!(
        o,
        "stems/         {}; with faders at 0 dB they add up to premaster.wav.\n               Reverb and delay are stems of their own; kick ducking is in the audio.",
        s.depth(false).name()
    )
    .ok();
    for stem in stems {
        let name = stem
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        writeln!(o, "  {name}").ok();
    }

    writeln!(o, "\nbar   time     bpm    section").ok();
    let (mut bar, mut at) = (1, 0.0);
    for (row, r) in song.effective_rows().iter().zip(&bounce.program.rows) {
        let chords = row
            .prog
            .as_deref()
            .and_then(|p| song.prog(p))
            .map_or(String::new(), |p| {
                let bars: Vec<String> = p.bars.iter().map(|b| b.join(" ")).collect();
                format!("  [{}]", bars.join(" | "))
            });
        writeln!(
            o,
            "{bar:<5} {:<8} {:<6} {}{chords}",
            clock(at),
            number(r.bpm),
            r.name
        )
        .ok();
        bar += (r.beats / f64::from(song.beats_per_bar.max(1))).round() as usize;
        at += r.beats * 60.0 / f64::from(r.bpm.max(1.0));
    }
    writeln!(o, "\ninstrument      sound").ok();
    for i in &song.insts {
        writeln!(o, "{:<15} {}", i.name, i.sound).ok();
    }
    o
}

/// Write everything into `dir`.
pub fn export(song: &Song, dir: &Path, settings: Settings) -> io::Result<Export> {
    let bounce = Bounce::new(song, settings)?;
    std::fs::create_dir_all(dir)?;
    bounce.write_mix(&dir.join("mix.wav"))?;
    bounce.write_premaster(&dir.join("premaster.wav"))?;
    let plan = StemPlan {
        each: true,
        premaster: true,
        returns: true,
    };
    let stems = bounce.write_stems(song, &dir.join("stems"), plan)?;
    std::fs::write(
        dir.join("song.mid"),
        crate::midi::midi(song, &bounce.program, &bounce.fired),
    )?;
    crate::dawproject::write(song, &bounce, &stems, &dir.join("session.dawproject"))?;
    std::fs::write(
        dir.join("session.txt"),
        session_sheet(song, &bounce, &stems),
    )?;
    Ok(Export { bounce, stems })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_holds_everything_the_sheet_names() {
        let song = crate::parse::load("title Demo\nkey A minor\nbpm 120\ninst k kick.909\ninst p pad.warm\nprog m i | VI\npattern a\n  k x x x x\n  p @\nsong\n  intro: a prog=m\n  main: a prog=m x2 bpm=60\n").unwrap();
        let dir = std::env::temp_dir().join(format!("doinu-export-{}", std::process::id()));
        let e = export(&song, &dir, Settings::default()).unwrap();
        let sheet = std::fs::read_to_string(dir.join("session.txt")).unwrap();
        for name in ["mix.wav", "premaster.wav", "song.mid", "session.dawproject"] {
            assert!(dir.join(name).exists() && sheet.contains(name), "{name}");
        }
        for s in &e.stems {
            let name = s.path.file_name().unwrap().to_string_lossy().into_owned();
            assert!(s.path.exists() && sheet.contains(&name), "{name}");
        }
        // Two bars at 120 are four seconds.
        assert!(
            sheet.contains("3     0:04.0   60     main  [i | VI]"),
            "{sheet}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
