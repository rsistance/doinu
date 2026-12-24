//! Playing by hand from a MIDI keyboard. Notes go from the MIDI thread
//! straight to the audio thread; the interface only gets a copy, to show and
//! record them.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use midir::{Ignore, MidiInput, MidiInputConnection};
use rtrb::Producer;

use crate::devices::Prefs;
use crate::engine::Shared;

/// A key going down or up, for the engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LiveNote {
    On { chan: usize, pitch: u8, vel: f32 },
    Off { chan: usize, pitch: u8 },
}

/// The same for the interface, with where in the song it was heard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Played {
    pub note: LiveNote,
    pub row: usize,
    /// Beats from the start of the row; below zero just after it began,
    /// when the player still heard the end of the one before.
    pub beat: f32,
}

/// Turns MIDI messages into notes. Remembers which channel each key went to,
/// so that choosing another instrument with a key held leaves nothing stuck,
/// and holds back releases while the sustain pedal is down.
#[derive(Debug)]
pub struct Router {
    sounding: [Option<usize>; 128],
    waiting: [bool; 128],
    pedal: bool,
}

impl Default for Router {
    fn default() -> Self {
        Self {
            sounding: [None; 128],
            waiting: [false; 128],
            pedal: false,
        }
    }
}

impl Router {
    pub fn message(&mut self, bytes: &[u8], chan: usize, out: &mut impl FnMut(LiveNote)) {
        let (status, a, b) = match *bytes {
            [s, a, b, ..] => (s & 0xF0, a & 0x7F, b & 0x7F),
            _ => return,
        };
        let key = usize::from(a);
        match status {
            0x90 if b > 0 => self.down(key, f32::from(b) / 127.0, chan, out),
            0x80 | 0x90 => self.up(key, out),
            0xB0 if a == 64 => {
                self.pedal = b >= 64;
                if !self.pedal {
                    for key in 0..128 {
                        if self.waiting[key] {
                            self.release(key, out);
                        }
                    }
                }
            }
            // All sound off, all notes off.
            0xB0 if a == 120 || a == 123 => self.silence(out),
            _ => {}
        }
    }

    /// A key goes down. Keys above 127 do not exist.
    pub fn down(&mut self, key: usize, vel: f32, chan: usize, out: &mut impl FnMut(LiveNote)) {
        if key >= 128 {
            return;
        }
        // The same key again without a release in between.
        self.release(key, out);
        self.sounding[key] = Some(chan);
        out(LiveNote::On {
            chan,
            pitch: key as u8,
            vel,
        });
    }

    /// A key comes up; the pedal may hold its note.
    pub fn up(&mut self, key: usize, out: &mut impl FnMut(LiveNote)) {
        if key >= 128 {
            return;
        }
        if self.pedal {
            self.waiting[key] = true;
        } else {
            self.release(key, out);
        }
    }

    fn release(&mut self, key: usize, out: &mut impl FnMut(LiveNote)) {
        self.waiting[key] = false;
        if let Some(chan) = self.sounding[key].take() {
            out(LiveNote::Off {
                chan,
                pitch: key as u8,
            });
        }
    }

    pub fn silence(&mut self, out: &mut impl FnMut(LiveNote)) {
        self.pedal = false;
        for key in 0..128 {
            self.release(key, out);
        }
    }
}

/// Where notes go. Shared by every connected keyboard; only MIDI threads
/// take the lock, never the audio thread.
struct Outlet {
    ring: Producer<LiveNote>,
    ui: mpsc::Sender<Played>,
    shared: Arc<Shared>,
}

impl Outlet {
    fn send(&mut self, note: LiveNote) {
        // Full means the audio thread has stalled; nothing to wait for.
        self.ring.push(note).ok();
        let played = Played {
            note,
            row: self.shared.row.load(Ordering::Relaxed) as usize,
            beat: self.shared.heard_beat(),
        };
        self.ui.send(played).ok();
    }
}

struct Port {
    router: Router,
    outlet: Arc<Mutex<Outlet>>,
    target: Arc<AtomicU32>,
}

/// The keyboards being listened to. Dropping it stops listening and lets go
/// of every held note.
pub struct Keyboards {
    open: Vec<(String, MidiInputConnection<Port>)>,
}

impl std::fmt::Debug for Keyboards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.open.iter().map(|(n, _)| n))
            .finish()
    }
}

/// Names of the MIDI inputs there are.
pub fn inputs() -> Vec<String> {
    let Ok(midi) = MidiInput::new("doinu") else {
        return Vec::new();
    };
    midi.ports()
        .iter()
        .filter_map(|p| midi.port_name(p).ok())
        .collect()
}

