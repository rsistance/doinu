//! A Standard MIDI File of the song as it was played: one track per
//! instrument, with the tempo map and the section names as markers.

use crate::engine::{Fired, Program};
use crate::model::Song;
use crate::sounds::Role;

/// Ticks per beat.
pub const PPQ: f64 = 960.0;
/// How far a slid-into note overlaps the one before: mono synths read an
/// overlap as "glide".
const LEGATO: u32 = 30;
const DRUM_CHANNEL: u8 = 9;

/// General MIDI drum note for a sound that has no pitch of its own.
fn drum_note(sound: &str, role: Role) -> u8 {
    let has = |s: &str| sound.contains(s);
    if has("open") {
        46
    } else if has("pedal") {
        44
    } else if has("crash") {
        49
    } else if has("ride") {
        51
    } else if has("shaker") {
        70
    } else if has("tamb") {
        54
    } else if has("clap") || has("snap") {
        39
    } else if has("rim") {
        37
    } else if has("cowbell") {
        56
    } else if has("clave") {
        75
    } else if has("wood") {
        76
    } else if has("tom.low") {
        41
    } else if has("tom.mid") {
        47
    } else if has("tom.high") {
        50
    } else if has("conga.low") {
        64
    } else if has("conga.high") {
        63
    } else {
        match role {
            Role::Kick => 36,
            Role::Snare => 38,
            Role::Hat => 42,
            _ => 60,
        }
    }
}

fn var_len(out: &mut Vec<u8>, v: u32) {
    for shift in [21, 14, 7] {
        if v >> shift > 0 {
            out.push(((v >> shift) & 0x7F) as u8 | 0x80);
        }
    }
    out.push((v & 0x7F) as u8);
}

/// Messages at absolute ticks, to one track chunk.
fn track(out: &mut Vec<u8>, mut messages: Vec<(u32, Vec<u8>)>, end: u32) {
    // At one tick, notes end before others begin.
    messages.sort_by_key(|(t, m)| (*t, m.first().is_some_and(|b| b & 0xF0 == 0x90)));
    let mut body = Vec::new();
    let mut at = 0;
    for (t, m) in messages {
        var_len(&mut body, t - at);
        body.extend(m);
        at = t;
    }
    var_len(&mut body, end.saturating_sub(at));
    body.extend([0xFF, 0x2F, 0]);
    out.extend(b"MTrk");
    out.extend((body.len() as u32).to_be_bytes());
    out.extend(body);
}

fn text(kind: u8, s: &str) -> Vec<u8> {
    let mut m = vec![0xFF, kind];
    var_len(&mut m, s.len() as u32);
    m.extend(s.as_bytes());
    m
}

/// A note as another program should play it, in ticks from the song's start.
#[derive(Clone, Copy, Debug)]
pub struct Note {
    pub start: u32,
    pub end: u32,
    pub key: u8,
    pub vel: u8,
    glide: bool,
}

/// The notes of one instrument.
#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    sound: String,
    /// General MIDI drum keys rather than pitches.
    drum: bool,
    pub notes: Vec<Note>,
}

fn ticks(beats: f64) -> u32 {
    (beats * PPQ).round().max(0.0) as u32
}

/// The beat every row starts on, and the end of the last.
fn row_starts(program: &Program) -> (Vec<f64>, f64) {
    let mut beats = 0.0;
    let starts = program.rows.iter().map(|r| {
        let start = beats;
        beats += r.beats;
        start
    });
    (starts.collect(), beats)
}

