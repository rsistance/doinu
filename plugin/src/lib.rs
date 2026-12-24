//! doinu's sounds as a CLAP instrument. All this crate does is speak the
//! plugin interface; the instrument is [`doinu::instrument`].
//!
//! Who touches what: CLAP promises that calls marked `[main-thread]` never
//! overlap each other, nor do those marked `[audio-thread]`, and that a
//! plugin is not processing while it is activated or deactivated. So each
//! side has a cell of its own, and they meet only in atomics and two
//! lock-free queues.

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_NOTE_CHOKE, CLAP_EVENT_NOTE_OFF,
    CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_VALUE, CLAP_EVENT_TRANSPORT, CLAP_TRANSPORT_HAS_TEMPO,
    clap_event_header, clap_event_midi, clap_event_note, clap_event_param_value,
    clap_event_transport, clap_input_events, clap_output_events,
};
use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_STEREO, clap_audio_port_info,
    clap_plugin_audio_ports,
};
use clap_sys::ext::note_ports::{
    CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, clap_note_port_info,
    clap_plugin_note_ports,
};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_HIDDEN,
    CLAP_PARAM_IS_STEPPED, CLAP_PARAM_RESCAN_INFO, CLAP_PARAM_RESCAN_TEXT,
    CLAP_PARAM_RESCAN_VALUES, clap_host_params, clap_param_info, clap_plugin_params,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::id::{CLAP_INVALID_ID, clap_id};
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::plugin_features::{
    CLAP_PLUGIN_FEATURE_INSTRUMENT, CLAP_PLUGIN_FEATURE_STEREO, CLAP_PLUGIN_FEATURE_SYNTHESIZER,
};
use clap_sys::process::{
    CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR, clap_process, clap_process_status,
};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;
use doinu::instrument::{self, Instrument, Kind, Loaded, SOUND, knobs_of, params};
use rtrb::{Consumer, Producer, RingBuffer};

/// The most settings a project may hold; ours take about 2 KB.
const MAX_STATE: usize = 1 << 20;

struct Plugin {
    clap: clap_plugin,
    host: *const clap_host,
    /// Every parameter, as f64 bits: what the host sees.
    values: Vec<AtomicU64>,
    /// The values were changed from the main thread.
    stale: AtomicBool,
    main: UnsafeCell<Main>,
    audio: UnsafeCell<Option<Audio>>,
}

/// Belongs to the main thread.
#[derive(Default)]
struct Main {
    /// The sound the audio thread has, or is about to get.
    sound: Option<usize>,
    lines: Option<Lines>,
}

/// New sounds out to the audio thread, old ones back.
type Lines = (Producer<Box<Loaded>>, Consumer<Box<Loaded>>);

/// Belongs to the audio thread while the plugin is active.
struct Audio {
    instrument: Instrument,
    /// Interleaved; as long as the longest block.
    buffer: Vec<f32>,
    incoming: Consumer<Box<Loaded>>,
    /// Old sounds on their way to be freed.
    outgoing: Producer<Box<Loaded>>,
}

impl Plugin {
    fn value(&self, index: usize) -> f64 {
        self.values
            .get(index)
            .map_or(0.0, |v| f64::from_bits(v.load(Ordering::Relaxed)))
    }

    fn sound(&self) -> usize {
        self.value(0).round().max(0.0) as usize
    }

    fn all(&self) -> Vec<f64> {
        (0..self.values.len()).map(|i| self.value(i)).collect()
    }

    /// Store a value, clamped. Says which parameter it was.
    fn store(&self, id: u32, value: f64) -> Option<(usize, f64)> {
        let index = instrument::index_of(id)?;
        let p = params().get(index)?;
        if !value.is_finite() {
            return None;
        }
        let mut value = value.clamp(p.min, p.max);
        if p.stepped() {
            value = value.round();
        }
        self.values
            .get(index)?
            .store(value.to_bits(), Ordering::Relaxed);
        Some((index, value))
    }

    /// Any thread: ask to be called on the main thread.
    fn call_me(&self) {
        // SAFETY: the host outlives its plugins and `request_callback` is
        // marked thread-safe.
        unsafe {
            if let Some(f) = (*self.host).request_callback {
                f(self.host);
            }
        }
    }

