//! Sample packs: free recordings fetched from their public homes into
//! `~/.doinu/samples`, where every song can name them.
//!
//! Only packs whose licence text was read and found to be CC0 or the
//! Unlicense are listed: they may be used in anything, with no credit owed.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug)]
pub struct Pack {
    pub name: &'static str,
    /// GitHub `owner/repo`.
    pub repo: &'static str,
    pub branch: &'static str,
    pub licence: &'static str,
    /// Download size, megabytes.
    pub mb: u32,
    pub what: &'static str,
    /// Fetched by `get --starter`.
    pub starter: bool,
}

const fn pack(
    name: &'static str,
    repo: &'static str,
    branch: &'static str,
    licence: &'static str,
    mb: u32,
    what: &'static str,
    starter: bool,
) -> Pack {
    Pack {
        name,
        repo,
        branch,
        licence,
        mb,
        what,
        starter,
    }
}

pub const PACKS: &[Pack] = &[
    pack(
        "uzu",
        "tidalcycles/uzu-drumkit",
        "main",
        "Unlicense",
        3,
        "electronic drum kit: kicks, snares, hats, claps, toms, a break",
        true,
    ),
    pack(
        "electro",
        "emrexdeger/strudelSamples",
        "main",
        "CC0",
        41,
        "electronic kicks, snares, hats, percussion, pads, synths, soundscapes",
        true,
    ),
    pack(
        "pads",
        "switchangel/pad",
        "main",
        "Unlicense",
        18,
        "five long synth pads",
        true,
    ),
    pack(
        "stargate",
        "stargatedaw/stargate-sample-pack",
        "main",
        "CC0",
        193,
        "acoustic and electronic drum hits, drum loops, effects, found sounds",
        true,
    ),
    pack(
        "vcsl",
        "carltesta/vcsl_for_estuary",
        "main",
        "CC0",
        327,
        "grand piano, organ, harp, vibraphone, xylophone, recorders, sax, hand percussion",
        true,
    ),
    pack(
        "libre",
        "TheSmallTeaBoi/the-libre-sample-pack",
        "master",
        "CC0",
        381,
        "drum hits and loops, synth loops, risers and falls, chords, vocals",
        false,
    ),
    pack(
        "continent",
        "dktr0/supercontinent",
        "main",
        "CC0",
        464,
        "chord stabs in every key, pads, glitches, water, dishes, field recordings",
        false,
    ),
    pack(
        "body",
        "sfzinstruments/body_percussion",
        "main",
        "CC0",
        38,
        "claps, snaps, stomps and slaps",
        false,
    ),
    pack(
        "ewe1",
        "sfzinstruments/karoryfer.gogodze-phu-vol-i",
        "master",
        "CC0",
        30,
        "West African drums, many strokes each",
        false,
    ),
    pack(
        "ewe2",
        "sfzinstruments/karoryfer.gogodze-phu-vol-ii",
        "master",
        "CC0",
        135,
        "more West African drums and bells",
        false,
    ),
    pack(
        "growlybass",
        "sfzinstruments/karoryfer.growlybass",
        "master",
        "CC0",
        163,
        "electric bass, note by note",
        false,
    ),
    pack(
        "swagbass",
        "sfzinstruments/karoryfer.swagbass",
        "master",
        "CC0",
        141,
        "electric bass, note by note",
        false,
    ),
    pack(
        "meatbass",
        "sfzinstruments/karoryfer.meatbass",
        "master",
        "CC0",
        249,
        "upright bass, note by note",
        false,
    ),
    pack(
        "cello",
        "sfzinstruments/karoryfer-bigcat.cello",
        "master",
        "CC0",
        129,
        "solo cello, note by note",
        false,
    ),
    pack(
        "guitar",
        "sfzinstruments/karoryfer.emilyguitar",
        "master",
        "CC0",
        101,
        "acoustic guitar, note by note",
        false,
    ),
    pack(
        "sax",
        "sfzinstruments/karoryfer.weresax",
        "master",
        "CC0",
        193,
        "saxophone, note by note",
        false,
    ),
    pack(
        "tuba",
        "sfzinstruments/karoryfer.war-tuba",
        "master",
        "CC0",
        106,
        "tuba, note by note",
        false,
    ),
    pack(
        "cyborgs",
        "sfzinstruments/karoryfer.string-cyborgs",
        "master",
        "CC0",
        62,
        "processed strings",
        false,
    ),
    pack(
        "cowsynth",
        "sfzinstruments/karoryfer.cowsynth",
        "master",
        "CC0",
        14,
        "a small odd synth",
        false,
    ),
];

pub fn find(name: &str) -> Option<&'static Pack> {
    PACKS.iter().find(|p| p.name == name)
}

/// Where packs live: `~/.doinu/samples`, or `DOINU_SAMPLES`.
pub fn home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("DOINU_SAMPLES") {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".doinu").join("samples"))
}

pub fn installed(pack: &Pack) -> bool {
    home().is_some_and(|h| h.join(pack.name).join("SOURCE.txt").is_file())
}

/// A file name a song can write: no spaces, nothing a shell or the song
/// language would trip on. `#` becomes `s`, as in `Cs4` for C sharp.
pub fn clean_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => out.push(c),
            '#' => out.push('s'),
            _ if !out.ends_with('_') => out.push('_'),
            _ => {}
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "x".into()
    } else {
        trimmed.to_string()
    }
}