/// `fired` is what a bounce of `program` played.
pub fn midi(song: &Song, program: &Program, fired: &[Fired]) -> Vec<u8> {
    let (row_start, beats) = row_starts(program);
    let end = ticks(beats);

    let mut conductor = vec![
        (0, text(0x03, &song.title)),
        // Beats per bar over 4, 24 clocks a click, 8 thirty-seconds a beat.
        (
            0,
            vec![
                0xFF,
                0x58,
                4,
                program.beats_per_bar.min(255) as u8,
                2,
                24,
                8,
            ],
        ),
    ];
    let mut tempo = 0;
    for (r, start) in program.rows.iter().zip(&row_start) {
        let micros = (60_000_000.0 / f64::from(r.bpm.max(4.0))).round() as u32;
        if micros != tempo {
            tempo = micros;
            let b = micros.to_be_bytes();
            conductor.push((ticks(*start), vec![0xFF, 0x51, 3, b[1], b[2], b[3]]));
        }
        conductor.push((ticks(*start), text(0x06, &r.name)));
    }

    let mut out = Vec::new();
    out.extend(b"MThd\0\0\0\x06\0\x01");
    out.extend((program.channels.len() as u16 + 1).to_be_bytes());
    out.extend((PPQ as u16).to_be_bytes());
    track(&mut out, conductor, end);

    let mut melodic = (0..16u8).filter(|c| *c != DRUM_CHANNEL).cycle();
    for part in parts(song, program, fired) {
        let channel = if part.drum {
            DRUM_CHANNEL
        } else {
            melodic.next().unwrap_or(0)
        };
        let last = part.notes.iter().map(|n| n.end).max().unwrap_or(0);
        let mut messages = vec![(0, text(0x03, &part.name))];
        if !part.sound.is_empty() {
            messages.push((0, text(0x04, &part.sound)));
        }
        for n in &part.notes {
            messages.push((n.start, vec![0x90 | channel, n.key, n.vel]));
            messages.push((n.end, vec![0x80 | channel, n.key, 0]));
        }
        track(&mut out, messages, end.max(last));
    }
    out
}

