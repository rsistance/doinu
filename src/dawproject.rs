//! The song as a session other studios open directly: a DAWproject file
//! (<https://github.com/bitwig/dawproject>) with the stems laid out on
//! tracks, the notes beside them, the tempo map and the sections as markers.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::Path;

use crate::bounce::{Bounce, Stem};
use crate::midi::{PPQ, Part};
use crate::model::Song;
use crate::zip::Zip;

/// Text for an attribute or element: escaped, without the control characters
/// XML has no way to write.
fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if c.is_control() => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// A track of the session: its channel and what lies on it.
fn track(o: &mut String, id: &str, name: &str, kind: &str, role: &str) {
    let to = if role == "master" {
        ""
    } else {
        " destination=\"master-channel\""
    };
    write!(
        o,
        r#"    <Track contentType="{kind}" loaded="true" id="{id}" name="{}">
      <Channel audioChannels="2"{to} role="{role}" solo="false" id="{id}-channel">
        <Mute value="false" id="{id}-mute" name="Mute"/>
        <Pan max="1" min="0" unit="normalized" value="0.5" id="{id}-pan" name="Pan"/>
        <Volume max="2" min="0" unit="linear" value="1" id="{id}-volume" name="Volume"/>
      </Channel>
    </Track>
"#,
        esc(name)
    )
    .ok();
}

/// Length in beats of `seconds` of audio that starts with the song; the
/// last section's tempo goes on after the end.
fn beats_in(rows: &[crate::engine::Row], seconds: f64) -> f64 {
    let (mut beats, mut left, mut bpm) = (0.0, seconds, 120.0);
    for r in rows {
        bpm = f64::from(r.bpm.max(4.0));
        let long = r.beats * 60.0 / bpm;
        if left <= long {
            return beats + left * bpm / 60.0;
        }
        left -= long;
        beats += r.beats;
    }
    beats + left * bpm / 60.0
}

/// `stems` are (track name, path inside the file).
fn project(song: &Song, bounce: &Bounce, stems: &[(String, String)], parts: &[Part]) -> String {
    let rows = &bounce.program.rows;
    let seconds = bounce.frames() as f64 / f64::from(bounce.settings.rate);
    let length = beats_in(rows, seconds);
    let mut o = String::new();
    writeln!(
        o,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Project version="1.0">
  <Application name="doinu" version="{}"/>
  <Transport>
    <Tempo max="666" min="4" unit="bpm" value="{}" id="tempo" name="Tempo"/>
    <TimeSignature denominator="4" numerator="{}" id="meter"/>
  </Transport>
  <Structure>"#,
        env!("CARGO_PKG_VERSION"),
        rows.first().map_or(song.bpm, |r| r.bpm),
        song.beats_per_bar
    )
    .ok();
    for (i, (name, _)) in stems.iter().enumerate() {
        track(&mut o, &format!("audio{i}"), name, "audio", "regular");
    }
    for (i, part) in parts.iter().enumerate() {
        let name = format!("{} notes", part.name);
        track(&mut o, &format!("notes{i}"), &name, "notes", "regular");
    }
    track(&mut o, "master", "Master", "audio notes", "master");
    o.push_str(
        "  </Structure>\n  <Arrangement id=\"arrangement\">\n    <Lanes timeUnit=\"beats\" id=\"lanes\">\n",
    );
    for (i, (name, path)) in stems.iter().enumerate() {
        // In seconds and without warping: the tempo changes are already in
        // the audio, and nothing should stretch it.
        writeln!(
            o,
            r#"      <Lanes track="audio{i}" id="audio{i}-lanes">
        <Clips id="audio{i}-clips">
          <Clip time="0" duration="{length:.6}" contentTimeUnit="seconds" playStart="0" name="{}">
            <Audio channels="2" duration="{seconds:.6}" sampleRate="{}" id="audio{i}-file">
              <File path="{}"/>
            </Audio>
          </Clip>
        </Clips>
      </Lanes>"#,
            esc(name),
            bounce.settings.rate,
            esc(path)
        )
        .ok();
    }
    let song_beats: f64 = rows.iter().map(|r| r.beats).sum();
    for (i, part) in parts.iter().enumerate() {
        writeln!(
            o,
            r#"      <Lanes track="notes{i}" id="notes{i}-lanes">
        <Clips id="notes{i}-clips">
          <Clip time="0" duration="{song_beats}" playStart="0" name="{}">
            <Notes id="notes{i}-notes">"#,
            esc(&part.name)
        )
        .ok();
        for n in &part.notes {
            writeln!(
                o,
                r#"              <Note time="{:.6}" duration="{:.6}" channel="0" key="{}" vel="{:.4}"/>"#,
                f64::from(n.start) / PPQ,
                f64::from(n.end - n.start) / PPQ,
                n.key,
                f32::from(n.vel) / 127.0
            )
            .ok();
        }
        o.push_str("            </Notes>\n          </Clip>\n        </Clips>\n      </Lanes>\n");
    }
    o.push_str("    </Lanes>\n");

    let (mut markers, mut tempo) = (String::new(), String::new());
    let (mut at, mut bpm) = (0.0, 0.0);
    for r in rows {
        writeln!(
            markers,
            r#"      <Marker time="{at}" name="{}"/>"#,
            esc(&r.name)
        )
        .ok();
        if r.bpm != bpm {
            bpm = r.bpm;
            writeln!(
                tempo,
                r#"      <RealPoint time="{at}" value="{bpm}" interpolation="hold"/>"#
            )
            .ok();
        }
        at += r.beats;
    }
    if !rows.is_empty() {
        write!(o, "    <Markers id=\"markers\">\n{markers}    </Markers>\n").ok();
    }
    write!(
        o,
        r#"    <TempoAutomation unit="bpm" timeUnit="beats" id="tempo-map">
      <Target parameter="tempo"/>
{tempo}    </TempoAutomation>
  </Arrangement>
  <Scenes/>
</Project>
"#
    )
    .ok();
    o
}

