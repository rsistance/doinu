//! The live audio device. The engine runs inside the device callback; the
//! rest of the program talks to it through a lock-free command queue and
//! reads back through [`Shared`].

use std::sync::Arc;

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::devices::Prefs;
use crate::engine::{Channel, Engine, PlayMode, Program, Shared};
use crate::live::LiveNote;

#[derive(Debug)]
pub enum Cmd {
    Load(Arc<Program>),
    Play {
        row: usize,
        mode: PlayMode,
    },
    Stop,
    Mode(PlayMode),
    Mutes(u64),
    /// Read notes played by hand from here from now on.
    Keyboards(Consumer<LiveNote>),
    Note {
        chan: usize,
        pitch: f32,
        vel: f32,
        seconds: f32,
    },
    Preview(Option<Box<Channel>>),
    PreviewNote {
        pitch: f32,
        vel: f32,
        seconds: f32,
    },
}

/// Things the audio thread is done with, sent back so they are freed
/// somewhere that is allowed to take its time.
#[derive(Debug)]
#[expect(
    dead_code,
    reason = "the payloads exist only to be dropped on the receiving thread"
)]
enum Trash {
    Program(Arc<Program>),
    Channel(Option<Box<Channel>>),
    Keyboards(Consumer<LiveNote>),
}

pub struct Audio {
    tx: Producer<Cmd>,
    trash: Consumer<Trash>,
    pub shared: Arc<Shared>,
    pub sample_rate: f32,
    pub device: String,
    /// Frames per buffer, when the device was told.
    pub buffer: Option<u32>,
    /// Set when the chosen device is gone and the default took over.
    pub fell_back: bool,
    /// Notes played by hand go in here; taken by [`crate::live::Keyboards`].
    pub live: Option<Producer<LiveNote>>,
    _stream: cpal::Stream,
}

impl std::fmt::Debug for Audio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audio")
            .field("device", &self.device)
            .field("sample_rate", &self.sample_rate)
            .finish()
    }
}

