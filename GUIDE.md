# Writing music with doinu

doinu plays a song written as a text file. You write the file, doinu checks
it, renders it and tells you in numbers what it sounds like. You never need
to hear it.

## The loop

```sh
doinu new lofi -o song.doinu     # optional: start from a style (doinu styles)
doinu check song.doinu           # every mistake, with its line and the fix
doinu review song.doinu          # a teacher's and a producer's notes on the music
doinu analyze song.doinu         # render it and read the mix back as numbers
doinu render song.doinu -o song.wav      # --lufs -14 masters to a loudness
doinu export song.doinu            # mix, stems, DAWproject session, MIDI and a sheet
```

Run `check` after every edit, `review` when the notes are in place and
`analyze` when the mix matters. Fix
what they report; both name the line or the instrument and say what to write
instead. If a person has the tracker open (`doinu song.doinu`) or runs
`doinu play song.doinu --watch`, they hear each save a moment later.

## A complete song

```
title Night Bus
bpm 92
key D minor
swing 0.56

inst kick  kick.808
inst snare snare.tight
inst hat   hat.closed
inst bass  bass.sub
inst keys  keys.rhodes
inst lead  lead.soft delay=0.3

prog verse   Dm9 | Bbmaj7 | Fmaj7 | C6
prog chorus  i | VI | III | VII

pattern beat
  kick   x... ..x. x... ....
  snare  .... x... .... x...
  hat    x.x. x.x. x.x. x.xx

pattern bassline
  bass   @1 . . @1  . . @5 .  @1 . . .  . @3 . .

pattern chords
  keys   @ _ _ .  . . @ _  _ _ . .  . . . .

pattern tune
  lead   5 . 3 .  1 . . 3  _ . . .  . . . .  |  5 . 6 .  5 . . 3  _ _ . .  . . . .

song
  intro:  chords prog=verse
  verse:  beat bassline chords prog=verse x2
  chorus: beat bassline chords tune prog=chorus x2
  outro:  chords prog=verse
```

That is the whole format: settings, instruments, progressions, patterns, and
a `song` block that arranges them.

## Settings

| line | meaning |
|---|---|
| `title Night Bus` | name of the song |
| `bpm 92` | tempo, 20–400 |
| `key D minor` | root and scale. Scales: major, minor, dorian, phrygian, lydian, mixolydian, locrian, harmonic-minor, melodic-minor, pentatonic, minor-pentatonic, blues, whole-tone, hirajoshi, phrygian-dominant, chromatic |
| `swing 0.58` | where the off-beat sixteenth lands: 0.5 straight, 0.66 full shuffle |
| `time 3/4` | beats per bar (N/4), default 4/4 |
| `reverb size=0.6 decay=0.6 damp=0.4` | the shared reverb, each 0–1 |
| `delay time=3/16 feedback=0.4` | the shared delay; time is a note value (1/8, 3/16, 1/4) |
| `master gain=-2` | output level in dB |

## Instruments

`inst NAME SOUND [knob=value …]` — `NAME` is yours, `SOUND` comes from the
library. `doinu sounds` lists all of them; `doinu sounds bass` filters;
`doinu sounds bass.acid` shows one sound's knobs with their ranges.

Sounds are named `family.variant`: `kick.*`, `snare.*`, `clap.*`, `hat.*`,
`tom.*`, `bass.*`, `lead.*`, `pad.*`, `keys.*`, `pluck.*`, `guitar.*`, `bell.*`, `fx.*`,
plus `rim`, `snap`, `shaker`, `tamb`, `ride`, `crash`, `cowbell`, `clave`.

Every sound is loudness-matched and has a sensible place in the mix already
(drums forward, pads back, bass ducking under the kick). Start with no knobs
and add them only when `analyze` or your intent calls for it.

Mixer knobs, on every instrument:

