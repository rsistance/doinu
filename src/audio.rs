//! The live audio device. The engine runs inside the device callback; the
//! rest of the program talks to it through a lock-free command queue and
//! reads back through [`Shared`].

use std::sync::Arc;

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::engine::{Channel, Engine, PlayMode, Program, Shared};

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
}

pub struct Audio {
    tx: Producer<Cmd>,
    trash: Consumer<Trash>,
    pub shared: Arc<Shared>,
    pub sample_rate: f32,
    pub device: String,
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
    /// Open the default output device and start the engine on it.
    pub fn start() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no audio output device"))?;
        let name = device
            .description()
            .map_or_else(|_| "unknown".into(), |d| d.name().to_string());
        let config = device.default_output_config()?;
        let sample_rate = config.sample_rate() as f32;
        let channels = config.channels() as usize;

        let (tx, mut rx) = RingBuffer::<Cmd>::new(1024);
        let (mut trash_tx, trash) = RingBuffer::<Trash>::new(256);
        let shared = Arc::new(Shared::default());
        let mut engine = Engine::new(sample_rate, Arc::clone(&shared));

        let callback = move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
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
            engine.process(data, channels);
        };
        let on_error = |e: cpal::Error| eprintln!("audio: {e}");
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                device.build_output_stream(config.into(), callback, on_error, None)?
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