impl Audio {
    /// Open the chosen output device, or the default one when it is not
    /// there, and start the engine on it.
    pub fn start(prefs: &Prefs) -> Result<Self> {
        let host = cpal::default_host();
        let named = |d: &cpal::Device| {
            (d.description().ok()).is_some_and(|d| Some(d.name()) == prefs.output.as_deref())
        };
        let chosen = prefs
            .output
            .as_ref()
            .and_then(|_| host.output_devices().ok()?.find(named));
        let fell_back = prefs.output.is_some() && chosen.is_none();
        let device = chosen
            .or_else(|| host.default_output_device())
            .ok_or_else(|| anyhow!("no audio output device"))?;
        let name = device
            .description()
            .map_or_else(|_| "unknown".into(), |d| d.name().to_string());
        let config = device.default_output_config()?;
        let sample_rate = config.sample_rate() as f32;
        let channels = config.channels() as usize;

        let sample_format = config.sample_format();
        let buffer = prefs.buffer.map(|b| match config.buffer_size() {
            cpal::SupportedBufferSize::Range { min, max } => b.clamp(*min, *max),
            cpal::SupportedBufferSize::Unknown => b,
        });
        let mut config: cpal::StreamConfig = config.into();
        if let Some(b) = buffer {
            config.buffer_size = cpal::BufferSize::Fixed(b);
        }

        let (live, mut played) = RingBuffer::<LiveNote>::new(256);
        let (tx, mut rx) = RingBuffer::<Cmd>::new(1024);
        let (mut trash_tx, trash) = RingBuffer::<Trash>::new(256);
        let shared = Arc::new(Shared::default());
        let callback_shared = Arc::clone(&shared);
        let mut engine = Engine::new(sample_rate, Arc::clone(&shared));

        let callback = move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
            while let Ok(cmd) = rx.pop() {
                let trash = match cmd {
                    Cmd::Load(p) => Some(Trash::Program(engine.load(p))),
                    Cmd::Preview(c) => Some(Trash::Channel(engine.set_preview(c))),
                    Cmd::Play { row, mode } => {
                        engine.play(row, mode);
                        None
                    }
                    Cmd::Stop => {
                        engine.stop();
                        None
                    }
                    Cmd::Mode(m) => {
                        engine.set_mode(m);
                        None
                    }
                    Cmd::Keyboards(rx) => {
                        Some(Trash::Keyboards(std::mem::replace(&mut played, rx)))
                    }
                    Cmd::Mutes(m) => {
                        engine.set_mutes(m);
                        None
                    }
                    Cmd::Note {
                        chan,
                        pitch,
                        vel,
                        seconds,
                    } => {
                        engine.note(chan, pitch, vel, seconds);
                        None
                    }
                    Cmd::PreviewNote {
                        pitch,
                        vel,
                        seconds,
                    } => {
                        engine.preview_note(pitch, vel, seconds);
                        None
                    }
                };
                if let Some(t) = trash {
                    // If the queue is full the value is freed here instead:
                    // a rare glitch beats a leak.
                    drop(trash_tx.push(t));
                }
            }
            while let Ok(note) = played.pop() {
                match note {
                    LiveNote::On { chan, pitch, vel } => {
                        engine.note_on(chan, f32::from(pitch), vel);
                    }
                    LiveNote::Off { chan, pitch } => engine.note_off(chan, f32::from(pitch)),
                }
            }
            engine.process(data, channels);
            // The engine's beat is the end of this buffer. On average half a
            // buffer has played by the time anyone asks.
            let stamp = info.timestamp();
            let ahead = stamp.playback.duration_since(stamp.callback).as_secs_f32();
            let half = (data.len() / channels.max(1)) as f32 / sample_rate / 2.0;
            callback_shared.set_latency(ahead + half);
        };
        // Printing would land in the middle of the tracker's screen.
        let error_shared = Arc::clone(&shared);
        let on_error = move |e: cpal::Error| match e.kind() {
            cpal::ErrorKind::Xrun => error_shared.count_dropout(),
            cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated => {
                error_shared.lose_device();
            }
            _ => {}
        };
        let stream = match sample_format {
            cpal::SampleFormat::F32 => {
                device.build_output_stream(config, callback, on_error, None)?
            }
            other => {
                return Err(anyhow!(
                    "unsupported sample format {other:?}; doinu needs a float output device"
                ));
            }
        };
        stream.play()?;
        Ok(Self {
            tx,
            trash,
            shared,
            sample_rate,
            device: name,
            buffer,
            fell_back,
            live: Some(live),
            _stream: stream,
        })
    }

    pub fn send(&mut self, cmd: Cmd) {
        // A full queue means the audio thread has stalled; dropping the
        // command is the only thing that does not make it worse.
        drop(self.tx.push(cmd));
        self.collect();
    }

    /// Free what the audio thread handed back.
    pub fn collect(&mut self) {
        while self.trash.pop().is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    /// A note from a keyboard sounds on a real card, soon enough to play.
    /// Far too quiet to hear.
    #[test]
    #[ignore = "needs a sound card; run with --ignored"]
    fn a_small_buffer_answers_a_key_quickly() {
        let prefs = Prefs {
            output: std::env::var("DOINU_TEST_OUTPUT").ok(),
            buffer: Some(64),
            ..Prefs::default()
        };
        let mut audio = Audio::start(&prefs).unwrap();
        assert!(!audio.fell_back);
        let song = crate::parse::load("inst p keys.house\npattern a\n  p .\n").unwrap();
        audio.send(Cmd::Load(Arc::new(crate::compile::compile(&song))));
        let wait = || std::thread::sleep(std::time::Duration::from_millis(300));
        wait();
        let mut keys = audio.live.take().unwrap();
        let (chan, pitch) = (0, 60);
        keys.push(LiveNote::On {
            chan,
            pitch,
            vel: 1e-6,
        })
        .unwrap();
        wait();
        assert_eq!(audio.shared.voices.load(Ordering::Relaxed), 1);
        keys.push(LiveNote::Off { chan, pitch }).unwrap();
        wait();
        wait();
        assert_eq!(audio.shared.voices.load(Ordering::Relaxed), 0);
        let ms = audio.shared.latency() * 1000.0;
        println!("{}: {ms:.1} ms", audio.device);
        assert!(ms > 0.0 && ms < 40.0, "{ms}");
    }
}