| knob | range | meaning |
|---|---|---|
| `level` | −40…12 | dB relative to the sound's normal mix level |
| `pan` | −1…1 | left … right |
| `reverb`, `delay` | 0…1 | sends to the shared effects |
| `duck` | 0…1 | how far each kick pushes it down (sidechain). `duckby=clap` makes another instrument do the pushing; `duckrel` is the milliseconds it takes to come back (110) |
| `oct` | −1…8 | register for degree `1` and `@`. Keys from C to F# put the tonic in that octave; G to B put it just below, so every key sits in the same range |
| `tune` | −48…48 | semitones added to every note |
| `gate` | 0.05…4 | note length as a fraction of the written length; 0.5 is staccato |
| `locut`, `hicut` | Hz | highpass / lowpass; 0 is off |
| `eqlow`, `eqhigh` | −18…18 | dB below 110 Hz / above 7 kHz |
| `eqmid`, `eqfreq`, `eqq` | −18…18, Hz, 0.3…8 | dB around a frequency, and how narrow: cut mud with `eqmid=-4 eqfreq=300`, add bite with `eqmid=3 eqfreq=3000` |
| `comp` | −60…0 | compressor threshold in dB; 0 is off. Sounds peak around −5, so −15 to −25 is where it starts to work |
| `ratio`, `compatt`, `comprel`, `makeup` | 1…20, ms, ms, dB | how hard it holds (4), how soon it grabs (10), how soon it lets go (120), gain added back (0). A slow `compatt` of 30 keeps a drum's hit |
| `amp` | 0…1 | guitar amplifier and speaker on the whole channel, so chords growl together: 0.1 clean, 0.4 crunch, 0.9 fuzz. The `guitar.*` sounds and `bass.pick` come with it on; it works on synths and drums too |
| `chorus`, `crush` | 0…1 | stereo thickening / lo-fi grit |
| `human` | 0…1 | random timing and velocity; 0 is a machine |
| `swing` | 0.5…0.75 | this instrument's own swing, when it should differ from the song's (swung hats over straight kicks); 0 follows the song |
| `mono` | 0 or 1 | one note at a time |

Sound knobs depend on the sound; most have `cutoff` (brightness), `decay`,
`drive`. Synths add `res`, `env`, `attack`, `sustain`, `release`, `detune`,
`glide`, `vibrato`.

### Samples

A WAV file is a sound too. Put it beside the song or in a `samples` folder
next to it, then name it — file names without spaces:

```
inst clap  sample:clap.wav                    # a one-shot: write `x`
inst brk   sample:break.wav bars=2            # a loop, stretched to 2 bars of this song
inst chop  sample:break.wav bars=2 slices=8   # the same loop cut in 8: write 1 to 8
inst vox   tuned:ooh.wav root=60              # played as notes; root is the note it sounds at
```

`sample:` plays the recording as it is, like a drum. `hits=1` cuts it where
its drum hits are, `slices=N` into equal parts; either way the
numbers in its lane then pick a slice instead of a note: `1 . 3 . 2 2 4 .` replays
the loop in a new order. `bars=N` speeds the recording up or down so that it
lasts N bars at the song's tempo. `tuned:` makes an instrument of it that
follows degrees and chords like any other. Knobs: `start`, `end` (fractions
of the file), `pitch` (semitones), `reverse`, `loop`, `attack`, `release`.
`doinu sample FILE.wav` reads a file and suggests the lines to write.

Packs fetched with `doinu packs get` live in `~/.doinu/samples` and are
named by path from there: `sample:uzu/bd/10_bd_switchangel.wav`. A file named
after a note (`…_C4.wav`, `…_as2.wav`) is one note of a real instrument:
`tuned:` reads the pitch from the name, so no `root=` is needed. Reach for
recordings when the request asks for a real instrument, a break or a named
pack; the built-in sounds are already mixed to sit together and are the
safer default.

## Patterns

```
pattern NAME
  INSTRUMENT  steps…
  INSTRUMENT  steps…
```

One indented line per instrument. **A bar is split evenly among its steps**:
4 steps are quarter notes, 8 are eighths, 16 are sixteenths, 3 or 6 or 12 are
triplets. `|` starts the next bar. Spaces are free — group steps in fours so
they are easy to count.

```
  kick  x x x x                      # four quarter notes
  kick  x... x... x... x...          # the same, as sixteenths
  hat   x x x  x x x  x x x  x x x   # triplets
  lead  1 . 3 . | 5 _ _ _            # two bars
```

Lanes in one pattern may have different step counts and different numbers of
bars; a shorter lane loops. Writing the same instrument on a second line
continues its lane, so long parts can go a few bars per line. A bar holding
only `%` repeats the bar before it.

### Steps

| step | meaning |
|---|---|
| `.` | rest — the note before it stops |
| `_` | hold — the note before it keeps sounding |
| `x` `X` `o` | hit: normal, accented, ghost. For drums. On a pitched instrument, the chord root |
| `1` … `7` | scale degree in the song's key. `b3` `#4` alter it. `1'` is an octave up, `1,` an octave down |
| `@1` `@2` `@3` `@4` | tones of the current chord, counted upward: root, third, fifth, seventh. **The fifth is `@3`, not `@5`.** On a three-note chord `@4` is the root an octave up. `@1'`, `@1,` for octaves |
| `@` | the whole current chord, voiced for you |
| `@Dm7` | a named chord |
| `C4` `F#3` `Bb2` | an exact note (upper-case letter, then octave) |
| `[1 3 5]` | several notes at once |

Runs of `x`, `X`, `o`, `.`, `_` may be written without spaces: `x..x` is four
steps. A hit in a run keeps the modifiers written straight after it:
`x.x?30` is hit, rest, hit-with-30%-chance. Modifiers stack: `x*4:70` is
four quick strikes at velocity 70. Notes and degrees always need
spaces between them.