    /// Main thread: tell the host that names, texts or values are new.
    fn rescan(&self, flags: u32) {
        // SAFETY: main thread, host pointer valid for the plugin's life; the
        // extension it returns is a `clap_host_params` or null.
        unsafe {
            let Some(get) = (*self.host).get_extension else {
                return;
            };
            let ext = get(self.host, CLAP_EXT_PARAMS.as_ptr()).cast::<clap_host_params>();
            if let Some(f) = ext.as_ref().and_then(|e| e.rescan) {
                f(self.host, flags);
            }
        }
    }

    /// Main thread: get the wanted sound ready and send it over.
    fn follow_sound(&self) {
        // SAFETY: only called from main-thread functions, which never
        // overlap, and the reference does not outlive this call. `rescan`
        // may call back into us, so it runs after the last use.
        let main = unsafe { &mut *self.main.get() };
        let Some((send, done)) = &mut main.lines else {
            return;
        };
        while done.pop().is_ok() {}
        let sound = self.sound();
        if main.sound == Some(sound) {
            return;
        }
        if send.is_full() {
            self.call_me();
            return;
        }
        if let Some(loaded) = Loaded::new(sound) {
            if send.push(loaded).is_ok() {
                main.sound = Some(sound);
            }
        }
        self.rescan(CLAP_PARAM_RESCAN_INFO | CLAP_PARAM_RESCAN_TEXT);
    }

    /// Take in one event. `audio` is `None` while inactive.
    ///
    /// # Safety
    /// `header` points at a whole event of the type it names.
    unsafe fn event(&self, header: *const clap_event_header, audio: Option<&mut Audio>) {
        // SAFETY: by contract; each cast below follows the event's type.
        unsafe {
            let h = &*header;
            if h.space_id != CLAP_CORE_EVENT_SPACE_ID {
                return;
            }
            if h.type_ == CLAP_EVENT_PARAM_VALUE {
                let e = &*header.cast::<clap_event_param_value>();
                let Some((index, value)) = self.store(e.param_id, e.value) else {
                    return;
                };
                if e.param_id == SOUND {
                    self.call_me();
                } else if let Some(a) = audio {
                    a.instrument.set(index, value);
                }
                return;
            }
            let Some(a) = audio else { return };
            match h.type_ {
                CLAP_EVENT_NOTE_ON => {
                    let e = &*header.cast::<clap_event_note>();
                    if let Ok(key) = usize::try_from(e.key) {
                        a.instrument.note_on(key, e.velocity as f32);
                    }
                }
                CLAP_EVENT_NOTE_OFF | CLAP_EVENT_NOTE_CHOKE => {
                    let e = &*header.cast::<clap_event_note>();
                    match usize::try_from(e.key) {
                        Ok(key) => a.instrument.note_off(key),
                        // -1 means every key.
                        Err(_) => a.instrument.all_off(),
                    }
                }
                CLAP_EVENT_MIDI => {
                    let e = &*header.cast::<clap_event_midi>();
                    a.instrument.midi(&e.data);
                }
                CLAP_EVENT_TRANSPORT => tempo(header.cast(), a),
                _ => {}
            }
        }
    }

    fn process(&self, p: &clap_process) -> clap_process_status {
        // SAFETY: audio thread; nothing else reaches this cell while active.
        let Some(a) = (unsafe { (*self.audio.get()).as_mut() }) else {
            return CLAP_PROCESS_ERROR;
        };
        while !a.outgoing.is_full() {
            let Ok(new) = a.incoming.pop() else { break };
            let old = a.instrument.swap(new);
            // There was room, and only this thread fills the queue.
            if let Err(rtrb::PushError::Full(old)) = a.outgoing.push(old) {
                std::mem::forget(old);
            }
            self.call_me();
        }
        if self.stale.swap(false, Ordering::Acquire) {
            for i in 0..self.values.len() {
                a.instrument.set(i, self.value(i));
            }
        }
        let frames = p.frames_count as usize;
        if frames * 2 > a.buffer.len() {
            return CLAP_PROCESS_ERROR;
        }
        // SAFETY: `transport` is null or valid for this call.
        unsafe { tempo(p.transport, a) };

        let mut done = 0;
        // SAFETY: the event list and what it returns are valid for this call.
        unsafe {
            for header in events(p.in_events) {
                let at = ((*header).time as usize).clamp(done, frames);
                if let Some(part) = a.buffer.get_mut(done * 2..at * 2) {
                    a.instrument.process(part);
                }
                done = at;
                self.event(header, Some(&mut *a));
            }
        }
        if let Some(part) = a.buffer.get_mut(done * 2..frames * 2) {
            a.instrument.process(part);
        }
        // SAFETY: the host passes `audio_outputs_count` buffers, each with
        // `channel_count` channels of `frames_count` samples.
        unsafe { deliver(p, &a.buffer[..frames * 2]) };
        CLAP_PROCESS_CONTINUE
    }
}