/// What each instrument played. `fired` is what a bounce of `program` played.
pub fn parts(song: &Song, program: &Program, fired: &[Fired]) -> Vec<Part> {
    let (row_start, _) = row_starts(program);
    let mut parts = Vec::with_capacity(program.channels.len());
    for (i, chan) in program.channels.iter().enumerate() {
        let sound = song.insts.get(i).map_or("", |s| s.sound.as_str());
        let drum = chan.role.is_drum() && chan.patch.is_unpitched();
        let mut notes: Vec<Note> = fired
            .iter()
            .filter(|f| usize::from(f.event.chan) == i)
            .filter_map(|f| {
                let at = row_start.get(f.row)? + f.event.beat;
                let start = ticks(at);
                let key = if drum {
                    drum_note(sound, chan.role)
                } else {
                    (f.event.pitch + chan.tune).round().clamp(0.0, 127.0) as u8
                };
                Some(Note {
                    start,
                    end: ticks(at + f64::from(f.event.beats)).max(start + 1),
                    key,
                    vel: (f.event.vel * 127.0).round().clamp(1.0, 127.0) as u8,
                    glide: f.event.glide,
                })
            })
            .collect();
        notes.sort_by_key(|n| (n.start, n.key));
        // The engine cuts a note when its key is struck again, or when a
        // mono sound moves on; overlapping notes would stick or steal.
        for n in 0..notes.len() {
            let (key, start) = (notes[n].key, notes[n].start);
            let next = notes[n + 1..]
                .iter()
                .find(|x| x.start > start && (chan.mono || x.key == key));
            let Some((at, slid)) = next.map(|x| (x.start, chan.mono && x.glide && x.key != key))
            else {
                continue;
            };
            let end = &mut notes[n].end;
            if !slid {
                *end = (*end).min(at);
            } else if *end >= at {
                *end = at + LEGATO;
            }
        }
        // Two hits of one key on one tick are one hit.
        notes.dedup_by_key(|n| (n.start, n.key));
        parts.push(Part {
            name: chan.name.clone(),
            sound: sound.to_string(),
            drum,
            notes,
        });
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounce::{Bounce, Settings};
    use crate::parse::load;

    /// (absolute tick, message) for every message of every track.
    fn read(bytes: &[u8]) -> Vec<Vec<(u32, Vec<u8>)>> {
        assert_eq!(&bytes[..4], b"MThd");
        let mut tracks = Vec::new();
        let mut at = 14;
        while at < bytes.len() {
            assert_eq!(&bytes[at..at + 4], b"MTrk");
            let len = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
            let body = &bytes[at + 8..at + 8 + len];
            at += 8 + len;
            let (mut i, mut now, mut out) = (0, 0u32, Vec::new());
            let var = |i: &mut usize| {
                let mut v = 0u32;
                loop {
                    let b = body[*i];
                    *i += 1;
                    v = v << 7 | u32::from(b & 0x7F);
                    if b & 0x80 == 0 {
                        return v;
                    }
                }
            };
            while i < body.len() {
                now += var(&mut i);
                let from = i;
                if body[i] == 0xFF {
                    i += 2;
                    let n = var(&mut i) as usize;
                    i += n;
                } else {
                    i += 3;
                }
                out.push((now, body[from..i].to_vec()));
            }
            assert_eq!(out.last().unwrap().1, [0xFF, 0x2F, 0]);
            tracks.push(out);
        }
        assert_eq!(
            tracks.len(),
            usize::from(u16::from_be_bytes([bytes[10], bytes[11]]))
        );
        tracks
    }

    fn tracks(src: &str) -> Vec<Vec<(u32, Vec<u8>)>> {
        let song = load(src).unwrap_or_else(|d| panic!("{d:?}"));
        let b = Bounce::new(&song, Settings::default()).unwrap();
        read(&midi(&song, &b.program, &b.fired))
    }

    #[test]
    fn notes_tempo_and_sections_land_on_their_beats() {
        let t = tracks(
            "bpm 120\ninst k kick.909\ninst l lead.saw\npattern a\n  k x . x .\n  l C4 _ E4 .\nsong\n  one: a\n  two: a bpm=90\n",
        );
        assert_eq!(t.len(), 3);
        assert!(t[0].contains(&(0, vec![0xFF, 0x51, 3, 0x07, 0xA1, 0x20])));
        // 60 000 000 / 90 = 666 667 µs from bar 2.
        assert!(t[0].contains(&(3840, vec![0xFF, 0x51, 3, 0x0A, 0x2C, 0x2B])));
        assert!(t[0].contains(&(3840, text(0x06, "two"))));
        let on = |t: &[(u32, Vec<u8>)]| -> Vec<(u32, u8, u8)> {
            t.iter()
                .filter(|(_, m)| m[0] & 0xF0 == 0x90)
                .map(|(at, m)| (*at, m[0] & 15, m[1]))
                .collect()
        };
        assert_eq!(
            on(&t[1]),
            [(0, 9, 36), (1920, 9, 36), (3840, 9, 36), (5760, 9, 36)]
        );
        assert_eq!(on(&t[2])[..2], [(0, 0, 60), (1920, 0, 64)]);
        assert!(t[2].contains(&(1920, vec![0x80, 60, 0])));
    }

    #[test]
    fn a_slide_overlaps_and_a_repeat_does_not() {
        let t = tracks("inst b bass.acid\npattern a\n  b C2 E2~ E2 .\n");
        let off: Vec<(u32, u8)> = (t[1].iter())
            .filter(|(_, m)| m[0] == 0x80)
            .map(|(at, m)| (*at, m[1]))
            .collect();
        assert_eq!(off, [(960 + LEGATO, 36), (1920, 40), (2880, 40)]);
    }

    #[test]
    fn chance_is_written_as_it_fell() {
        let t = tracks("inst h hat.closed\npattern a\n  h x?50 x?50 x?50 x?50\nsong\n  s: a x8\n");
        let hits = t[1].iter().filter(|(_, m)| m[0] & 0xF0 == 0x90).count();
        assert!((6..27).contains(&hits), "{hits}");
    }
}