Modifiers go after a step: `!` accent · `:90` velocity 1–127 · `?` plays half
the time, `?30` thirty percent · `*3` strikes three times within the step
(rolls, ratchets) · `~` slides into the note (mono sounds) · `>20` plays the
step late by 20% of a step and `<10` early by 10% (1–49), for a snare that
drags or a hat that pushes.

`*N` divides the step it is written on, so its speed depends on how many
steps the bar has: in a 16-step bar `x*2` is two 32nds, in an 8-step bar
`x*3` is a sixteenth-note triplet. `?` chance is seeded: the same file always
renders the same way.

One instrument can have lanes in several patterns of the same section; they
all sound. Two lines for one instrument inside one pattern are one lane
continued, not two voices — for a second voice use `[1 3]` stacks or a
second `inst`.

Lane options go at the end of the line: `oct=3` `gate=0.5` `vel=80`
`transpose=12`, and the four below.

### Writing less, saying more

| write | get |
|---|---|
| `x(3,8)` | three hits spread evenly over eight steps: `x..x..x.`. `x(5,16,2)` rotates by two steps. Any step can lead: `o(7,16)`, `@1(3,8)`. The classic off-centre rhythms without counting dots |
| `x/4` | a step that sounds only on the last of every four passes of its lane: a fill, a turnaround or an extra note that comes round. `/2` to `/16` |
| `pattern b from a` | `b` starts as a copy of `a`; each line you write replaces that instrument's lane. Variations cost one line, so write them: a second verse with a new melody, a drop with busier hats |
| `arp=up` | on a lane, every `x` or `@` plays one note of the current chord, walking it: `up`, `down`, `updown`, `random`, `converge` (outside in). `octaves=2` carries the walk up a second octave. `keys x x x x x x x x arp=updown` follows any progression |
| `strum=0.5` | chords on this lane are spread from the bottom note up, over that fraction of the step: a guitar, a harp, a rolled piano chord |
| `vel=60>110` | the lane swells from 60 to 110 across its own bars, then starts again. `vel=110>60` falls away. Steps with their own `:N` or `!` keep it |

A line where every note is equally loud sounds like a machine. Give each
melody a shape: a lane swell, `!` on the note the phrase aims at, `:60` on
the notes that only pass by.

### Stay in key without trying

Prefer degrees (`1`–`7`) and chord tones (`@1`–`@4`) over note names. Degrees
are always in the key. Chord tones always fit the chord under them. A bass
line of `@1` and `@3`, pads playing `@`, and a melody in degrees cannot clash
— and the whole song transposes by changing the `key` line.

## Progressions

`prog NAME chords | chords | …` — one bar between each `|`; two chords in a
bar share it evenly.

Chords are symbols (`Dm7`, `Bbmaj7`, `F/A`, `G7sus4`, `C6`, `Em7b5`, `Aadd9`)
or roman numerals in the key (`i`, `IV`, `V7`, `ii7`, `viio`). Upper case is
major, lower case minor — the case decides, whatever the key: `ii7` is a
minor seventh, `I7` a dominant seventh.

A plain numeral is a degree of the song's own scale, so `VI` in D minor is
B♭ and `VII` is C. A numeral written with `b` or `#` is measured from the
major scale, as on a chord chart: `bVII` is C in D major *and* D minor.
Endings are the chord types: `7 maj7 m7 6 9 sus2 sus4 dim add9 …`.

`doinu analyze` prints every progression spelled out in notes, and the range
each instrument actually plays, so you can check what you wrote.

A section plays over a progression with `prog=NAME`. Without one, `@` is the
key's tonic chord.

## The arrangement

```
song
  SECTION: pattern pattern … [prog=NAME] [xN] [-instrument] [start=PATTERN] [end=PATTERN] [bpm=N] [inst.knob=FROM>TO]
```

Each line is a section that plays its patterns together, looping the shorter
ones. One pass lasts as long as its longest pattern — or one full turn of its
progression, when that is longer, so a one-bar beat under a four-bar `prog`
makes a four-bar section. `x4` repeats the pass four times.

`start=PATTERN` plays a pattern once from the section's first bar, and
`end=PATTERN` plays one once so that it finishes with the section's last
bar — the last bar of the last repeat, when there is an `xN`. Use them for everything that should happen once and not loop — a crash
on the downbeat, a riser or a drum fill into the next section:

```
pattern hit
  crash  X... .... .... ....
pattern lift
  riser  1 _ _ _
  snare  x.x. x.x. x*2 x*2 x*2 x*2  x*4 x*4 x*4 x*4

song
  build:  beat bass       prog=main x2 end=lift
  drop:   beat bass lead  prog=main x4 start=hit
```