/// # Safety
/// `t` is null or points at a transport event.
unsafe fn tempo(t: *const clap_event_transport, a: &mut Audio) {
    // SAFETY: by contract.
    if let Some(t) = unsafe { t.as_ref() } {
        if t.flags & CLAP_TRANSPORT_HAS_TEMPO != 0 {
            a.instrument.set_bpm(t.tempo as f32);
        }
    }
}

/// The events of a list, in the host's order.
///
/// # Safety
/// `list` is null or valid for as long as the iterator is used.
unsafe fn events(list: *const clap_input_events) -> impl Iterator<Item = *const clap_event_header> {
    // SAFETY: by contract.
    let calls = unsafe { list.as_ref() }.and_then(|l| Some((l.size?, l.get?)));
    // SAFETY: `size` and `get` are the list's own functions.
    let count = calls.map_or(0, |(size, _)| unsafe { size(list) });
    (0..count).filter_map(move |i| {
        let (_, get) = calls?;
        // SAFETY: `i` is below the size the list gave.
        let header = unsafe { get(list, i) };
        (!header.is_null()).then_some(header)
    })
}

/// Copy interleaved stereo to the host's first output.
///
/// # Safety
/// `p` describes valid output buffers of at least `audio.len() / 2` frames.
unsafe fn deliver(p: &clap_process, audio: &[f32]) {
    if p.audio_outputs_count == 0 || p.audio_outputs.is_null() {
        return;
    }
    // SAFETY: by contract.
    unsafe {
        let out: &mut clap_audio_buffer = &mut *p.audio_outputs;
        out.constant_mask = 0;
        if out.data32.is_null() {
            return;
        }
        for c in 0..out.channel_count as usize {
            let channel = *out.data32.add(c);
            if channel.is_null() {
                continue;
            }
            for (i, frame) in audio.chunks_exact(2).enumerate() {
                *channel.add(i) = frame.get(c).copied().unwrap_or(0.0);
            }
        }
    }
}

/// The plugin behind a pointer the host hands back.
///
/// # Safety
/// `plugin` came from [`create`] and has not been destroyed.
unsafe fn this<'a>(plugin: *const clap_plugin) -> &'a Plugin {
    // SAFETY: `create` put a leaked `Plugin` there; only shared references
    // to it are ever made.
    unsafe { &*(*plugin).plugin_data.cast::<Plugin>() }
}

/// A panic must not cross into the host: it would take the session with it.
fn guard<T>(otherwise: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(otherwise)
}

/// Put text into a fixed C buffer, cut to fit.
///
/// # Safety
/// `to` points at `room` writable bytes.
unsafe fn put(text: &str, to: *mut c_char, room: usize) {
    if room == 0 || to.is_null() {
        return;
    }
    let mut n = text.len().min(room - 1);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    // SAFETY: `n < room`, and the two do not overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr().cast::<c_char>(), to, n);
        *to.add(n) = 0;
    }
}

// ── plugin ───────────────────────────────────────────────────────────────
// SAFETY for every function below: the host calls them as clap/plugin.h and
// the extension headers prescribe, with a `plugin` made by `create`, pointers
// valid for the call, and on the thread each is marked for.

unsafe extern "C" fn init(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    // SAFETY: see above; this is the last call for this plugin.
    drop(unsafe { Box::from_raw((*plugin).plugin_data.cast::<Plugin>()) });
}

