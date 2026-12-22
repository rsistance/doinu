//! Stems: the song bounced one part at a time, ready for another program.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::compile::compile;
use crate::model::Song;
use crate::render::{render_muted, write_wav};
use crate::sounds::Role;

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

/// Which channels each stem holds: `(name, bit per channel)`.
pub fn plan(song: &Song, each: bool) -> Vec<(String, u64)> {
    let program = compile(song);
    let mut stems: Vec<(String, u64)> = Vec::new();
    for (i, chan) in program.channels.iter().enumerate().take(64) {
        let name = if each {
            chan.name.clone()
        } else {
            group(chan.role).to_string()
        };
        match stems.iter_mut().find(|(n, _)| *n == name) {
            Some((_, bits)) => *bits |= 1 << i,
            None => stems.push((name, 1 << i)),
        }
    }
    stems
}

#[derive(Debug)]
pub struct Stem {
    pub path: PathBuf,
    pub seconds: f32,
    pub peak: f32,
}

/// Write one WAV per stem into `dir`, all the same length. Each goes
/// through the song's own effects and master, so the stems add up to very
/// nearly the full mix.
pub fn write_stems(song: &Song, dir: &Path, each: bool) -> std::io::Result<Vec<Stem>> {
    std::fs::create_dir_all(dir)?;
    let program = Arc::new(compile(song));
    let all: u64 = if program.channels.len() >= 64 {
        u64::MAX
    } else {
        (1 << program.channels.len()) - 1
    };
    let mut rendered: Vec<(String, crate::render::Rendered)> = plan(song, each)
        .into_iter()
        .map(|(name, bits)| (name, render_muted(&program, 1800.0, all & !bits)))
        .collect();
    let longest = rendered
        .iter()
        .map(|(_, r)| r.samples.len())
        .max()
        .unwrap_or(0);
    let mut out = Vec::new();
    for (i, (name, r)) in rendered.iter_mut().enumerate() {
        r.samples.resize(longest, 0.0);
        let path = dir.join(format!("{:02}-{name}.wav", i + 1));
        write_wav(&path, &r.samples, r.rate)?;
        out.push(Stem {
            path,
            seconds: longest as f32 / 2.0 / r.rate as f32,
            peak: r.master_peak,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    #[test]
    fn stems_group_by_job_or_split_by_instrument() {
        let (song, _) = parse(crate::cli::STYLES[0].2);
        let groups = plan(&song, false);
        let names: Vec<&str> = groups.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            names.contains(&"drums") && names.contains(&"bass"),
            "{names:?}"
        );
        // Every channel lands in exactly one stem.
        let total: u32 = groups.iter().map(|(_, b)| b.count_ones()).sum();
        assert_eq!(total as usize, song.insts.len());
        assert_eq!(plan(&song, true).len(), song.insts.len());
    }

    #[test]
    fn stem_files_share_one_length() {
        let (song, _) = parse(
            "bpm 140\ninst k kick.909\ninst b bass.sub\npattern a\n  k x . x .\n  b 1 _ . .\n",
        );
        let dir = std::env::temp_dir().join(format!("doinu-stems-{}", std::process::id()));
        let stems = write_stems(&song, &dir, false).unwrap();
        assert_eq!(stems.len(), 2);
        let sizes: Vec<u64> = stems
            .iter()
            .map(|s| std::fs::metadata(&s.path).unwrap().len())
            .collect();
        assert_eq!(sizes[0], sizes[1]);
        assert!(stems.iter().all(|s| s.peak > 0.01));
        std::fs::remove_dir_all(&dir).ok();
    }
}
