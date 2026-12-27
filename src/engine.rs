//! The audio engine: a sequencer transport, a voice pool, one channel strip
//! per instrument, two send effects and a master chain.
//!
//! [`Engine::process`] is the audio callback. It never allocates, locks or
//! frees: programs arrive through [`Engine::load`] already built, and the one
//! it replaces is handed back to the caller to drop elsewhere.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::dsp::{Rng, Svf, decay_coef};
use crate::fx::{Amp, BandMeter, Chorus, Crusher, Glue, Limiter, PingPong};
use crate::model::Curve;
use crate::reverb::Reverb;
use crate::sounds::Role;
use crate::strip::{Comp, CompCfg, Eq, EqCfg};
use crate::synth::{Core, Patch, Strike};

pub const MAX_CHANNELS: usize = 32;
pub const VOICES: usize = 72;
const BLOCK: usize = 64;
const STRING_LEN: usize = 4096;
const PENDING: usize = 256;
const RNG_SEED: u32 = 0x00D0_1A11;
const FATE_SEED: u32 = 0x0FA7_E5ED;
const VOICES_PER_CHANNEL: usize = 12;
/// Gate of a note held by hand: longer than anyone holds a key.
const HELD: i64 = i64::MAX / 2;

/// Everything the engine needs to know about one instrument.
#[derive(Clone, Debug)]
pub struct Channel {
    pub name: String,
    pub patch: Patch,
    pub role: Role,
    /// Linear gain: loudness calibration times the mixer level.
    pub gain: f32,
    /// The calibration part of `gain`: brings the sound to the level the
    /// compressor's threshold is measured against.
    pub trim: f32,
    /// -1 left .. 1 right.
    pub pan: f32,
    pub reverb: f32,
    pub delay: f32,
    /// How far the kick pushes this channel down, 0..1.
    pub duck: f32,
    /// The channel that does the pushing; any kick when `None`.
    pub duck_by: Option<u16>,
    /// Seconds.
    pub duck_release: f32,
    pub eq: EqCfg,
    pub comp: CompCfg,
    /// Highpass in Hz, 0 for none.
    pub locut: f32,
    /// Lowpass in Hz, 0 for none.
    pub hicut: f32,
    /// Guitar amplifier and speaker, 0 for none.
    pub amp: f32,
    pub crush: f32,
    pub chorus: f32,
    pub mono: bool,
    /// Channels sharing a non-zero group cut each other off.
    pub choke: u8,
    /// Semitones added to every note.
    pub tune: f32,
    /// Random lateness per note, milliseconds.
    pub human_ms: f32,
    /// Random velocity spread, 0..1.
    pub human_vel: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FxCfg {
    pub reverb_size: f32,
    pub reverb_decay: f32,
    pub reverb_damp: f32,
    pub delay_beats: f32,
    pub delay_feedback: f32,
    /// Linear gain into the master chain.
    pub master: f32,
}

impl Default for FxCfg {
    fn default() -> Self {
        Self {
            reverb_size: 0.55,
            reverb_decay: 0.6,
            reverb_damp: 0.4,
            delay_beats: 0.75,
            delay_feedback: 0.38,
            master: 1.2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    /// Beats from the start of the row.
    pub beat: f64,
    pub chan: u16,
    pub pitch: f32,
    /// 0..1.
    pub vel: f32,
    /// Length in beats.
    pub beats: f32,
    /// Percent chance the note plays, 1..=100.
    pub chance: u8,
    pub glide: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub name: String,
    /// Tempo while this row plays.
    pub bpm: f32,
    pub beats: f64,
    /// Sorted by `beat`.
    pub events: Vec<Event>,
    /// Mixer knobs this row holds or moves.
    pub moves: Vec<Move>,
}

/// Which part of a channel strip a row moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveKnob {
    /// Decibels on top of the channel's own gain.
    Level,
    Hicut,
    Locut,
    Reverb,
    Delay,
    Pan,
    Duck,
    EqLow,
    EqMid,
    EqFreq,
    EqHigh,
    /// The compressor's threshold.
    Comp,
    Amp,
    Crush,
    Chorus,
    /// A knob of the sound itself, by name.
    Sound(&'static str),
}

/// A knob travelling through some values across a row.
#[derive(Clone, Debug)]
pub struct Move {
    pub chan: u16,
    pub knob: MoveKnob,
    /// Spread evenly over the row.
    pub points: Vec<f32>,
    pub curve: Curve,
}

impl Move {
    /// The two points around `along` (0..1) and how far it is between them.
    fn leg(&self, along: f32) -> (f32, f32, f32) {
        let last = self.points.len().saturating_sub(1);
        let x = along.clamp(0.0, 1.0) * last as f32;
        let i = (x as usize).min(last.saturating_sub(1));
        let at = |i: usize| self.points.get(i).copied().unwrap_or(0.0);
        // The very end is the last point, whatever the curve.
        let t = if along >= 1.0 {
            1.0
        } else {
            self.curve.shape(x - i as f32)
        };
        (at(i), at((i + 1).min(last)), t)
    }

    fn line(&self, along: f32) -> f32 {
        let (a, b, t) = self.leg(along);
        a + (b - a) * t
    }

    /// Frequencies are heard as ratios, so they travel by ratio. `off` is
    /// the frequency that stands for a filter being out of the way.
    fn ratio(&self, along: f32, off: f32) -> f32 {
        let (a, b, t) = self.leg(along);
        let hz = |v: f32| if v > 0.0 { v } else { off };
        hz(a) * (hz(b) / hz(a)).powf(t)
    }
}

/// A channel's mixer settings at one moment.
#[derive(Clone, Copy)]
struct Mix {
    gain: f32,
    pan: f32,
    reverb: f32,
    delay: f32,
    locut: f32,
    hicut: f32,
    duck: f32,
    eq: EqCfg,
    comp: CompCfg,
    amp: f32,
    crush: f32,
    chorus: f32,
}

/// A song compiled down to what the engine plays.
#[derive(Clone, Debug)]
pub struct Program {
    pub bpm: f32,
    pub beats_per_bar: u32,
    pub channels: Vec<Channel>,
    pub rows: Vec<Row>,
    pub fx: FxCfg,
}

impl Program {
    pub fn empty() -> Self {
        Self {
            bpm: 120.0,
            beats_per_bar: 4,
            channels: Vec::new(),
            rows: Vec::new(),
            fx: FxCfg::default(),
        }
    }

    pub fn total_beats(&self) -> f64 {
        self.rows.iter().map(|r| r.beats).sum()
    }

    pub fn seconds(&self) -> f64 {
        self.rows
            .iter()
            .map(|r| r.beats * 60.0 / f64::from(r.bpm.max(1.0)))
            .sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayMode {
    /// Play to the end and start again.
    Song,
    /// Repeat one row.
    Row,
    /// Play to the end and stop; offline rendering.
    Once,
}

/// State the UI reads while audio runs.
#[derive(Debug)]
pub struct Shared {
    pub playing: AtomicBool,
    pub row: AtomicU32,
    beat: AtomicU32,
    chan_peak: [AtomicU32; MAX_CHANNELS],
    /// Compressor gain reduction in dB, as f32 bits.
    chan_reduction: [AtomicU32; MAX_CHANNELS],
    master_peak: [AtomicU32; 2],
    pub voices: AtomicU32,
    /// Seconds between the engine writing a sound and the player hearing
    /// it, as f32 bits; the audio device fills it in.
    latency: AtomicU32,
    /// Times the audio thread was too late and the sound broke up.
    dropouts: AtomicU32,
    /// The device went away or changed underneath the stream.
    lost: AtomicBool,
    /// Tempo now, as f32 bits.
    bpm: AtomicU32,
    /// Gain reduction of the limiter, as f32 bits.
    limiter: AtomicU32,
    scope: [AtomicU32; SCOPE_LEN],
    scope_pos: AtomicU32,
}

pub const SCOPE_LEN: usize = 256;

impl Default for Shared {
    fn default() -> Self {
        Self {
            playing: AtomicBool::new(false),
            row: AtomicU32::new(0),
            beat: AtomicU32::new(0),
            chan_peak: std::array::from_fn(|_| AtomicU32::new(0)),
            chan_reduction: std::array::from_fn(|_| AtomicU32::new(0)),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            voices: AtomicU32::new(0),
            latency: AtomicU32::new(0),
            dropouts: AtomicU32::new(0),
            lost: AtomicBool::new(false),
            bpm: AtomicU32::new(120.0f32.to_bits()),
            limiter: AtomicU32::new(1.0f32.to_bits()),
            scope: std::array::from_fn(|_| AtomicU32::new(0)),
            scope_pos: AtomicU32::new(0),
        }
    }
}

impl Shared {
    pub fn beat(&self) -> f32 {
        f32::from_bits(self.beat.load(Ordering::Relaxed))
    }

    pub fn set_latency(&self, seconds: f32) {
        self.latency.store(seconds.to_bits(), Ordering::Relaxed);
    }

    pub fn count_dropout(&self) {
        self.dropouts.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dropouts(&self) -> u32 {
        self.dropouts.load(Ordering::Relaxed)
    }

    pub fn lose_device(&self) {
        self.lost.store(true, Ordering::Relaxed);
    }

    /// Whether the device went away since the last call.
    pub fn take_lost(&self) -> bool {
        self.lost.swap(false, Ordering::Relaxed)
    }

    pub fn latency(&self) -> f32 {
        f32::from_bits(self.latency.load(Ordering::Relaxed))
    }

    /// The beat the player is hearing: behind [`Self::beat`] by the latency,
    /// so below zero when a row has only just begun.
    pub fn heard_beat(&self) -> f32 {
        let bpm = f32::from_bits(self.bpm.load(Ordering::Relaxed));
        self.beat() - self.latency() * bpm / 60.0
    }

    /// Peak of a channel since the last call.
    pub fn take_chan_peak(&self, chan: usize) -> f32 {
        self.chan_peak
            .get(chan)
            .map_or(0.0, |a| f32::from_bits(a.swap(0, Ordering::Relaxed)))
    }

    /// What a channel's compressor is taking off right now, dB.
    pub fn chan_reduction(&self, chan: usize) -> f32 {
        self.chan_reduction
            .get(chan)
            .map_or(0.0, |a| f32::from_bits(a.load(Ordering::Relaxed)))
    }

    pub fn take_master_peak(&self) -> (f32, f32) {
        (
            f32::from_bits(self.master_peak[0].swap(0, Ordering::Relaxed)),
            f32::from_bits(self.master_peak[1].swap(0, Ordering::Relaxed)),
        )
    }

    pub fn limiter_gain(&self) -> f32 {
        f32::from_bits(self.limiter.load(Ordering::Relaxed))
    }

    /// The most recent output, oldest first, decimated for a scope.
    pub fn scope(&self, out: &mut [f32; SCOPE_LEN]) {
        let pos = self.scope_pos.load(Ordering::Relaxed) as usize;
        for (i, o) in out.iter_mut().enumerate() {
            *o = f32::from_bits(self.scope[(pos + i) % SCOPE_LEN].load(Ordering::Relaxed));
        }
    }
}

/// A channel's mixer settings, with whatever the playing row does to them.
fn moved(ch: &Channel, index: usize, row: Option<&Row>, along: f32) -> Mix {
    let mut m = Mix {
        gain: ch.gain,
        pan: ch.pan,
        reverb: ch.reverb,
        delay: ch.delay,
        locut: ch.locut,
        hicut: ch.hicut,
        duck: ch.duck,
        eq: ch.eq,
        comp: ch.comp,
        amp: ch.amp,
        crush: ch.crush,
        chorus: ch.chorus,
    };
    let Some(row) = row else {
        return m;
    };
    for mv in row.moves.iter().filter(|mv| usize::from(mv.chan) == index) {
        match mv.knob {
            MoveKnob::Level => m.gain = ch.gain * crate::dsp::db_to_gain(mv.line(along)),
            MoveKnob::Pan => m.pan = mv.line(along),
            MoveKnob::Reverb => m.reverb = mv.line(along),
            MoveKnob::Delay => m.delay = mv.line(along),
            MoveKnob::Hicut => m.hicut = mv.ratio(along, 20_000.0),
            MoveKnob::Locut => m.locut = mv.ratio(along, 20.0),
            MoveKnob::Duck => m.duck = mv.line(along),
            MoveKnob::EqLow => m.eq.low = mv.line(along),
            MoveKnob::EqMid => m.eq.mid = mv.line(along),
            MoveKnob::EqFreq => m.eq.mid_hz = mv.ratio(along, 1000.0),
            MoveKnob::EqHigh => m.eq.high = mv.line(along),
            MoveKnob::Comp => m.comp.threshold = mv.line(along),
            MoveKnob::Amp => m.amp = mv.line(along),
            MoveKnob::Crush => m.crush = mv.line(along),
            MoveKnob::Chorus => m.chorus = mv.line(along),
            MoveKnob::Sound(_) => {}
        }
    }
    m
}

/// The row whose moves apply now and how far through it the song is. Once
/// the song has ended its last row stays where it arrived, so a fade-out
/// holds while the tail rings.
fn place(
    program: &Program,
    at: (usize, f64),
    playing: bool,
    finished: bool,
) -> Option<(&Row, f32)> {
    if !playing && !finished {
        return None;
    }
    let row = program.rows.get(at.0)?;
    let along = if finished {
        1.0
    } else {
        (at.1 / row.beats.max(1e-9)).clamp(0.0, 1.0) as f32
    };
    Some((row, along))
}

/// A channel's sound with its knobs where the row has them now, or `None`
/// when the row leaves them alone. The copy shares its sample data, so making
/// and dropping it does not touch the heap.
fn turned(program: &Program, row: &Row, chan: usize, along: f32) -> Option<Patch> {
    let mut patch: Option<Patch> = None;
    for mv in row.moves.iter().filter(|m| usize::from(m.chan) == chan) {
        if let MoveKnob::Sound(name) = mv.knob {
            if patch.is_none() {
                patch = Some(program.channels.get(chan)?.patch.clone());
            }
            if let Some(p) = &mut patch {
                p.turn(name, mv.line(along));
            }
        }
    }
    patch
}

/// Non-negative floats order the same as their bits, so a peak hold is one
/// atomic max.
fn store_peak(slot: &AtomicU32, v: f32) {
    slot.fetch_max(v.abs().min(64.0).to_bits(), Ordering::Relaxed);
}

#[derive(Debug)]
struct Voice {
    core: Core,
    chan: usize,
    pitch: f32,
    /// Samples until the note is released.
    gate: i64,
    released: bool,
    /// 1 while sounding; ramps to 0 when the voice is being cut.
    fade: f32,
    cutting: bool,
    age: u64,
    string: Vec<f32>,
}

impl Voice {
    fn active(&self) -> bool {
        !matches!(self.core, Core::Idle)
    }
}

#[derive(Debug)]
struct Strip {
    l: [f32; BLOCK],
    r: [f32; BLOCK],
    locut: [Svf; 2],
    hicut: [Svf; 2],
    chorus: Chorus,
    crusher: Crusher,
    amp: Amp,
    eq: Eq,
    comp: Comp,
    /// How far down this channel is pushed now, 1 right after a trigger.
    duck: f32,
    last_pitch: f32,
    gain: f32,
}

impl Strip {
    fn new(sr: f32) -> Self {
        Self {
            l: [0.0; BLOCK],
            r: [0.0; BLOCK],
            locut: [Svf::default(); 2],
            hicut: [Svf::default(); 2],
            chorus: Chorus::new(sr),
            crusher: Crusher::default(),
            amp: Amp::new(sr),
            eq: Eq::new(sr),
            comp: Comp::new(),
            duck: 0.0,
            last_pitch: 60.0,
            gain: 0.0,
        }
    }

    fn reset(&mut self, sr: f32) {
        self.locut = [Svf::default(); 2];
        self.hicut = [Svf::default(); 2];
        self.chorus.reset(sr);
        self.crusher = Crusher::default();
        self.amp = Amp::new(sr);
        self.eq = Eq::new(sr);
        self.comp = Comp::new();
        (self.duck, self.last_pitch, self.gain) = (0.0, 60.0, 0.0);
    }
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    samples: i64,
    event: Event,
}

/// Per-channel and master measurements, kept only when asked for.
#[derive(Debug)]
pub struct Taps {
    pub channels: Vec<BandMeter>,
    /// The mix before the master chain.
    pub premaster: BandMeter,
    pub master: BandMeter,
}

/// One stem being recorded: the channels sent to it, with effects of its own
/// when the wet signal belongs in the stem.
#[derive(Debug)]
struct Bus {
    l: [f32; BLOCK],
    r: [f32; BLOCK],
    rev: [[f32; BLOCK]; 2],
    del: [[f32; BLOCK]; 2],
    fx: Option<(Reverb, PingPong)>,
    out: Vec<f32>,
}

/// A note the sequencer played: chance already decided, timing still as
/// written.
#[derive(Clone, Copy, Debug)]
pub struct Fired {
    pub row: usize,
    pub event: Event,
}

/// Which stems to record.
#[derive(Clone, Debug, Default)]
pub struct Split {
    /// The stem each channel goes to.
    pub bus_of: Vec<usize>,
    pub buses: usize,
    /// Leave reverb and delay out of the stems and record them on their own.
    pub returns: bool,
}

/// Everything a bounce needs beside the finished mix, recorded in the same
/// pass so that all of it is one performance. Audio is interleaved stereo
/// from before the master chain; the caller drains it after every
/// [`Engine::process`].
#[derive(Debug, Default)]
pub struct Capture {
    pub mix: Vec<f32>,
    buses: Vec<Bus>,
    bus_of: Vec<usize>,
    returns: bool,
    pub reverb: Vec<f32>,
    pub delay: Vec<f32>,
    pub fired: Vec<Fired>,
}

impl Capture {
    /// What stem `i` recorded since it was last cleared.
    pub fn stem(&self, i: usize) -> &[f32] {
        self.buses.get(i).map_or(&[], |b| &b.out)
    }

    /// Forget the recorded audio, keeping the notes.
    pub fn clear_audio(&mut self) {
        self.mix.clear();
        self.reverb.clear();
        self.delay.clear();
        for b in &mut self.buses {
            b.out.clear();
        }
    }
}

#[derive(Debug)]
pub struct Engine {
    sr: f32,
    program: Arc<Program>,
    voices: Vec<Voice>,
    strips: Vec<Strip>,
    reverb: Reverb,
    delay: PingPong,
    glue: Glue,
    limiter: Limiter,
    /// Noise inside the voices.
    rng: Rng,
    /// Chance and humanising. Apart from `rng`, whose use depends on the
    /// sample rate, so a song makes the same choices at every rate.
    fate: Rng,
    age: u64,
    mutes: u64,

    playing: bool,
    mode: PlayMode,
    row: usize,
    beat: f64,
    next: usize,
    pending: Vec<Pending>,
    finished: bool,

    preview: Option<Box<Channel>>,
    /// Leave the master compressor and limiter out.
    open_master: bool,
    shared: Arc<Shared>,
    scope_count: u32,
    taps: Option<Box<Taps>>,
    capture: Option<Box<Capture>>,
}

impl Engine {
    pub fn new(sr: f32, shared: Arc<Shared>) -> Self {
        let mut e = Self {
            sr,
            program: Arc::new(Program::empty()),
            voices: (0..VOICES)
                .map(|_| Voice {
                    core: Core::Idle,
                    chan: 0,
                    pitch: 60.0,
                    gate: 0,
                    released: false,
                    fade: 1.0,
                    cutting: false,
                    age: 0,
                    string: vec![0.0; STRING_LEN],
                })
                .collect(),
            strips: (0..=MAX_CHANNELS).map(|_| Strip::new(sr)).collect(),
            reverb: Reverb::new(sr),
            delay: PingPong::new(sr),
            glue: Glue::new(sr),
            limiter: Limiter::new(sr),
            rng: Rng::new(RNG_SEED),
            fate: Rng::new(FATE_SEED),
            age: 0,
            mutes: 0,
            playing: false,
            mode: PlayMode::Song,
            row: 0,
            beat: 0.0,
            next: 0,
            pending: Vec::with_capacity(PENDING),
            finished: false,
            preview: None,
            open_master: false,
            shared,
            scope_count: 0,
            taps: None,
            capture: None,
        };
        e.apply_fx();
        e
    }

    pub fn sample_rate(&self) -> f32 {
        self.sr
    }

    /// Hand the sound over before the master chain, for a host that mixes
    /// it with others. Also spares the limiter's delay.
    pub fn open_master(&mut self) {
        self.open_master = true;
    }

    /// Back to silence and to the state after `new`, with the same program.
    /// Does not allocate.
    pub fn reset(&mut self) {
        self.stop();
        for v in &mut self.voices {
            v.core = Core::Idle;
            v.cutting = false;
        }
        for s in &mut self.strips {
            s.reset(self.sr);
        }
        self.reverb.reset();
        self.delay.clear();
        self.glue = Glue::new(self.sr);
        self.limiter = Limiter::new(self.sr);
        (self.rng, self.fate) = (Rng::new(RNG_SEED), Rng::new(FATE_SEED));
        self.age = 0;
        self.pending.clear();
        self.finished = false;
    }

    /// Change a channel of the loaded program in place. `None` while someone
    /// else holds the program too.
    pub fn channel_mut(&mut self, chan: usize) -> Option<&mut Channel> {
        Arc::get_mut(&mut self.program)?.channels.get_mut(chan)
    }

    /// Follow a host's tempo.
    pub fn set_bpm(&mut self, bpm: f32) {
        if self.program.bpm == bpm {
            return;
        }
        if let Some(p) = Arc::get_mut(&mut self.program) {
            p.bpm = bpm;
            let feedback = p.fx.delay_feedback;
            let seconds = self.delay_seconds();
            self.delay.configure(seconds, feedback, self.sr);
        }
    }

    /// Measure every channel and the master from now on. Allocates; call
    /// before audio starts.
    pub fn enable_taps(&mut self) {
        self.taps = Some(Box::new(Taps {
            channels: (0..MAX_CHANNELS).map(|_| BandMeter::new(self.sr)).collect(),
            premaster: BandMeter::new(self.sr),
            master: BandMeter::new(self.sr),
        }));
    }

    /// Record the mix, the stems and the notes from now on. Allocates while
    /// running, so it is for offline rendering only; call after `load`.
    pub fn enable_capture(&mut self, split: &Split) {
        let (fx, seconds) = (self.program.fx, self.delay_seconds());
        let buses = (0..split.buses)
            .map(|_| Bus {
                l: [0.0; BLOCK],
                r: [0.0; BLOCK],
                rev: [[0.0; BLOCK]; 2],
                del: [[0.0; BLOCK]; 2],
                fx: (!split.returns).then(|| {
                    let mut reverb = Reverb::new(self.sr);
                    reverb.configure(fx.reverb_size, fx.reverb_decay, fx.reverb_damp);
                    let mut delay = PingPong::new(self.sr);
                    delay.configure(seconds, fx.delay_feedback, self.sr);
                    (reverb, delay)
                }),
                out: Vec::new(),
            })
            .collect();
        self.capture = Some(Box::new(Capture {
            buses,
            bus_of: split.bus_of.clone(),
            returns: split.returns,
            ..Capture::default()
        }));
    }

    pub fn capture_mut(&mut self) -> Option<&mut Capture> {
        self.capture.as_deref_mut()
    }

    pub fn taps(&self) -> Option<&Taps> {
        self.taps.as_deref()
    }

    /// Worst gain reduction so far: (glue compressor, limiter), linear.
    pub fn gain_reduction(&self) -> (f32, f32) {
        (self.glue.min_gain, self.limiter.min_gain)
    }

    /// Most the compressor on a channel has taken off, dB.
    pub fn channel_reduction(&self, chan: usize) -> f32 {
        self.strips.get(chan).map_or(0.0, |s| s.comp.deepest)
    }

    /// Fraction of samples on which the limiter was working.
    pub fn limiter_activity(&self, samples: u64) -> f32 {
        if samples == 0 {
            0.0
        } else {
            self.limiter.active as f32 / samples as f32
        }
    }

    fn delay_seconds(&self) -> f32 {
        self.program.fx.delay_beats * 60.0 / self.program.bpm.max(20.0)
    }

    fn apply_fx(&mut self) {
        let fx = self.program.fx;
        self.reverb
            .configure(fx.reverb_size, fx.reverb_decay, fx.reverb_damp);
        let seconds = self.delay_seconds();
        self.delay.configure(seconds, fx.delay_feedback, self.sr);
    }

    /// Swap in a new program, keeping the transport where it is. Returns the
    /// old one so the caller can drop it off the audio thread.
    pub fn load(&mut self, program: Arc<Program>) -> Arc<Program> {
        let old = std::mem::replace(&mut self.program, program);
        let channels = &self.program.channels;
        for v in &mut self.voices {
            let Some(ch) = channels.get(v.chan) else {
                if v.chan != MAX_CHANNELS {
                    v.core = Core::Idle;
                }
                continue;
            };
            if v.active() && !v.core.matches(&ch.patch) {
                v.core = Core::Idle;
            }
        }
        self.pending.clear();
        self.apply_fx();
        if self.row >= self.program.rows.len() {
            self.row = 0;
            self.beat = 0.0;
        }
        self.seek_events();
        if self.program.rows.is_empty() {
            self.playing = false;
        }
        old
    }

    fn seek_events(&mut self) {
        self.next = self
            .program
            .rows
            .get(self.row)
            .map_or(0, |r| r.events.partition_point(|e| e.beat < self.beat));
    }

    pub fn play(&mut self, row: usize, mode: PlayMode) {
        if self.program.rows.is_empty() {
            return;
        }
        self.row = row.min(self.program.rows.len() - 1);
        self.beat = 0.0;
        self.next = 0;
        self.mode = mode;
        self.playing = true;
        self.finished = false;
        self.pending.clear();
    }

    pub fn set_mode(&mut self, mode: PlayMode) {
        self.mode = mode;
    }

    /// Stop the transport and let sounding notes ring out. A second stop
    /// cuts them.
    pub fn stop(&mut self) {
        let was_playing = self.playing;
        self.playing = false;
        self.pending.clear();
        for v in &mut self.voices {
            if !v.active() {
                continue;
            }
            if was_playing {
                v.gate = 0;
            } else {
                v.cutting = true;
            }
        }
    }

    pub fn set_mutes(&mut self, mask: u64) {
        self.mutes = mask;
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// True once a [`PlayMode::Once`] run has reached the end of the song.
    pub fn finished(&self) -> bool {
        self.finished
    }

    pub fn position(&self) -> (usize, f64) {
        (self.row, self.beat)
    }

    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active()).count()
    }

    /// Play one note on a channel of the loaded program, outside the song.
    pub fn note(&mut self, chan: usize, pitch: f32, vel: f32, seconds: f32) {
        if chan < self.program.channels.len() {
            let samples = (seconds * self.sr) as i64;
            self.start_voice(chan, pitch, vel, samples, false);
        }
    }

    /// A key goes down: the note sounds until [`Self::note_off`].
    pub fn note_on(&mut self, chan: usize, pitch: f32, vel: f32) {
        // Played legato, a mono sound slides, as an overlap does in a song.
        let glide = (self.voices.iter()).any(|v| v.active() && v.chan == chan && !v.released);
        if chan < self.program.channels.len() {
            self.start_voice(chan, pitch, vel, HELD, glide);
        }
    }

    pub fn note_off(&mut self, chan: usize, pitch: f32) {
        let Some(tune) = self.channel(chan).map(|c| c.tune) else {
            return;
        };
        for v in &mut self.voices {
            // Only notes held by hand; the song's own look after themselves.
            if v.chan == chan && v.gate > HELD / 2 && (v.pitch - pitch - tune).abs() < 0.01 {
                v.gate = 0;
            }
        }
    }

    /// Install a sound that is not part of the song, for auditioning. Returns
    /// the previous one to be dropped off the audio thread.
    pub fn set_preview(&mut self, channel: Option<Box<Channel>>) -> Option<Box<Channel>> {
        for v in &mut self.voices {
            if v.chan == MAX_CHANNELS {
                v.core = Core::Idle;
            }
        }
        std::mem::replace(&mut self.preview, channel)
    }

    pub fn preview_note(&mut self, pitch: f32, vel: f32, seconds: f32) {
        if self.preview.is_some() {
            let samples = (seconds * self.sr) as i64;
            self.start_voice(MAX_CHANNELS, pitch, vel, samples, false);
        }
    }

    fn channel(&self, chan: usize) -> Option<&Channel> {
        if chan == MAX_CHANNELS {
            self.preview.as_deref()
        } else {
            self.program.channels.get(chan)
        }
    }

    fn start_voice(&mut self, chan: usize, pitch: f32, vel: f32, gate: i64, glide: bool) {
        if chan < 64 && self.mutes & (1 << chan) != 0 {
            return;
        }
        let Some(ch) = self.channel(chan) else {
            return;
        };
        let (mono, choke, role, tune, human_vel) =
            (ch.mono, ch.choke, ch.role, ch.tune, ch.human_vel);
        let vel = (vel * (1.0 + self.fate.bipolar() * human_vel)).clamp(0.02, 1.0);
        let pitch = pitch + tune;
        let last = self.strips[chan].last_pitch;
        self.strips[chan].last_pitch = pitch;

        for i in 0..=MAX_CHANNELS {
            let pushed = self.channel(i).is_some_and(|c| match c.duck_by {
                Some(by) => usize::from(by) == chan,
                None => role == Role::Kick,
            });
            if pushed {
                self.strips[i].duck = 1.0;
            }
        }
        if choke > 0 {
            for i in 0..self.voices.len() {
                let other = self.voices[i].chan;
                if !self.voices[i].active() || other == chan {
                    continue;
                }
                if self.channel(other).is_some_and(|c| c.choke == choke) {
                    self.voices[i].cutting = true;
                }
            }
        }

        let mut same_channel = 0;
        for v in &mut self.voices {
            if !v.active() || v.chan != chan || v.cutting {
                continue;
            }
            if mono {
                if glide && !v.released && v.core.slide_to(pitch, vel) {
                    v.pitch = pitch;
                    v.gate = gate.max(1);
                    return;
                }
                v.cutting = true;
            } else if (v.pitch - pitch).abs() < 0.01 {
                // The same note again: the old one would only phase against it.
                v.cutting = true;
            } else {
                same_channel += 1;
            }
        }
        if same_channel >= VOICES_PER_CHANNEL {
            if let Some(i) = self.oldest_on(chan) {
                self.voices[i].cutting = true;
            }
        }

        let slot = self.free_slot();
        let turned = place(
            &self.program,
            (self.row, self.beat),
            self.playing,
            self.finished,
        )
        .and_then(|(row, along)| turned(&self.program, row, chan, along));
        let patch = if chan == MAX_CHANNELS {
            self.preview.as_deref().map(|c| &c.patch)
        } else {
            self.program.channels.get(chan).map(|c| &c.patch)
        };
        let Some(patch) = turned.as_ref().or(patch) else {
            return;
        };
        let strike = Strike {
            pitch,
            vel,
            glide_from: (glide && mono).then_some(last),
        };
        let voice = &mut self.voices[slot];
        voice.core = Core::start(patch, strike, self.sr, &mut self.rng, &mut voice.string);
        voice.chan = chan;
        voice.pitch = pitch;
        voice.gate = gate.max(1);
        voice.released = false;
        voice.fade = 1.0;
        voice.cutting = false;
        self.age += 1;
        voice.age = self.age;
    }

    fn oldest_on(&self, chan: usize) -> Option<usize> {
        self.voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.active() && v.chan == chan && !v.cutting)
            .min_by_key(|(_, v)| v.age)
            .map(|(i, _)| i)
    }

    fn free_slot(&self) -> usize {
        if let Some(i) = self.voices.iter().position(|v| !v.active()) {
            return i;
        }
        // Steal: something already fading, else released, else the oldest.
        let rank = |v: &Voice| (u8::from(!v.cutting), u8::from(!v.released), v.age);
        self.voices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| rank(v))
            .map_or(0, |(i, _)| i)
    }

    fn fire(&mut self, e: Event) {
        if e.chance < 100 && self.fate.unit() * 100.0 >= f32::from(e.chance) {
            return;
        }
        if let Some(c) = self.capture.as_mut() {
            c.fired.push(Fired {
                row: self.row,
                event: e,
            });
        }
        let chan = e.chan as usize;
        let human = self.program.channels.get(chan).map_or(0.0, |c| c.human_ms);
        if human > 0.0 && self.pending.len() < PENDING {
            let late = (self.fate.unit() * human * 0.001 * self.sr) as i64;
            if late > 0 {
                self.pending.push(Pending {
                    samples: late,
                    event: e,
                });
                return;
            }
        }
        self.start_event(e);
    }

    /// Beats per minute right now: the playing row's, else the song's.
    fn tempo(&self) -> f32 {
        self.program
            .rows
            .get(self.row)
            .map_or(self.program.bpm, |r| r.bpm)
            .max(1.0)
    }

    fn start_event(&mut self, e: Event) {
        let spb = f64::from(self.sr) * 60.0 / f64::from(self.tempo());
        let gate = (f64::from(e.beats) * spb) as i64;
        self.start_voice(e.chan as usize, e.pitch, e.vel, gate, e.glide);
    }

    /// Fill an interleaved buffer of `channels`-wide frames.
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        let channels = channels.max(1);
        let frames = out.len() / channels;
        let mut done = 0;
        while done < frames {
            let mut n = (frames - done).min(BLOCK);
            if self.playing {
                n = self.advance(n);
            }
            let chunk = &mut out[done * channels..(done + n) * channels];
            self.render(chunk, channels, n);
            done += n;
        }
        self.shared.playing.store(self.playing, Ordering::Relaxed);
        self.shared.row.store(self.row as u32, Ordering::Relaxed);
        self.shared
            .bpm
            .store(self.tempo().to_bits(), Ordering::Relaxed);
        self.shared
            .beat
            .store((self.beat as f32).to_bits(), Ordering::Relaxed);
        self.shared
            .voices
            .store(self.active_voices() as u32, Ordering::Relaxed);
        self.shared
            .limiter
            .store(self.limiter.gain().to_bits(), Ordering::Relaxed);
    }

    /// Fire every event that is due, then say how many samples may be
    /// rendered before the next one. Moves the transport by that many.
    fn advance(&mut self, max: usize) -> usize {
        let spb = f64::from(self.sr) * 60.0 / f64::from(self.tempo());
        let mut guard = 0;
        loop {
            guard += 1;
            let program = Arc::clone(&self.program);
            let Some(row) = program.rows.get(self.row) else {
                self.playing = false;
                return max;
            };
            if row.beats <= 0.0 || guard > 10_000 {
                self.playing = false;
                return max;
            }
            // Events due now.
            while let Some(e) = row.events.get(self.next) {
                if e.beat > self.beat + 1e-9 {
                    break;
                }
                self.next += 1;
                self.fire(*e);
            }
            let until_event = row
                .events
                .get(self.next)
                .map_or(f64::MAX, |e| (e.beat - self.beat) * spb);
            let until_end = (row.beats - self.beat) * spb;
            if until_end < 0.5 {
                // End of the row.
                self.beat = 0.0;
                self.next = 0;
                match self.mode {
                    PlayMode::Row => {}
                    PlayMode::Song => self.row = (self.row + 1) % program.rows.len(),
                    PlayMode::Once => {
                        if self.row + 1 >= program.rows.len() {
                            self.playing = false;
                            self.finished = true;
                            return max;
                        }
                        self.row += 1;
                    }
                }
                continue;
            }
            let n = (until_event.min(until_end).ceil().max(1.0) as usize).min(max);
            self.beat += n as f64 / spb;
            return n;
        }
    }

    fn render(&mut self, out: &mut [f32], channels: usize, n: usize) {
        let nch = self.program.channels.len().min(MAX_CHANNELS);

        // Humanised notes whose time has come.
        let mut i = 0;
        while i < self.pending.len() {
            self.pending[i].samples -= n as i64;
            if self.pending[i].samples <= 0 {
                let e = self.pending.swap_remove(i).event;
                self.start_event(e);
            } else {
                i += 1;
            }
        }

        for s in &mut self.strips {
            s.l[..n].fill(0.0);
            s.r[..n].fill(0.0);
        }

        let fade_step = 1.0 / (0.004 * self.sr);
        let mut tmp_l = [0.0f32; BLOCK];
        let mut tmp_r = [0.0f32; BLOCK];
        // Where the transport is in its row, for knobs that move across it.
        let (playing_row, along) = match place(
            &self.program,
            (self.row, self.beat),
            self.playing,
            self.finished,
        ) {
            Some((row, along)) => (Some(row), along),
            None => (None, 0.0),
        };
        let turned: [Option<Patch>; MAX_CHANNELS] = std::array::from_fn(|c| {
            playing_row.and_then(|row| turned(&self.program, row, c, along))
        });
        let program = &self.program;
        let preview = self.preview.as_deref();
        for v in &mut self.voices {
            if !v.active() {
                continue;
            }
            let ch = if v.chan == MAX_CHANNELS {
                preview
            } else {
                program.channels.get(v.chan)
            };
            let Some(ch) = ch else {
                v.core = Core::Idle;
                continue;
            };
            if !v.released {
                v.gate -= n as i64;
                if v.gate <= 0 {
                    v.released = true;
                    v.core.release();
                }
            }
            let patch = (turned.get(v.chan))
                .and_then(Option::as_ref)
                .unwrap_or(&ch.patch);
            let strip = &mut self.strips[v.chan];
            let alive = if v.cutting {
                tmp_l[..n].fill(0.0);
                tmp_r[..n].fill(0.0);
                let alive = v.core.render(
                    patch,
                    self.sr,
                    &mut self.rng,
                    &mut v.string,
                    &mut tmp_l[..n],
                    &mut tmp_r[..n],
                );
                for k in 0..n {
                    v.fade = (v.fade - fade_step).max(0.0);
                    strip.l[k] += tmp_l[k] * v.fade;
                    strip.r[k] += tmp_r[k] * v.fade;
                }
                alive && v.fade > 0.0
            } else {
                v.core.render(
                    patch,
                    self.sr,
                    &mut self.rng,
                    &mut v.string,
                    &mut strip.l[..n],
                    &mut strip.r[..n],
                )
            };
            if !alive {
                v.core = Core::Idle;
            }
        }

        let mut mix_l = [0.0f32; BLOCK];
        let mut mix_r = [0.0f32; BLOCK];
        let mut rev_l = [0.0f32; BLOCK];
        let mut rev_r = [0.0f32; BLOCK];
        let mut del_l = [0.0f32; BLOCK];
        let mut del_r = [0.0f32; BLOCK];
        for c in 0..=nch {
            let (ch, index) = if c == nch {
                (preview, MAX_CHANNELS)
            } else {
                (program.channels.get(c), c)
            };
            let Some(ch) = ch else {
                continue;
            };
            let ch_mix = if playing_row.is_some() && index < MAX_CHANNELS {
                moved(ch, index, playing_row, along)
            } else {
                moved(ch, index, None, 0.0)
            };
            let strip = &mut self.strips[index];
            if ch_mix.locut > 0.0 {
                for f in &mut strip.locut {
                    f.set(ch_mix.locut, 0.707, self.sr);
                }
            }
            if ch_mix.hicut > 0.0 {
                for f in &mut strip.hicut {
                    f.set(ch_mix.hicut, 0.707, self.sr);
                }
            }
            strip.eq.set(ch_mix.eq, self.sr);
            if ch_mix.amp > 0.0 {
                strip.amp.process(
                    ch_mix.amp,
                    ch.trim,
                    ch.role == Role::Bass,
                    &mut strip.l[..n],
                    &mut strip.r[..n],
                );
            }
            for k in 0..n {
                let (mut l, mut r) = (strip.l[k], strip.r[k]);
                if ch_mix.locut > 0.0 {
                    l = strip.locut[0].highpass(l);
                    r = strip.locut[1].highpass(r);
                }
                if ch_mix.hicut > 0.0 {
                    l = strip.hicut[0].lowpass(l);
                    r = strip.hicut[1].lowpass(r);
                }
                (strip.l[k], strip.r[k]) = strip.eq.process(l, r);
            }
            strip.comp.process(
                &ch_mix.comp,
                ch.trim,
                self.sr,
                &mut strip.l[..n],
                &mut strip.r[..n],
            );
            let pan = ch_mix.pan.clamp(-1.0, 1.0);
            let (pl, pr) = ((1.0 - pan).min(1.0), (1.0 + pan).min(1.0));
            let mut duck = strip.duck;
            let duck_coef = decay_coef(ch.duck_release, self.sr);
            let mut peak = 0.0f32;
            let mut bus = self.capture.as_mut().and_then(|cap| {
                let i = *cap.bus_of.get(index)?;
                cap.buses.get_mut(i)
            });
            let target = ch_mix.gain;
            let gain_step = (target - strip.gain) / n as f32;
            for k in 0..n {
                let (mut l, mut r) = (strip.l[k], strip.r[k]);
                if ch_mix.crush > 0.0 {
                    (l, r) = strip.crusher.process(l, r, ch_mix.crush);
                }
                if ch_mix.chorus > 0.0 {
                    (l, r) = strip.chorus.process(l, r, ch_mix.chorus);
                }
                strip.gain += gain_step;
                let g = strip.gain * (1.0 - ch_mix.duck * duck);
                duck *= duck_coef;
                l *= g * pl;
                r *= g * pr;
                peak = peak.max(l.abs()).max(r.abs());
                mix_l[k] += l;
                mix_r[k] += r;
                rev_l[k] += l * ch_mix.reverb;
                rev_r[k] += r * ch_mix.reverb;
                del_l[k] += l * ch_mix.delay;
                del_r[k] += r * ch_mix.delay;
                if let Some(b) = bus.as_mut() {
                    b.l[k] += l;
                    b.r[k] += r;
                    b.rev[0][k] += l * ch_mix.reverb;
                    b.rev[1][k] += r * ch_mix.reverb;
                    b.del[0][k] += l * ch_mix.delay;
                    b.del[1][k] += r * ch_mix.delay;
                }
                if let Some(t) = self.taps.as_mut() {
                    if let Some(m) = t.channels.get_mut(index) {
                        m.push(l, r);
                    }
                }
            }
            strip.gain = target;
            strip.duck *= duck_coef.powi(n as i32);
            if index < MAX_CHANNELS {
                store_peak(&self.shared.chan_peak[index], peak);
                self.shared.chan_reduction[index]
                    .store(strip.comp.reduction().to_bits(), Ordering::Relaxed);
            }
        }

        let master = program.fx.master;
        if let Some(cap) = self.capture.as_mut() {
            for b in &mut cap.buses {
                for k in 0..n {
                    let (mut l, mut r) = (b.l[k], b.r[k]);
                    if let Some((reverb, delay)) = &mut b.fx {
                        let (wl, wr) = reverb.process(b.rev[0][k], b.rev[1][k]);
                        let (dl, dr) = delay.process(b.del[0][k], b.del[1][k]);
                        l += wl + dl;
                        r += wr + dr;
                    }
                    b.out.extend([l * master, r * master]);
                }
                for lane in [&mut b.l, &mut b.r] {
                    lane.fill(0.0);
                }
                for lane in b.rev.iter_mut().chain(&mut b.del) {
                    lane.fill(0.0);
                }
            }
        }
        let (mut peak_l, mut peak_r) = (0.0f32, 0.0f32);
        for k in 0..n {
            let (wl, wr) = self.reverb.process(rev_l[k], rev_r[k]);
            let (dl, dr) = self.delay.process(del_l[k], del_r[k]);
            let l = (mix_l[k] + wl + dl) * master;
            let r = (mix_r[k] + wr + dr) * master;
            if let Some(t) = self.taps.as_mut() {
                t.premaster.push(l, r);
            }
            if let Some(cap) = self.capture.as_mut() {
                cap.mix.extend([l, r]);
                if cap.returns {
                    cap.reverb.extend([wl * master, wr * master]);
                    cap.delay.extend([dl * master, dr * master]);
                }
            }
            let (l, r) = if self.open_master {
                (l, r)
            } else {
                let (l, r) = self.glue.process(l, r);
                self.limiter.process(l, r)
            };
            if let Some(t) = self.taps.as_mut() {
                t.master.push(l, r);
            }
            peak_l = peak_l.max(l.abs());
            peak_r = peak_r.max(r.abs());
            let frame = &mut out[k * channels..(k + 1) * channels];
            match frame {
                [m] => *m = (l + r) * 0.5,
                [a, b, rest @ ..] => {
                    *a = l;
                    *b = r;
                    rest.fill(0.0);
                }
                [] => {}
            }
            self.scope_count += 1;
            if self.scope_count >= 6 {
                self.scope_count = 0;
                let pos = self.shared.scope_pos.load(Ordering::Relaxed) as usize % SCOPE_LEN;
                self.shared.scope[pos].store(((l + r) * 0.5).to_bits(), Ordering::Relaxed);
                self.shared
                    .scope_pos
                    .store(((pos + 1) % SCOPE_LEN) as u32, Ordering::Relaxed);
            }
        }
        store_peak(&self.shared.master_peak[0], peak_l);
        store_peak(&self.shared.master_peak[1], peak_r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_passes_through_its_points() {
        let mv = |points: &[f32], curve| Move {
            chan: 0,
            knob: MoveKnob::Level,
            points: points.to_vec(),
            curve,
        };
        for (_, name) in Curve::ALL {
            let curve = Curve::ALL.iter().find(|c| c.1 == name).unwrap().0;
            let m = mv(&[0.0, 10.0, 4.0], curve);
            assert_eq!(
                (m.line(0.0), m.line(0.5), m.line(1.0)),
                (0.0, 10.0, 4.0),
                "{name}"
            );
        }
        assert_eq!(mv(&[7.0], Curve::Line).line(0.3), 7.0);
        assert_eq!(mv(&[0.0, 10.0], Curve::Step).line(0.99), 0.0);
        assert!(mv(&[0.0, 10.0], Curve::Slow).line(0.5) < 5.0);
        assert!(mv(&[0.0, 10.0], Curve::Fast).line(0.5) > 5.0);
        // Halfway from 100 Hz to 10 kHz is 1 kHz to the ear.
        assert!((mv(&[100.0, 10_000.0], Curve::Line).ratio(0.5, 20.0) - 1000.0).abs() < 1.0);
    }

    #[test]
    fn a_held_key_sounds_until_it_is_let_go() {
        let song = crate::parse::load(
            "inst o keys.house human=0 tune=2 reverb=0 delay=0\npattern a\n  o .\n",
        )
        .unwrap();
        let mut e = Engine::new(48_000.0, Arc::new(Shared::default()));
        drop(e.load(Arc::new(crate::compile::compile(&song))));
        let mut out = vec![0.0f32; 96_000];
        let mut second = |e: &mut Engine| {
            e.process(&mut out, 2);
            out[48_000..].iter().fold(0.0f32, |m, x| m.max(x.abs()))
        };
        e.note_on(0, 60.0, 0.8);
        e.note_on(0, 64.0, 0.8);
        for _ in 0..4 {
            assert!(second(&mut e) > 0.01);
        }
        e.note_off(0, 60.0);
        second(&mut e);
        assert_eq!(e.active_voices(), 1);
        e.note_off(0, 64.0);
        second(&mut e);
        second(&mut e);
        assert_eq!(e.active_voices(), 0);
    }
}