unsafe extern "C" fn activate(plugin: *const clap_plugin, sr: f64, _: u32, max: u32) -> bool {
    guard(false, || {
        // SAFETY: see above.
        let me = unsafe { this(plugin) };
        let sound = me.sound();
        let Some(loaded) = Loaded::new(sound) else {
            return false;
        };
        let (send, incoming) = RingBuffer::new(4);
        let (outgoing, done) = RingBuffer::new(4);
        let audio = Audio {
            instrument: Instrument::new(sr as f32, *loaded, &me.all()),
            buffer: vec![0.0; max as usize * 2],
            incoming,
            outgoing,
        };
        // SAFETY: main thread and not processing, so both cells are ours.
        unsafe {
            *me.main.get() = Main {
                sound: Some(sound),
                lines: Some((send, done)),
            };
            *me.audio.get() = Some(audio);
        }
        true
    })
}

unsafe extern "C" fn deactivate(plugin: *const clap_plugin) {
    guard((), || {
        // SAFETY: see above; main thread and not processing.
        unsafe {
            let me = this(plugin);
            *me.audio.get() = None;
            *me.main.get() = Main::default();
        }
    });
}

unsafe extern "C" fn start_processing(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn stop_processing(_: *const clap_plugin) {}

unsafe extern "C" fn reset(plugin: *const clap_plugin) {
    guard((), || {
        // SAFETY: see above; audio thread.
        if let Some(a) = unsafe { (*this(plugin).audio.get()).as_mut() } {
            a.instrument.reset();
        }
    });
}

unsafe extern "C" fn process(
    plugin: *const clap_plugin,
    p: *const clap_process,
) -> clap_process_status {
    guard(CLAP_PROCESS_ERROR, || {
        // SAFETY: see above.
        unsafe { this(plugin).process(&*p) }
    })
}

unsafe extern "C" fn on_main_thread(plugin: *const clap_plugin) {
    // SAFETY: see above.
    guard((), || unsafe { this(plugin) }.follow_sound());
}

unsafe extern "C" fn get_extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    // SAFETY: `id` is a C string.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_AUDIO_PORTS {
        (&raw const AUDIO_PORTS).cast()
    } else if id == CLAP_EXT_NOTE_PORTS {
        (&raw const NOTE_PORTS).cast()
    } else if id == CLAP_EXT_PARAMS {
        (&raw const PARAMS).cast()
    } else if id == CLAP_EXT_STATE {
        (&raw const STATE).cast()
    } else {
        null()
    }
}

// ── ports ────────────────────────────────────────────────────────────────

static AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(audio_count),
    get: Some(audio_get),
};

unsafe extern "C" fn audio_count(_: *const clap_plugin, input: bool) -> u32 {
    u32::from(!input)
}

unsafe extern "C" fn audio_get(
    _: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if input || index != 0 {
        return false;
    }
    // SAFETY: see above; `info` is ours to fill.
    unsafe {
        let info = &mut *info;
        info.id = 0;
        put("out", info.name.as_mut_ptr(), info.name.len());
        info.flags = CLAP_AUDIO_PORT_IS_MAIN;
        info.channel_count = 2;
        info.port_type = CLAP_PORT_STEREO.as_ptr();
        info.in_place_pair = CLAP_INVALID_ID;
    }
    true
}

static NOTE_PORTS: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(note_count),
    get: Some(note_get),
};

unsafe extern "C" fn note_count(_: *const clap_plugin, input: bool) -> u32 {
    u32::from(input)
}

unsafe extern "C" fn note_get(
    _: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_note_port_info,
) -> bool {
    if !input || index != 0 {
        return false;
    }
    // SAFETY: see above; `info` is ours to fill.
    unsafe {
        let info = &mut *info;
        info.id = 0;
        info.supported_dialects = CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI;
        info.preferred_dialect = CLAP_NOTE_DIALECT_CLAP;
        put("notes", info.name.as_mut_ptr(), info.name.len());
    }
    true
}

// ── parameters ───────────────────────────────────────────────────────────

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(param_count),
    get_info: Some(param_info),
    get_value: Some(param_value),
    value_to_text: Some(param_text),
    text_to_value: Some(param_parse),
    flush: Some(param_flush),
};

