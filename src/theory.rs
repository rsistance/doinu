//! Notes, scales and chords. The quality and scale tables started in
//! durundi's `harmony.rs`.

use anyhow::{Result, bail};

/// A chord quality is a set of semitone offsets above the root. A symbol that
/// is not here is rejected at parse time rather than guessed at.
pub const QUALITIES: &[(&str, &[i32])] = &[
    ("", &[0, 4, 7]),
    ("maj", &[0, 4, 7]),
    ("M", &[0, 4, 7]),
    ("m", &[0, 3, 7]),
    ("min", &[0, 3, 7]),
    ("-", &[0, 3, 7]),
    ("dim", &[0, 3, 6]),
    ("o", &[0, 3, 6]),
    ("aug", &[0, 4, 8]),
    ("+", &[0, 4, 8]),
    ("5", &[0, 7]),
    ("sus2", &[0, 2, 7]),
    ("sus4", &[0, 5, 7]),
    ("sus", &[0, 5, 7]),
    ("6", &[0, 4, 7, 9]),
    ("m6", &[0, 3, 7, 9]),
    ("69", &[0, 4, 7, 9, 14]),
    ("7", &[0, 4, 7, 10]),
    ("maj7", &[0, 4, 7, 11]),
    ("M7", &[0, 4, 7, 11]),
    ("m7", &[0, 3, 7, 10]),
    ("min7", &[0, 3, 7, 10]),
    ("mmaj7", &[0, 3, 7, 11]),
    ("m7b5", &[0, 3, 6, 10]),
    ("dim7", &[0, 3, 6, 9]),
    ("o7", &[0, 3, 6, 9]),
    ("7sus4", &[0, 5, 7, 10]),
    ("7sus", &[0, 5, 7, 10]),
    ("7b5", &[0, 4, 6, 10]),
    ("7b9", &[0, 4, 7, 10, 13]),
    ("7#9", &[0, 4, 7, 10, 15]),
    ("7#11", &[0, 4, 7, 10, 18]),
    ("7#5", &[0, 4, 8, 10]),
    ("9", &[0, 4, 7, 10, 14]),
    ("maj9", &[0, 4, 7, 11, 14]),
    ("M9", &[0, 4, 7, 11, 14]),
    ("m9", &[0, 3, 7, 10, 14]),
    ("add9", &[0, 4, 7, 14]),
    ("madd9", &[0, 3, 7, 14]),
    ("11", &[0, 7, 10, 14, 17]),
    ("m11", &[0, 3, 7, 10, 14, 17]),
    ("13", &[0, 4, 10, 14, 21]),
    ("maj13", &[0, 4, 11, 14, 21]),
    ("m13", &[0, 3, 10, 14, 21]),
];

pub const SCALES: &[(&str, &[i32])] = &[
    ("major", &[0, 2, 4, 5, 7, 9, 11]),
    ("minor", &[0, 2, 3, 5, 7, 8, 10]),
    ("dorian", &[0, 2, 3, 5, 7, 9, 10]),
    ("phrygian", &[0, 1, 3, 5, 7, 8, 10]),
    ("lydian", &[0, 2, 4, 6, 7, 9, 11]),
    ("mixolydian", &[0, 2, 4, 5, 7, 9, 10]),
    ("locrian", &[0, 1, 3, 5, 6, 8, 10]),
    ("harmonic-minor", &[0, 2, 3, 5, 7, 8, 11]),
    ("melodic-minor", &[0, 2, 3, 5, 7, 9, 11]),
    ("pentatonic", &[0, 2, 4, 7, 9]),
    ("minor-pentatonic", &[0, 3, 5, 7, 10]),
    ("blues", &[0, 3, 5, 6, 7, 10]),
    ("whole-tone", &[0, 2, 4, 6, 8, 10]),
    ("hirajoshi", &[0, 2, 3, 7, 8]),
    ("phrygian-dominant", &[0, 1, 4, 5, 7, 8, 10]),
    ("chromatic", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
];

const SCALE_ALIASES: &[(&str, &str)] = &[
    ("maj", "major"),
    ("ionian", "major"),
    ("min", "minor"),
    ("aeolian", "minor"),
    ("m", "minor"),
    ("major-pentatonic", "pentatonic"),
    ("pentatonic-major", "pentatonic"),
    ("pentatonic-minor", "minor-pentatonic"),
    ("harmonic", "harmonic-minor"),
    ("melodic", "melodic-minor"),
];

pub fn scale_by_name(name: &str) -> Option<(&'static str, &'static [i32])> {
    let n = name.trim().to_ascii_lowercase().replace([' ', '_'], "-");
    let n = SCALE_ALIASES
        .iter()
        .find(|(a, _)| *a == n)
        .map_or(n.as_str(), |(_, to)| *to);
    SCALES.iter().find(|(s, _)| *s == n).map(|(s, v)| (*s, *v))
}

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

pub fn pc_name(pc: i32) -> &'static str {
    NOTE_NAMES[pc.rem_euclid(12) as usize]
}