impl Keyboards {
    /// Listen to the chosen keyboard, or to all of them. `target` holds the
    /// channel that is played.
    pub fn open(
        prefs: &Prefs,
        ring: Producer<LiveNote>,
        shared: &Arc<Shared>,
        target: &Arc<AtomicU32>,
        ui: mpsc::Sender<Played>,
    ) -> Self {
        let outlet = Arc::new(Mutex::new(Outlet {
            ring,
            ui,
            shared: Arc::clone(shared),
        }));
        let mut open = Vec::new();
        if prefs.midi_off {
            return Self { open };
        }
        for name in inputs() {
            if prefs.midi.as_ref().is_some_and(|m| *m != name) {
                continue;
            }
            // Connecting uses the client up, so each port gets its own.
            let Ok(mut midi) = MidiInput::new("doinu") else {
                break;
            };
            midi.ignore(Ignore::All);
            let Some(port) = midi
                .ports()
                .into_iter()
                .find(|p| midi.port_name(p).is_ok_and(|n| n == name))
            else {
                continue;
            };
            let state = Port {
                router: Router::default(),
                outlet: Arc::clone(&outlet),
                target: Arc::clone(target),
            };
            let heard = |_: u64, bytes: &[u8], p: &mut Port| {
                let chan = p.target.load(Ordering::Relaxed) as usize;
                let mut out = p.outlet.lock().unwrap_or_else(PoisonError::into_inner);
                p.router.message(bytes, chan, &mut |n| out.send(n));
            };
            if let Ok(c) = midi.connect(&port, "doinu", heard, state) {
                open.push((name, c));
            }
        }
        Self { open }
    }

    pub fn names(&self) -> Vec<&str> {
        self.open.iter().map(|(n, _)| n.as_str()).collect()
    }
}

impl Drop for Keyboards {
    fn drop(&mut self) {
        for (_, connection) in self.open.drain(..) {
            let (_, mut port) = connection.close();
            let mut out = port.outlet.lock().unwrap_or_else(PoisonError::into_inner);
            port.router.silence(&mut |n| out.send(n));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(messages: &[(&[u8], usize)]) -> Vec<LiveNote> {
        let mut router = Router::default();
        let mut out = Vec::new();
        for (bytes, chan) in messages {
            router.message(bytes, *chan, &mut |n| out.push(n));
        }
        out
    }

    fn off(chan: usize, pitch: u8) -> LiveNote {
        LiveNote::Off { chan, pitch }
    }

    #[test]
    fn a_release_follows_the_key_to_the_instrument_it_struck() {
        let n = play(&[(&[0x91, 60, 127], 2), (&[0x81, 60, 0], 5)]);
        assert_eq!(
            n,
            [
                LiveNote::On {
                    chan: 2,
                    pitch: 60,
                    vel: 1.0
                },
                off(2, 60)
            ]
        );
        // Velocity zero is a release; a release of nothing is nothing.
        let n = play(&[
            (&[0x90, 60, 9], 0),
            (&[0x90, 60, 0], 0),
            (&[0x80, 61, 0], 0),
        ]);
        assert_eq!(n[1..], [off(0, 60)]);
    }

    #[test]
    fn the_pedal_holds_notes_until_it_lifts() {
        let n = play(&[
            (&[0xB0, 64, 127], 0),
            (&[0x90, 60, 90], 0),
            (&[0x80, 60, 0], 0),
            (&[0x90, 64, 90], 0),
            (&[0xB0, 64, 0], 0),
            (&[0x80, 64, 0], 0),
        ]);
        assert_eq!(n[2..], [off(0, 60), off(0, 64)]);
        assert_eq!(n.len(), 4);
    }

    #[test]
    fn panic_lets_everything_go_and_noise_is_ignored() {
        let n = play(&[
            (&[0x90, 60, 90], 1),
            (&[0xF8], 1),
            (&[], 1),
            (&[0xE0, 0, 64], 1),
            (&[0xB0, 123, 0], 1),
        ]);
        assert_eq!(n[1..], [off(1, 60)]);
    }

    /// The whole way through the system's MIDI service, from a virtual
    /// keyboard to the ring the audio thread reads.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs the system's MIDI service; run with --ignored"]
    fn a_virtual_keyboard_is_heard() {
        use midir::os::unix::VirtualOutput;
        let name = format!("doinu test {}", std::process::id());
        let mut keyboard = midir::MidiOutput::new("doinu test")
            .unwrap()
            .create_virtual(&name)
            .unwrap();
        let (ring, mut notes) = rtrb::RingBuffer::new(64);
        let (ui, seen) = mpsc::channel();
        let prefs = Prefs {
            midi: inputs().into_iter().find(|n| n.contains(&name)),
            ..Prefs::default()
        };
        assert!(prefs.midi.is_some(), "{:?}", inputs());
        let target = Arc::new(AtomicU32::new(3));
        let shared = Arc::new(Shared::default());
        let open = Keyboards::open(&prefs, ring, &shared, &target, ui);
        assert_eq!(open.names().len(), 1);
        keyboard.send(&[0x90, 64, 100]).unwrap();
        let wait = std::time::Duration::from_secs(2);
        let got = seen.recv_timeout(wait).unwrap().note;
        assert!(matches!(
            got,
            LiveNote::On {
                chan: 3,
                pitch: 64,
                ..
            }
        ));
        assert_eq!(notes.pop().unwrap(), got);
        // Unplugging lets go of the held key.
        drop(open);
        assert_eq!(notes.pop().unwrap(), off(3, 64));
    }
}