unsafe extern "C" fn param_count(_: *const clap_plugin) -> u32 {
    params().len() as u32
}

unsafe extern "C" fn param_info(
    plugin: *const clap_plugin,
    index: u32,
    info: *mut clap_param_info,
) -> bool {
    guard(false, || {
        let Some(p) = params().get(index as usize) else {
            return false;
        };
        // SAFETY: see above; `info` is ours to fill.
        let (me, info) = unsafe { (this(plugin), &mut *info) };
        let knobs = knobs_of(me.sound());
        let (flags, module) = match p.kind {
            // Loading a sound takes a moment, so it is not for automation.
            Kind::Sound => (CLAP_PARAM_IS_ENUM | CLAP_PARAM_IS_STEPPED, ""),
            Kind::Mixer(_) if p.stepped() => {
                (CLAP_PARAM_IS_AUTOMATABLE | CLAP_PARAM_IS_STEPPED, "mixer")
            }
            Kind::Mixer(_) => (CLAP_PARAM_IS_AUTOMATABLE, "mixer"),
            Kind::Knob(i) if i < knobs.len() => (CLAP_PARAM_IS_AUTOMATABLE, "sound"),
            Kind::Knob(_) => (CLAP_PARAM_IS_AUTOMATABLE | CLAP_PARAM_IS_HIDDEN, "sound"),
        };
        info.id = p.id;
        info.flags = flags;
        info.cookie = std::ptr::null_mut();
        (info.min_value, info.max_value, info.default_value) = (p.min, p.max, p.default);
        // SAFETY: both arrays are as long as they say.
        unsafe {
            put(&p.name(&knobs), info.name.as_mut_ptr(), info.name.len());
            put(module, info.module.as_mut_ptr(), info.module.len());
        }
        true
    })
}

unsafe extern "C" fn param_value(plugin: *const clap_plugin, id: clap_id, out: *mut f64) -> bool {
    let Some(index) = instrument::index_of(id) else {
        return false;
    };
    // SAFETY: see above.
    unsafe { *out = this(plugin).value(index) };
    true
}

unsafe extern "C" fn param_text(
    plugin: *const clap_plugin,
    id: clap_id,
    value: f64,
    out: *mut c_char,
    room: u32,
) -> bool {
    guard(false, || {
        let Some(p) = instrument::index_of(id).and_then(|i| params().get(i)) else {
            return false;
        };
        // SAFETY: see above.
        unsafe {
            let knobs = knobs_of(this(plugin).sound());
            put(&p.text(value, &knobs), out, room as usize);
        }
        true
    })
}

unsafe extern "C" fn param_parse(
    plugin: *const clap_plugin,
    id: clap_id,
    text: *const c_char,
    out: *mut f64,
) -> bool {
    guard(false, || {
        // SAFETY: see above; `text` is a C string.
        let (me, text) = unsafe { (this(plugin), CStr::from_ptr(text)) };
        let value = (instrument::index_of(id).and_then(|i| params().get(i)))
            .zip(text.to_str().ok())
            .and_then(|(p, text)| p.parse(text, &knobs_of(me.sound())));
        let Some(value) = value else { return false };
        // SAFETY: see above.
        unsafe { *out = value };
        true
    })
}

unsafe extern "C" fn param_flush(
    plugin: *const clap_plugin,
    list: *const clap_input_events,
    _: *const clap_output_events,
) {
    guard((), || {
        // SAFETY: see above. Called on the audio thread while active and on
        // the main thread otherwise, when the audio cell is empty.
        unsafe {
            let me = this(plugin);
            for header in events(list) {
                me.event(header, (*me.audio.get()).as_mut());
            }
        }
    });
}

// ── state ────────────────────────────────────────────────────────────────

static STATE: clap_plugin_state = clap_plugin_state {
    save: Some(state_save),
    load: Some(state_load),
};

unsafe extern "C" fn state_save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    guard(false, || {
        // SAFETY: see above; the stream takes any part of what it is given.
        unsafe {
            let text = instrument::save(&this(plugin).all());
            let Some(write) = (*stream).write else {
                return false;
            };
            let mut rest = text.as_bytes();
            while !rest.is_empty() {
                let n = write(stream, rest.as_ptr().cast(), rest.len() as u64);
                match usize::try_from(n) {
                    Ok(n) if n > 0 && n <= rest.len() => rest = &rest[n..],
                    _ => return false,
                }
            }
        }
        true
    })
}

