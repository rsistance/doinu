//! Which sound card and which MIDI keyboard to use, remembered between runs.

use std::path::{Path, PathBuf};

use cpal::traits::{DeviceTrait, HostTrait};

/// Buffer sizes offered; smaller answers a keyboard sooner, larger is safer.
pub const BUFFERS: [u32; 6] = [32, 64, 128, 256, 512, 1024];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prefs {
    /// Output device by name; the system's own choice when `None`.
    pub output: Option<String>,
    /// Frames per buffer; the device's own choice when `None`.
    pub buffer: Option<u32>,
    /// MIDI input by name; every one there is when `None`.
    pub midi: Option<String>,
    /// Do not listen to MIDI at all.
    pub midi_off: bool,
}

impl Prefs {
    /// `~/.doinu/devices`, or `DOINU_DEVICES`.
    pub fn path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("DOINU_DEVICES") {
            return Some(PathBuf::from(p));
        }
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".doinu").join("devices"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| Self::parse(&t))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let mut p = Self::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            let value = value.trim();
            match key.trim() {
                "output" => p.output = Some(value.to_string()),
                "buffer" => p.buffer = value.parse().ok().filter(|b| BUFFERS.contains(b)),
                "midi" if value == "off" => p.midi_off = true,
                "midi" => p.midi = Some(value.to_string()),
                _ => {}
            }
        }
        p
    }

    fn text(&self) -> String {
        let mut t = String::new();
        let mut line = |k: &str, v: &str| t.push_str(&format!("{k}={v}\n"));
        if let Some(o) = &self.output {
            line("output", o);
        }
        if let Some(b) = self.buffer {
            line("buffer", &b.to_string());
        }
        if self.midi_off {
            line("midi", "off");
        } else if let Some(m) = &self.midi {
            line("midi", m);
        }
        t
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.text())
    }
}

/// Names of the output devices, the system's default first.
pub fn outputs() -> Vec<String> {
    let host = cpal::default_host();
    let name = |d: &cpal::Device| d.description().ok().map(|d| d.name().to_string());
    let mut names: Vec<String> = host
        .default_output_device()
        .as_ref()
        .and_then(name)
        .into_iter()
        .collect();
    for n in host
        .output_devices()
        .into_iter()
        .flatten()
        .filter_map(|d| name(&d))
    {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_survive_a_restart() {
        for p in [
            Prefs::default(),
            Prefs {
                output: Some("Scarlett 2i2 = USB".into()),
                buffer: Some(64),
                midi: Some("Keystation 49".into()),
                midi_off: false,
            },
            Prefs {
                midi_off: true,
                ..Prefs::default()
            },
        ] {
            assert_eq!(Prefs::parse(&p.text()), p);
        }
        assert_eq!(Prefs::parse("buffer=7\nrubbish").buffer, None);
    }
}