/// `60` → `C4`.
pub fn midi_name(midi: i32) -> String {
    format!("{}{}", pc_name(midi), midi.div_euclid(12) - 1)
}

/// `C`, `F#`, `Bb`, `eb`. Returns the pitch class and the bytes consumed.
pub fn parse_pc(s: &str) -> Option<(i32, usize)> {
    let (pc, used) = parse_pc_unwrapped(s)?;
    Some((pc.rem_euclid(12), used))
}

/// As [`parse_pc`] but not folded into 0..12, so `Cb` is -1 and `Cb4` can
/// land on B3.
fn parse_pc_unwrapped(s: &str) -> Option<(i32, usize)> {
    let mut chars = s.chars();
    let mut pc = match chars.next()?.to_ascii_lowercase() {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let mut used = 1;
    for c in chars {
        match c {
            '#' => pc += 1,
            'b' => pc -= 1,
            _ => break,
        }
        used += 1;
    }
    Some((pc, used))
}

/// `C4`, `f#3`, `Bb2`, `C-1`. The whole string must be a note.
pub fn parse_note_name(s: &str) -> Option<i32> {
    let (pc, used) = parse_pc_unwrapped(s)?;
    let oct: i32 = s.get(used..)?.parse().ok()?;
    (-1..=9).contains(&oct).then(|| pc + 12 * (oct + 1))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// Pitch class 0..12.
    pub root: i32,
    pub scale_name: &'static str,
    pub scale: &'static [i32],
}

impl Default for Key {
    fn default() -> Self {
        Self {
            root: 0,
            scale_name: "major",
            scale: SCALES[0].1,
        }
    }
}

impl Key {
    pub fn parse(text: &str) -> Result<Self> {
        let mut parts = text.split_whitespace();
        let Some(root_txt) = parts.next() else {
            bail!("key needs a root note, e.g. `key D minor`");
        };
        let rest: Vec<&str> = parts.collect();
        // `Dm` / `F#m` shorthand.
        let (root_txt, shorthand_minor) = match root_txt.strip_suffix('m') {
            Some(r) if rest.is_empty() && !r.is_empty() => (r, true),
            _ => (root_txt, false),
        };
        let Some((root, used)) = parse_pc(root_txt) else {
            bail!("`{root_txt}` is not a note name (A-G, optionally # or b)");
        };
        if used != root_txt.len() {
            bail!("`{root_txt}` is not a note name (A-G, optionally # or b)");
        }
        let scale_txt = if rest.is_empty() {
            if shorthand_minor { "minor" } else { "major" }.to_string()
        } else {
            rest.join("-")
        };
        let Some((scale_name, scale)) = scale_by_name(&scale_txt) else {
            let names: Vec<&str> = SCALES.iter().map(|(n, _)| *n).collect();
            bail!("unknown scale `{scale_txt}` — known: {}", names.join(", "));
        };
        Ok(Self {
            root,
            scale_name,
            scale,
        })
    }

    /// The root as an offset from C, folded so every key sits in the same
    /// register: G and above go below C rather than above it.
    pub fn root_offset(&self) -> i32 {
        fold(self.root)
    }

    pub fn is_minorish(&self) -> bool {
        self.scale.contains(&3) && !self.scale.contains(&4)
    }

    /// Semitones above the root for a 1-based scale degree; degrees past the
    /// scale's length climb octaves.
    pub fn degree(&self, degree: i32) -> i32 {
        let n = self.scale.len() as i32;
        let idx = degree - 1;
        self.scale[idx.rem_euclid(n) as usize] + 12 * idx.div_euclid(n)
    }

    /// A seven-note parent for roman numerals, so `IV` means something in a
    /// pentatonic key too.
    fn diatonic(&self) -> &'static [i32] {
        if self.scale.len() == 7 {
            self.scale
        } else if self.is_minorish() {
            SCALES[1].1
        } else {
            SCALES[0].1
        }
    }

    pub fn contains(&self, midi: i32) -> bool {
        let pc = (midi - self.root).rem_euclid(12);
        self.scale.contains(&pc)
    }

    /// The chord a bar gets when the song names none: the tonic triad.
    pub fn tonic(&self) -> Chord {
        let third = if self.is_minorish() { 3 } else { 4 };
        Chord {
            symbol: format!(
                "{}{}",
                pc_name(self.root),
                if third == 3 { "m" } else { "" }
            ),
            root: self.root,
            tones: vec![0, third, 7],
            bass: None,
        }
    }
}