unsafe extern "C" fn state_load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    guard(false, || {
        // SAFETY: see above.
        let (me, read) = unsafe { (this(plugin), (*stream).read) };
        let Some(read) = read else { return false };
        let (mut bytes, mut part) = (Vec::new(), [0u8; 4096]);
        loop {
            // SAFETY: `part` is as long as said.
            let n = unsafe { read(stream, part.as_mut_ptr().cast(), part.len() as u64) };
            match usize::try_from(n) {
                Ok(0) => break,
                Ok(n) if n <= part.len() => bytes.extend_from_slice(&part[..n]),
                _ => return false,
            }
            if bytes.len() > MAX_STATE {
                return false;
            }
        }
        let Some(values) = (String::from_utf8(bytes).ok()).and_then(|t| instrument::restore(&t))
        else {
            return false;
        };
        for (slot, v) in me.values.iter().zip(values) {
            slot.store(v.to_bits(), Ordering::Relaxed);
        }
        me.stale.store(true, Ordering::Release);
        me.follow_sound();
        me.rescan(CLAP_PARAM_RESCAN_VALUES | CLAP_PARAM_RESCAN_INFO | CLAP_PARAM_RESCAN_TEXT);
        true
    })
}

// ── entry ────────────────────────────────────────────────────────────────

/// Pointers to constants, which any thread may read.
struct Features([*const c_char; 4]);
// SAFETY: they point at string literals and nobody writes to them.
unsafe impl Sync for Features {}

static FEATURES: Features = Features([
    CLAP_PLUGIN_FEATURE_INSTRUMENT.as_ptr(),
    CLAP_PLUGIN_FEATURE_SYNTHESIZER.as_ptr(),
    CLAP_PLUGIN_FEATURE_STEREO.as_ptr(),
    null(),
]);

const ID: &CStr = c"com.rsistance.doinu";

static DESCRIPTOR: clap_plugin_descriptor = clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: ID.as_ptr(),
    name: c"doinu".as_ptr(),
    vendor: c"rsistance".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"0.1.0".as_ptr(),
    description: c"Every sound of the doinu tracker as an instrument".as_ptr(),
    features: FEATURES.0.as_ptr(),
};

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(plugin_count),
    get_plugin_descriptor: Some(plugin_descriptor),
    create_plugin: Some(create),
};

unsafe extern "C" fn plugin_count(_: *const clap_plugin_factory) -> u32 {
    1
}

unsafe extern "C" fn plugin_descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    if index == 0 {
        &raw const DESCRIPTOR
    } else {
        null()
    }
}

unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    // SAFETY: `id` is null or a C string.
    if host.is_null() || id.is_null() || unsafe { CStr::from_ptr(id) } != ID {
        return null();
    }
    guard(null(), || {
        let me = Box::into_raw(Box::new(Plugin {
            clap: clap_plugin {
                desc: &raw const DESCRIPTOR,
                plugin_data: std::ptr::null_mut(),
                init: Some(init),
                destroy: Some(destroy),
                activate: Some(activate),
                deactivate: Some(deactivate),
                start_processing: Some(start_processing),
                stop_processing: Some(stop_processing),
                reset: Some(reset),
                process: Some(process),
                get_extension: Some(get_extension),
                on_main_thread: Some(on_main_thread),
            },
            host,
            values: (params().iter())
                .map(|p| AtomicU64::new(p.default.to_bits()))
                .collect(),
            stale: AtomicBool::new(false),
            main: UnsafeCell::default(),
            audio: UnsafeCell::new(None),
        }));
        // SAFETY: just made, and nobody else knows it yet.
        unsafe {
            (*me).clap.plugin_data = me.cast();
            &raw const (*me).clap
        }
    })
}

unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    // SAFETY: `id` is a C string.
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        (&raw const FACTORY).cast()
    } else {
        null()
    }
}

/// What a host looks for in the library.
// SAFETY: no other symbol of this name is linked in.
#[unsafe(no_mangle)]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(get_factory),
};