`-hat` silences an instrument for that section, which is the cheapest way to build an arc:
introduce parts one at a time, drop the drums for a breakdown, bring
everything back.

`INSTRUMENT.KNOB=FROM>TO` moves a knob across the section — across all its
repeats, so `x4` makes one long sweep. One number holds the knob there for the
section. Mixer knobs: `level`, `hicut`, `locut`, `reverb`, `delay`, `pan`,
`duck`, `amp`, `crush`, `chorus`, `eqlow`, `eqmid`, `eqfreq`, `eqhigh`, `comp`. The sound's own knobs move too — `cutoff`, `res`,
`drive`, `decay`, `wobble` and whatever else `doinu sounds NAME` lists — which
is how an acid line opens or a pad blooms. This is how a track breathes:

```
song
  intro:  chords         prog=main x2 pad.hicut=400            # muffled
  build:  chords bass    prog=main x4 bass.cutoff=0.2>0.7:slow bass.level=-18>0 end=lift
  drop:   beat chords bass lead prog=main x4 bass.cutoff=0.4>0.8>0.4:smooth
  out:    chords         prog=main x2 pad.level=0>-30 pad.reverb=0.3>0.9
```

More values are points spread evenly over the section. A curve at the end says
how the knob gets from one to the next: `:line` (the default), `:slow` starts
gently, `:fast` leaves at once, `:smooth` eases both ends, `:step` jumps from
value to value.

`bpm=N` gives one section its own tempo — a slow intro, a half-time break, a
faster last chorus. Sections without it follow the song's `bpm`.

With no `song` block, all patterns loop together — handy while sketching.

## Making it sound good

- **Roles.** One kick, one snare or clap, hats; one bass; one or two chord
  instruments (pad, keys); one lead. More than seven or eight parts at once
  turns to mud.
- **Register.** Bass in octave 1–2, chords around octave 3–4, lead in 4–5.
  The sounds default to the right octave; `check` warns when a part strays.
- **Rhythm.** Kick on 1 and 3 or on every beat; snare on 2 and 4 (steps 5 and
  13 of sixteen); hats on the eighths or sixteenths. Leave gaps — rests are
  what make a bass line groove.
- **Movement.** Use `o` ghost notes, `X` accents and `?` chance on hats and
  percussion so loops do not repeat exactly.
- **Arc.** Intro (few parts) → verse → chorus or drop (everything) →
  breakdown (drums out) → chorus → outro. Eight sections is a full track.
  `analyze` prints each section's loudness; the chorus should be the loudest.
- **Transitions.** `crash` on the first beat of a section (`start=`),
  `fx.riser` held through the bar before a drop and a snare roll
  (`x*2 x*2 x*4 x*4`) into it (`end=`). Sounds whose engine is `drum` take
  `x`; the others (`fx.riser`, `fx.wind`, `fx.vinyl`) take a held note —
  `doinu sounds NAME` says which.
- **Space.** Pads and leads take reverb, bass and kick take none. `delay` on
  a sparse lead fills the gaps for free.

## Reading `review`

`doinu review FILE` is a second pair of ears. After `check` is clean, run it
and act on what it says; it reads the notes, not only the syntax:

- a tune whose strong beats (1 and 3) miss the chord under them
- leaps of a fifth or more that are not followed by a step back
- a tune that only jumps, never reaches a high point, or wanders over more
  than two octaves
- pads and keys sitting in the bass register
- a snare or hat that plays one identical bar all song long
- every note of a part equally loud
- a last section that stops away from the home chord
- drums that never drop out, a first section that is already full, a song
  where nothing moves over time, a melody that never varies

## Reading `analyze`

```
spectrum (share of energy)        sub bass  mid high  air
  MASTER                 ▄▅▅▁▁    28%  32%  34%   3%   3%
instruments            peak dB  RMS dB  of mix  spectrum
  kick         kick     -12.0   -19.4     56%  …
```

- **spectrum**: sub (<60 Hz), bass (60–250), mid (250–2k), high (2–6k), air
  (>6k). A full mix has roughly half its energy below 250 Hz and a few
  percent above 2 kHz.
- **of mix**: each instrument's share of the energy over the whole song,
  measured before the master chain. Kick and bass lead; nothing else should
  pass about 40%. A lead or chord part under about 5% is probably buried:
  give it `level=3`.
- **sections**: loudness over the arrangement.
- **mix notes**: what to change, in words. `no mix problems found` means the
  balance is sound; it does not mean the song is interesting.

## Mistakes `check` catches

Unknown sound or knob (with the nearest real ones), an instrument or pattern
that does not exist, a bar with an odd number of steps (usually a miscount),
notes outside the key or outside an instrument's range, chords on a
one-note-at-a-time sound, notes written for a drum, unused instruments and
patterns, a progression whose length does not divide its section, `@5` where
the fifth (`@3`) was probably meant.