fn fold(pc: i32) -> i32 {
    let pc = pc.rem_euclid(12);
    if pc > 6 { pc - 12 } else { pc }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub symbol: String,
    /// Pitch class 0..12.
    pub root: i32,
    /// Semitones above the root, ascending.
    pub tones: Vec<i32>,
    pub bass: Option<i32>,
}

impl Chord {
    /// Semitones above C for the n-th chord tone (1-based); past the last
    /// tone it climbs octaves.
    pub fn tone(&self, index: i32) -> i32 {
        let compact: Vec<i32> = self.compact();
        let n = compact.len() as i32;
        let i = index - 1;
        fold(self.root) + compact[i.rem_euclid(n) as usize] + 12 * i.div_euclid(n)
    }

    /// Tones folded into one octave and sorted, so `@4` of a ninth chord is
    /// the next tone up rather than a leap of a ninth.
    fn compact(&self) -> Vec<i32> {
        let mut t: Vec<i32> = self.tones.iter().map(|t| t.rem_euclid(12)).collect();
        t.sort_unstable();
        t.dedup();
        t
    }

    /// The pitch a bass should play: the slash note if there is one.
    pub fn bass_offset(&self) -> i32 {
        fold(self.bass.unwrap_or(self.root))
    }

    /// A close voicing around `center`: every chord tone lands on its nearest
    /// pitch to the centre, so consecutive chords move by small steps
    /// without any voice-leading search. Five voices at most.
    pub fn voice(&self, center: i32) -> Vec<i32> {
        let mut tones = self.tones.clone();
        if tones.len() > 5 {
            // Drop the fifth first, then the root: the colour lives elsewhere.
            tones.retain(|t| *t != 7);
        }
        if tones.len() > 5 {
            tones.retain(|t| *t != 0);
        }
        tones.truncate(5);
        let mut out: Vec<i32> = tones
            .iter()
            .map(|t| {
                let pc = (self.root + t).rem_euclid(12);
                let mut p = center - center.rem_euclid(12) + pc;
                if p - center > 5 {
                    p -= 12;
                } else if center - p > 6 {
                    p += 12;
                }
                p
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// `Am`, `F#m7b5`, `Cmaj9/E`.
pub fn parse_chord(text: &str) -> Result<Chord> {
    let raw = text.trim();
    if raw.is_empty() {
        bail!("empty chord symbol");
    }
    let (head, bass) = split_bass(raw)?;
    let Some((_, max_used)) = parse_pc(head) else {
        bail!("`{raw}` does not start with a note name (A-G, optionally # or b)");
    };
    // `Bb` is B-flat and `Bbm`… but `Bb5`? Take the longest accidental run
    // whose remainder is a known quality.
    for used in (1..=max_used).rev() {
        let Some((root, _)) = parse_pc(&head[..used]) else {
            continue;
        };
        if let Some(tones) = quality(&head[used..]) {
            return Ok(Chord {
                symbol: raw.to_string(),
                root,
                tones: tones.to_vec(),
                bass,
            });
        }
    }
    bail!(
        "`{raw}`: unknown chord quality `{}` — try one of: m, 7, maj7, m7, 9, m9, sus4, dim, add9, 6",
        &head[max_used.min(head.len())..]
    );
}

fn split_bass(raw: &str) -> Result<(&str, Option<i32>)> {
    match raw.split_once('/') {
        Some((h, b)) => match parse_pc(b) {
            Some((pc, used)) if used == b.len() => Ok((h, Some(pc))),
            _ => bail!("`{raw}`: `{b}` is not a note name"),
        },
        None => Ok((raw, None)),
    }
}

fn quality(q: &str) -> Option<&'static [i32]> {
    QUALITIES.iter().find(|(n, _)| *n == q).map(|(_, t)| *t)
}

const NUMERALS: [(&str, i32); 7] = [
    ("vii", 7),
    ("iii", 3),
    ("vi", 6),
    ("iv", 4),
    ("ii", 2),
    ("v", 5),
    ("i", 1),
];

/// `i`, `VI`, `bVII`, `V7`, `ii7`, `viio`, `IVmaj7`. A plain numeral is a
/// degree of the song's own scale, so `VI` in D minor is B-flat. One written
/// with `b` or `#` is measured from the major scale, as in a chord chart, so
/// `bVII` is a whole tone under the tonic in every key.
pub fn parse_roman(text: &str, key: &Key) -> Option<Chord> {
    let raw = text.trim();
    let (head, bass) = split_bass(raw).ok()?;
    let (alter, body) = match head.as_bytes().first()? {
        b'b' => (-1, &head[1..]),
        b'#' => (1, &head[1..]),
        _ => (0, head),
    };
    let lower = body.to_ascii_lowercase();
    let (numeral, degree) = NUMERALS.iter().find(|(n, _)| lower.starts_with(n))?;
    let written = &body[..numeral.len()];
    let is_upper = written.chars().all(|c| c.is_ascii_uppercase());
    let is_lower = written.chars().all(|c| c.is_ascii_lowercase());
    if !is_upper && !is_lower {
        return None;
    }
    let suffix = &body[numeral.len()..];
    let explicit = suffix.starts_with('m') || suffix.starts_with("dim") || suffix.starts_with('o');
    let tones = if is_upper || explicit {
        quality(suffix)?
    } else {
        // Lower case means minor: `ii7` is a minor seventh.
        let minor = format!("m{suffix}");
        quality(&minor).or_else(|| quality(suffix))?
    };
    const MAJOR: [i32; 7] = [0, 2, 4, 5, 7, 9, 11];
    let index = (*degree - 1) as usize;
    let step = if alter == 0 {
        key.diatonic()[index]
    } else {
        MAJOR[index] + alter
    };
    let root = (key.root + step).rem_euclid(12);
    Some(Chord {
        symbol: raw.to_string(),
        root,
        tones: tones.to_vec(),
        bass,
    })
}

/// A chord symbol or a roman numeral.
pub fn parse_any_chord(text: &str, key: &Key) -> Result<Chord> {
    if let Some(c) = parse_roman(text, key) {
        return Ok(c);
    }
    // A numeral with an ending this does not know deserves its own message.
    let body = text.trim_start_matches(['b', '#']).to_ascii_lowercase();
    if let Some((numeral, _)) = NUMERALS.iter().find(|(n, _)| body.starts_with(n)) {
        let ending = &text.trim_start_matches(['b', '#'])[numeral.len()..];
        if !ending.is_empty() && !text.starts_with(['A', 'B', 'C', 'D', 'E', 'F', 'G']) {
            let known: Vec<&str> = QUALITIES
                .iter()
                .map(|(q, _)| *q)
                .filter(|q| !q.is_empty())
                .collect();
            bail!(
                "`{text}`: `{ending}` is not a chord type this knows. Known: {}",
                known.join(" ")
            );
        }
    }
    parse_chord(text)
}

/// Levenshtein distance, for "did you mean".
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_names() {
        assert_eq!(parse_note_name("C4"), Some(60));
        assert_eq!(parse_note_name("c4"), Some(60));
        assert_eq!(parse_note_name("A4"), Some(69));
        assert_eq!(parse_note_name("Bb2"), Some(46));
        assert_eq!(parse_note_name("F#3"), Some(54));
        assert_eq!(parse_note_name("Cb4"), Some(59));
        assert_eq!(parse_note_name("C-1"), Some(0));
        assert_eq!(parse_note_name("H2"), None);
        assert_eq!(parse_note_name("C"), None);
        assert_eq!(midi_name(60), "C4");
        assert_eq!(midi_name(46), "Bb2");
    }

    #[test]
    fn keys_and_degrees() {
        let k = Key::parse("D minor").unwrap();
        assert_eq!(k.root, 2);
        assert_eq!(k.degree(1), 0);
        assert_eq!(k.degree(3), 3);
        assert_eq!(k.degree(8), 12);
        assert_eq!(k.degree(0), -2);
        assert!(k.is_minorish());
        assert_eq!(Key::parse("F#m").unwrap().scale_name, "minor");
        assert_eq!(Key::parse("Bb").unwrap().root, 10);
        assert_eq!(Key::parse("A").unwrap().root_offset(), -3);
        assert_eq!(Key::parse("C minor pentatonic").unwrap().scale.len(), 5);
        assert!(Key::parse("C wibble").is_err());
    }

    #[test]
    fn chords() {
        let c = parse_chord("F#m7b5").unwrap();
        assert_eq!((c.root, c.tones.as_slice()), (6, &[0, 3, 6, 10][..]));
        let c = parse_chord("Bbmaj7/D").unwrap();
        assert_eq!((c.root, c.bass), (10, Some(2)));
        assert_eq!(parse_chord("Bb5").unwrap().tones, vec![0, 7]);
        assert!(parse_chord("Cwat").is_err());
        assert!(parse_chord("X").is_err());
    }

    #[test]
    fn roman_numerals_follow_the_key() {
        let k = Key::parse("D minor").unwrap();
        let c = parse_roman("VI", &k).unwrap();
        assert_eq!((c.root, c.tones.as_slice()), (10, &[0, 4, 7][..]));
        let c = parse_roman("i", &k).unwrap();
        assert_eq!((c.root, c.tones.as_slice()), (2, &[0, 3, 7][..]));
        let c = parse_roman("ii7", &Key::parse("C").unwrap()).unwrap();
        assert_eq!((c.root, c.tones.as_slice()), (2, &[0, 3, 7, 10][..]));
        let c = parse_roman("bVII", &Key::parse("C").unwrap()).unwrap();
        assert_eq!(c.root, 10);
        assert_eq!(parse_roman("V7", &k).unwrap().tones, vec![0, 4, 7, 10]);
        assert!(parse_roman("Dm", &k).is_none());
        assert!(parse_roman("Vi", &k).is_none());
    }

    #[test]
    fn voicings_stay_near_the_centre() {
        let k = Key::default();
        for sym in ["C", "F", "G7", "Am9", "Dm7", "Bb13"] {
            let c = parse_any_chord(sym, &k).unwrap();
            let v = c.voice(64);
            assert!(v.len() >= 3 && v.len() <= 5, "{sym}: {v:?}");
            assert!(v.iter().all(|p| (58..=69).contains(p)), "{sym}: {v:?}");
        }
    }

    #[test]
    fn chord_tones_climb() {
        let c = parse_chord("Dm").unwrap();
        assert_eq!(c.tone(1), 2);
        assert_eq!(c.tone(2), 5);
        assert_eq!(c.tone(3), 9);
        assert_eq!(c.tone(4), 14);
        assert_eq!(c.tone(0), -3);
    }

    #[test]
    fn edit_distance_works() {
        assert_eq!(edit_distance("kick.808", "kick.809"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
    }
    #[test]
    fn altered_numerals_are_measured_from_the_major_scale() {
        let minor = Key::parse("D minor").unwrap();
        let major = Key::parse("D major").unwrap();
        // Plain numerals follow the key; `bVII` is C in both.
        assert_eq!(parse_roman("VII", &minor).unwrap().root, 0);
        assert_eq!(parse_roman("bVII", &minor).unwrap().root, 0);
        assert_eq!(parse_roman("bVII", &major).unwrap().root, 0);
        assert_eq!(parse_roman("VII", &major).unwrap().root, 1);
        let e = parse_any_chord("IVmaj7#11", &major)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a chord type"), "{e}");
    }
}