/// Copy every WAV under `from` into `to`, keeping folders, cleaning names
/// and dropping wrapper folders that only hold one folder.
fn gather(from: &Path, to: &Path) -> std::io::Result<usize> {
    fn wavs(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                wavs(&path, out);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    wavs(from, &mut files);
    // The folders every file shares say nothing; leave them out.
    let mut shared: Vec<&std::ffi::OsStr> = files
        .first()
        .and_then(|f| f.parent())
        .and_then(|p| p.strip_prefix(from).ok())
        .map(|p| p.iter().collect())
        .unwrap_or_default();
    for f in &files {
        let parts: Vec<&std::ffi::OsStr> = f
            .parent()
            .and_then(|p| p.strip_prefix(from).ok())
            .map(|p| p.iter().collect())
            .unwrap_or_default();
        let same = shared
            .iter()
            .zip(&parts)
            .take_while(|(a, b)| a == b)
            .count();
        shared.truncate(same);
    }
    let base: PathBuf = from.join(shared.iter().collect::<PathBuf>());
    let mut copied = 0;
    for f in &files {
        let Ok(rel) = f.strip_prefix(&base) else {
            continue;
        };
        let clean: PathBuf = rel
            .iter()
            .map(|part| clean_name(&part.to_string_lossy()))
            .collect();
        let dest = to.join(clean);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(f, &dest)?;
        copied += 1;
    }
    Ok(copied)
}

/// Download a pack and unpack its recordings. Returns how many arrived.
pub fn install(pack: &Pack, say: &mut dyn FnMut(&str)) -> Result<usize, String> {
    let home = home().ok_or("no home folder to keep samples in")?;
    let dest = home.join(pack.name);
    let work = home.join(format!(".fetch-{}", pack.name));
    std::fs::remove_dir_all(&work).ok();
    std::fs::create_dir_all(&work).map_err(|e| format!("cannot create {}: {e}", work.display()))?;
    let url = format!(
        "https://codeload.github.com/{}/tar.gz/refs/heads/{}",
        pack.repo, pack.branch
    );
    let archive = work.join("pack.tar.gz");
    say(&format!(
        "downloading {} (about {} MB)…",
        pack.name, pack.mb
    ));
    let run = |cmd: &mut Command, what: &str| -> Result<(), String> {
        let status = cmd
            .status()
            .map_err(|e| format!("cannot run {what}: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{what} failed for {}", pack.name))
        }
    };
    let result = (|| {
        run(
            Command::new("curl")
                .args(["-L", "--fail", "--silent", "--show-error", "-o"])
                .arg(&archive)
                .arg(&url),
            "curl",
        )?;
        say("unpacking…");
        let tree = work.join("tree");
        std::fs::create_dir_all(&tree).map_err(|e| e.to_string())?;
        run(
            Command::new("tar")
                .arg("-xzf")
                .arg(&archive)
                .arg("-C")
                .arg(&tree),
            "tar",
        )?;
        std::fs::remove_dir_all(&dest).ok();
        let n = gather(&tree, &dest)
            .map_err(|e| format!("cannot copy into {}: {e}", dest.display()))?;
        if n == 0 {
            return Err(format!("{} held no WAV files", pack.name));
        }
        let note = format!(
            "{}\nfrom https://github.com/{} ({} branch)\nlicence: {} — free to use in anything, no credit required\nfetched by `doinu packs get {}`; file names were cleaned of spaces\n",
            pack.what, pack.repo, pack.branch, pack.licence, pack.name
        );
        std::fs::write(dest.join("SOURCE.txt"), note).map_err(|e| e.to_string())?;
        Ok(n)
    })();
    std::fs::remove_dir_all(&work).ok();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_out_writable() {
        assert_eq!(
            clean_name("keys am 80bpm @TeaBoi.wav"),
            "keys_am_80bpm_TeaBoi.wav"
        );
        assert_eq!(
            clean_name("Banjo_Common - A#3.wav"),
            "Banjo_Common_-_As3.wav"
        );
        assert_eq!(clean_name("   "), "x");
        let mut names: Vec<&str> = PACKS.iter().map(|p| p.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), PACKS.len(), "pack names are unique");
        assert!(
            PACKS
                .iter()
                .all(|p| matches!(p.licence, "CC0" | "Unlicense"))
        );
    }

    #[test]
    fn gathering_flattens_wrappers_and_cleans_names() {
        let root = std::env::temp_dir().join(format!("doinu-packs-{}", std::process::id()));
        let from = root.join("tree/repo-main/Samples");
        std::fs::create_dir_all(from.join("Kick Drums")).unwrap();
        std::fs::create_dir_all(from.join("snares")).unwrap();
        std::fs::write(from.join("Kick Drums/Big One #2.wav"), b"x").unwrap();
        std::fs::write(from.join("snares/a.WAV"), b"x").unwrap();
        std::fs::write(from.join("snares/readme.txt"), b"x").unwrap();
        let to = root.join("out");
        assert_eq!(gather(&root.join("tree"), &to).unwrap(), 2);
        assert!(to.join("Kick_Drums/Big_One_s2.wav").is_file());
        assert!(to.join("snares/a.WAV").is_file());
        std::fs::remove_dir_all(&root).ok();
    }
}