/// Pack a bounce and its stems, already written to disk, into `path`.
pub fn write(song: &Song, bounce: &Bounce, stems: &[Stem], path: &Path) -> io::Result<()> {
    let named: Vec<(String, String)> = stems
        .iter()
        .map(|s| {
            let file = (s.path.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // `03-bass.wav` is the track "bass".
            let name = file.trim_end_matches(".wav");
            let name = name.split_once('-').map_or(name, |(_, n)| n).to_string();
            (name, format!("audio/{file}"))
        })
        .collect();
    let parts = crate::midi::parts(song, &bounce.program, &bounce.fired);
    let xml = project(song, bounce, &named, &parts);
    let meta = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<MetaData>\n  <Title>{}</Title>\n  <Comment>Made with doinu</Comment>\n</MetaData>\n",
        esc(&song.title)
    );
    let mut zip = Zip::new(BufWriter::new(File::create(path)?));
    zip.add("metadata.xml", meta.as_bytes())?;
    zip.add("project.xml", xml.as_bytes())?;
    for (stem, (_, inside)) in stems.iter().zip(&named) {
        zip.add(inside, File::open(&stem.path)?)?;
    }
    zip.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounce::Settings;

    #[test]
    fn the_session_lines_up_with_the_song() {
        let song = crate::parse::load("title Salt & <Pepper>\nbpm 120\ninst k kick.909 human=0\ninst p pad.warm human=0\npattern a\n  k x . x .\n  p 1\nsong\n  intro: a\n  slow: a bpm=60\n").unwrap();
        let bounce = Bounce::new(&song, Settings::default()).unwrap();
        let parts = crate::midi::parts(&song, &bounce.program, &bounce.fired);
        let stems = [("k".to_string(), "audio/01-k.wav".to_string())];
        let xml = project(&song, &bounce, &stems, &parts);
        for part in [
            r#"<Tempo max="666" min="4" unit="bpm" value="120" id="tempo""#,
            r#"<RealPoint time="0" value="120" interpolation="hold"/>"#,
            r#"<RealPoint time="4" value="60" interpolation="hold"/>"#,
            r#"<Marker time="4" name="slow"/>"#,
            r#"<Note time="6.000000""#,
            r#"<File path="audio/01-k.wav"/>"#,
        ] {
            assert!(xml.contains(part), "{part}\n{xml}");
        }
        // 2 s at 120 and 4 s at 60 make the song's 8 beats; a tail follows.
        assert!((beats_in(&bounce.program.rows, 4.0) - 6.0).abs() < 1e-9);
        assert!((beats_in(&bounce.program.rows, 7.0) - 9.0).abs() < 1e-9);
        assert_eq!(esc(&song.title), "Salt &amp; &lt;Pepper&gt;");
    }
}
