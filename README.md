# doinu

A terminal tracker and music station built so that an agent can write a song
that sounds good on the first try — and a person can then play with it using
the mouse. *Doinu* is Basque for melody.

```
cargo install --git https://github.com/rsistance/doinu doinu
doinu new house -o night.doinu     # a full starter song
doinu night.doinu                  # open the tracker
```

## Ask for a song

```
doinu ask night.doinu "a warm lo-fi beat with a piano melody" --new
doinu ask night.doinu "make the drums busier in the last section"
```

In the tracker the same thing is the violet **✦ Ask Claude** button (`c`):
type a sentence, or click one of the ideas, and keep playing while it works.
The request goes to [Claude Code](https://claude.com/claude-code) on your
machine (`claude -p`, no tools) together with the language guide, the sound
list and — for a change — the song on screen. doinu parses, lints and
renders every draft that comes back and returns whatever is wrong with it:
a note outside the key, a part out of its range, a bar with the wrong count,
a mix where one instrument buries the rest. A draft is only loaded once it
has no errors, and up to four are tried to clear the warnings too. A new
song then gets one more pass: doinu hands Claude the measured mix and a
producer's notes on the song's shape (drums that never drop out, a melody
that never varies, nothing that moves over time), and keeps the result only
if it still checks clean. Undo brings the old song back. `DOINU_CLAUDE_MODEL` picks the model.

## For agents

The whole language is one page: `doinu guide`. A song is a text file.

```
key D minor
bpm 124
inst kick kick.909
inst clap clap.808
inst hat  hat.closed
inst bass bass.sub
inst keys keys.rhodes
prog main  i | VI | III | VII
pattern beat
  kick  x... x... x... x...
  clap  .... x... .... x...
  hat   ..x. ..x. ..x. ..xo
pattern groove
  bass  @1 . . @1  . . @3 .  @1 . . .  . . @1' .
  keys  @ _ _ .  . . @ _  _ _ . .  . . . .
song
  intro: beat prog=main
  main:  beat groove prog=main x4
```

- **Hard to write a wrong note.** Notes are scale degrees (`1`–`7`) and chord
  tones (`@1`, `@3`, `@` for the whole voiced chord) over a progression, so
  they follow the `key` line and the chord under them.
- **130 sounds, mixed for you.** Every sound is loudness-calibrated and sits
  at a level, register and reverb send that suits its role. Kicks duck the
  bass; a glue compressor and limiter sit on the master.
- **Electric guitars and an amp.** `guitar.clean`, `.chorus`, `.crunch`, `.fuzz`
  and `bass.pick` play through a modelled amplifier and speaker. `amp=0.4` puts
  any other instrument through it.
- **`doinu check FILE`** lists every mistake with its line and the fix:
  unknown sounds (with the nearest real ones), miscounted bars, notes out of
  key or range, chords on a mono sound.
- **`doinu analyze FILE`** renders the song about fifty times faster than
  real time and reports what a listener would hear, in numbers: each
  progression spelled out in notes, each instrument's range, level, share of
  the mix and spectrum, loudness per section, and mix notes in plain words.
- **`doinu play FILE --watch`** and the tracker both reload the file when it
  changes, so an agent edits while a person listens.
- **`doinu export FILE`** writes a folder a DAW session can start from: the
  finished mix, the mix before mastering, a stem per instrument with reverb
  and delay on their own, a `.dawproject` session that opens in Bitwig,
  Cubase or Studio One with everything in place, a MIDI file (a track per
  instrument, tempo map, sections as markers) and a sheet with tempo, key, chords and bar numbers.
- **`doinu stems FILE`** bounces drums, bass, chords and melody (`--each`: one
  per instrument). Stems are recorded from the same performance as the mix and
  go through the same mastering gain, so on separate tracks they add up to it.
- **The sounds as a plugin.** `plugin/bundle.sh --install` builds a CLAP
  instrument for Bitwig, Reaper, Studio One and other hosts that load CLAP
  (Ableton Live and Logic do not): every built-in sound, its own knobs, the
  channel strip, all open to automation. It plays before doinu's master chain,
  so the studio does the mastering.
- **Delivery settings** on `render`, `stems` and `export`: `--lufs -14` masters
  to a loudness, `--ceiling -1` caps the true peak, `--bits 16|24|32f`,
  `--rate 44100|48000|88200|96000`. Loudness is measured to ITU-R BS.1770.
- **Samples.** `inst brk sample:break.wav bars=2 slices=8` loads a WAV, fits
  it to the tempo and cuts it into eight slices that a lane replays by
  number; `tuned:` plays a recording as notes. `doinu sample FILE.wav`
  describes a file and suggests the lines.
- **9,600 free recordings, one command away.** `doinu packs` lists nineteen
  public-domain packs (CC0 or Unlicense, each licence read before it was
  listed): drum machines and acoustic kits, breaks and loops, grand piano,
  organ, harp, vibraphone, basses, cello, sax, guitar, West African drums,
  chord stabs in every key, risers, field recordings. `doinu packs get
  --starter` fetches 580 MB, `--all` 3.4 GB, into `~/.doinu/samples`.
- **`doinu chop FILE.wav`** cuts a recording at its hits (or into N equal
  parts) and writes the slices; `hits=1` on a sample does the same inside a
  song.
- **Shorthand that makes music less mechanical**: euclidean rhythms
  `x(3,8)`, steps that come round every Nth pass `x/4`, `pattern b from a`
  variations, `arp=updown`, `strum=0.5`, lane swells `vel=60>110`.
- **`doinu review FILE`**: a teacher's and a producer's notes for an agent
  to act on — strong beats that miss the chord, unrecovered leaps, flat
  dynamics, pads in the bass register, a drum bar that never changes, an
  ending away from home. The Ask engine runs the same checks on its drafts.
- **Movement.** `bass.cutoff=0.2>0.7:slow` on a section opens a synth across
  it; `bass.level=-18>0` fades a part in. Every knob of a sound and most of
  the mixer can be held or moved per section, through several points and along
  a curve. In the tracker, click a knob's value.
- **Time.** Any bar can have any number of steps (triplets are 12 or 24),
  each instrument may have its own `swing`, each step can sit early or late
  (`x>20`, `x<10`), and a section can have its own tempo (`bpm=90`).

Ten styles ship as complete songs: `doinu styles`.

## The tracker

`doinu FILE` opens one screen: the song on top — sections down the side,
one column per instrument, a block wherever an instrument plays — and a
detail area below with three tabs. Everything is a click target, every value
has ◂ ▸ arrows and scrolls, and the bar at the bottom says what the thing
under the pointer does.

- **Notes**: click a block and its notes open here. Drums are a row of steps
  to click on and off; pitched parts get a piano roll whose upper rows are
  the scale and whose lower rows follow the chords.
- **Mixer**: a fader, meter, mute and solo per instrument.
- **Strip**: the selected instrument's equaliser with its curve, its
  compressor with a gain-reduction meter, and which instrument ducks it.
- **Instrument**: the selected instrument's knobs, each with a line saying
  what it does, and a button to change its sound.
- The list on the left auditions a sound on click and adds it as a track.
- Buttons under the song act on the selection: loop, rename, duplicate or
  remove a section; switch an instrument off for one section.
- **Grid** in the Notes toolbar re-quantizes an instrument's part to 4, 8,
  16 or 32 steps a bar, or 6, 12, 24 for triplets, moving each note to the
  nearest new step. **Timing** nudges one step early or late.
- Click the tempo in time with the music to tap it in; `÷2` and `×2` give
  half and double time; each section has its own tempo stepper.
- WAV files beside the song show under **YOUR SAMPLES** in the sound list,
  and the Instrument tab draws the recording with its region and slices.
- **Piano**: a pitched instrument shows a keyboard under its notes and on
  its Instrument tab. Keys light in the instrument's colour as the song
  plays them, the notes of the selected step are marked, dots show the
  song's key. Click a key to hear it; while writing notes the key goes on
  the selected step and the cursor moves on.
- **Whole-line tools** under the notes: move a line up or down a scale step
  or an octave, slide it earlier or later, reverse it, double its length,
  humanise its loudness, clear it. One click each, all undoable.
- **MIDI keyboard**: plug one in and it plays the selected instrument, with
  velocity and sustain pedal. While a block is being edited each key fills the
  next step; with **Rec** armed and the song playing, chords are written with
  their length and loudness. **⚙** (`ctrl-a`) picks the sound card, the buffer
  size and the keyboard; `doinu devices` lists them.
- **Pads**: a tab with sixteen pads, one per instrument, played with
  the mouse or `1234 QWER ASDF ZXCV`. Arm **Rec**, press play, and what you
  drum is written into the playing section, snapped to the grid.
- **Visuals** (`v`): the whole window becomes a dark, slow-moving picture
  driven by the music — smoke, a vortex, embers, a turning seal, ink in
  water. Each frame is the last one bent and dimmed, the way the old
  media-player visualisers worked. Click for the next one.
- **Export** (`ctrl-e`) writes the mix, stems and MIDI beside the song.
- **Everything can be clicked.** The keys along the bottom and on the help page
  are buttons, text boxes have OK and Cancel, knobs move from a menu of shapes,
  a problem in the song opens the place it is about, and the visuals show their
  controls when the pointer moves.
- `space` plays, `tab` changes tab, `ctrl-s` saves, `ctrl-z` undoes, `?`
  lists the rest. A four-step welcome opens on start (`w` shows it again).

Saving rewrites the file in a normal form: columns are re-aligned and
comments that trail a line of music are dropped (comments on their own line
above a block are kept).

## How it differs from an M8

It keeps the tracker's grid and keyboard speed, and takes its arrangement
from a session view instead: an instrument is a mixer channel, a pattern
holds lanes for several instruments, and a song is a list of named sections.
There are no chains, no tables and no sampler — every sound is synthesized
(subtractive with wavetables and unison, four-operator FM, plucked string,
drum synthesis), which is why the library needs no sample files. A fifth
engine plays your own.

## Not there yet

- Splitting an existing recording into stems, time-stretching a sample
  without changing its pitch.
- MIDI pitch bend and knobs; MIDI clock and Ableton Link.
- Audio files other than WAV.
- First and second endings; tempo that glides from one value to another.

The DSP primitives, the reverb and the chord tables began in
[durundi](https://github.com/enekos/durundi).

## Building and contributing

Rust 1.85 or newer; on Linux also `libasound2-dev`. Before a pull request run
what CI runs:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --release --workspace
```

New sounds and plugin parameters go at the end of their lists: DAW projects
remember them by position and id.

## Licence

MIT, see [LICENSE](LICENSE). The sample packs `doinu packs` downloads are not
part of this repository and carry their own licences (CC0 or Unlicense).
