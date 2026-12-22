//! Full-screen visuals driven by the music, in the manner of the old
//! media-player visualisers: each frame is the last one bent, dimmed and
//! drawn over, so light leaves trails that curl like smoke. Every half of a
//! character cell is a pixel.

use crate::sounds::{self, Role};
use std::f32::consts::TAU;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::App;
use super::draw::track_color;

type Rgb = (f32, f32, f32);

pub(super) const SCENES: [&str; 12] = [
    "smoke",
    "vortex",
    "embers",
    "sigil",
    "abyss",
    "tunnel",
    "bars",
    "storm",
    "mirror",
    "mycelium",
    "warp",
    "lissajous",
];

/// A thread that grows across the picture, turning as it goes.
struct Walker {
    x: f32,
    y: f32,
    heading: f32,
    life: f32,
    colour: Rgb,
}

struct Spark {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    life: f32,
    colour: Rgb,
}

/// The picture so far. It outlives a frame, which is the whole trick.
#[derive(Default)]
pub(crate) struct State {
    w: usize,
    h: usize,
    now: Vec<Rgb>,
    next: Vec<Rgb>,
    sparks: Vec<Spark>,
    walkers: Vec<Walker>,
    /// Each instrument's level last frame, to notice it being struck.
    before: Vec<f32>,
    /// How recently each instrument was struck: 1 falling to 0.
    struck: Vec<f32>,
    kick: f32,
    snare: f32,
    hat: f32,
    /// Move on to another scene by itself every so often.
    pub(super) auto: bool,
    auto_at: u64,
    shown: usize,
    frame: u64,
    scene: usize,
    seed: u32,
    last_beat: f32,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "viz::State({}×{}, frame {})", self.w, self.h, self.frame)
    }
}

impl State {
    /// Stay on one scene, or wander between them.
    pub(super) fn pin(&mut self, scene: usize, auto: bool) {
        self.shown = scene;
        self.auto = auto;
        self.auto_at = self.frame;
    }

    pub(super) fn shown(&self) -> usize {
        self.shown
    }

    fn random(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / 16_777_216.0
    }

    fn fit(&mut self, w: usize, h: usize, scene: usize) {
        if self.w != w || self.h != h || self.scene != scene {
            // A new scene starts from the old picture, which melts into it.
            let keep = self.w == w && self.h == h;
            self.w = w;
            self.h = h;
            self.scene = scene;
            if !keep {
                self.now = vec![(0.0, 0.0, 0.0); w * h];
                self.next = vec![(0.0, 0.0, 0.0); w * h];
                self.sparks.clear();
                self.walkers.clear();
            }
        }
        if self.seed == 0 {
            self.seed = 0x9E37_79B9;
        }
    }

    /// The old picture at a point between pixels; black beyond the edge.
    fn sample(&self, x: f32, y: f32) -> Rgb {
        if x < 0.0 || y < 0.0 || x > (self.w - 1) as f32 || y > (self.h - 1) as f32 {
            return (0.0, 0.0, 0.0);
        }
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |x: usize, y: usize| self.now[y * self.w + x];
        let top = lerp(at(x0, y0), at(x1, y0), fx);
        let bottom = lerp(at(x0, y1), at(x1, y1), fx);
        lerp(top, bottom, fy)
    }

    /// Add a soft dot of light. `u`, `v` are measured from the centre in
    /// picture heights.
    fn glow(&mut self, u: f32, v: f32, colour: Rgb, radius: f32) {
        let h = self.h as f32;
        let (cx, cy) = (u * h + self.w as f32 / 2.0, v * h + h / 2.0);
        let r = radius.max(0.6);
        let reach = (r * 2.0).ceil() as i32;
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let (x, y) = (cx as i32 + dx, cy as i32 + dy);
                if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
                    continue;
                }
                let d2 = (x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2);
                let k = (-d2 / (r * r)).exp();
                let cell = &mut self.now[y as usize * self.w + x as usize];
                *cell = add(*cell, scale(colour, k));
            }
        }
    }
}

/// What the scenes react to, gathered once a frame.
struct Sound {
    t: f32,
    /// Overall loudness, 0..1, already smoothed by the meters.
    energy: f32,
    /// 1 on the beat, falling to 0 before the next.
    beat: f32,
    /// True on the frame a new beat begins.
    hit: bool,
    /// How recently a kick, a snare or clap, and a hat landed: 1 falling to 0.
    kick: f32,
    snare: f32,
    hat: f32,
    /// How recently each instrument was struck.
    struck: Vec<f32>,
    /// Level and colour of each instrument.
    tracks: Vec<(f32, Rgb)>,
    scope: [f32; crate::engine::SCOPE_LEN],
}

impl Sound {
    fn wave(&self, at: f32) -> f32 {
        let n = self.scope.len() as f32;
        let x = at.rem_euclid(1.0) * (n - 1.0);
        let i = x as usize;
        let f = x - i as f32;
        self.scope[i] * (1.0 - f) + self.scope[(i + 1).min(self.scope.len() - 1)] * f
    }

    /// The colours of whatever is playing, weighted by how loud each is.
    fn tint(&self) -> Rgb {
        let mut c = (0.0, 0.0, 0.0);
        let mut total = 0.0;
        for (level, colour) in &self.tracks {
            c = add(c, scale(*colour, *level));
            total += level;
        }
        if total < 0.05 {
            (0.4, 0.3, 0.9)
        } else {
            scale(c, 1.0 / total)
        }
    }
}

fn add(a: Rgb, b: Rgb) -> Rgb {
    (a.0 + b.0, a.1 + b.1, a.2 + b.2)
}

fn scale(a: Rgb, k: f32) -> Rgb {
    (a.0 * k, a.1 * k, a.2 * k)
}

fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    add(scale(a, 1.0 - t), scale(b, t))
}

fn smooth(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A colour wheel with no hard edges: three cosines a third of a turn apart.
fn wheel(h: f32) -> Rgb {
    let c = |shift: f32| 0.5 + 0.5 * (TAU * (h + shift)).cos();
    (c(0.0), c(0.33), c(0.67))
}

/// How a scene bends and dims the last frame.
struct Bend {
    /// Where the light at (u, v) comes from.
    from: fn(&Sound, f32, f32) -> (f32, f32),
    /// What is left of red, green and blue after one frame. Unequal values
    /// make a trail change colour as it ages.
    keep: Rgb,
}

fn rotate(u: f32, v: f32, angle: f32) -> (f32, f32) {
    let (s, c) = angle.sin_cos();
    (u * c - v * s, u * s + v * c)
}

const BENDS: [Bend; 12] = [
    // Smoke: everything drifts upward and wavers, cooling to deep blue.
    Bend {
        from: |s, u, v| {
            (
                u + 0.0045 * (v * 9.0 + s.t * 0.9).sin() + 0.002 * (v * 23.0 - s.t * 1.7).sin(),
                v + 0.007 + 0.004 * s.energy + 0.002 * (u * 11.0 + s.t * 0.6).sin(),
            )
        },
        keep: (0.925, 0.945, 0.972),
    },
    // Vortex: the picture turns and falls into its centre, reddening.
    Bend {
        from: |s, u, v| {
            let r = (u * u + v * v).sqrt();
            let (x, y) = rotate(u, v, 0.035 + 0.05 * s.energy * (1.0 - r).max(0.0));
            (x * (1.028 + 0.02 * s.beat), y * (1.028 + 0.02 * s.beat))
        },
        keep: (0.972, 0.93, 0.95),
    },
    // Embers: slow heat haze rising, dying to dull red.
    Bend {
        from: |s, u, v| (u + 0.003 * (v * 13.0 + s.t * 1.1).sin(), v + 0.004),
        keep: (0.955, 0.9, 0.86),
    },
    // Sigil: turning slowly and breathing outward, ageing to sea green.
    Bend {
        from: |s, u, v| {
            let (x, y) = rotate(u, v, -0.012);
            let k = 0.984 - 0.012 * s.beat;
            (x * k, y * k)
        },
        keep: (0.86, 0.925, 0.915),
    },
    // Abyss: ink in dark water, pushed around by slow currents.
    Bend {
        from: |s, u, v| {
            let push = 0.004 + 0.006 * s.energy;
            (
                u + push * ((v * 3.1 + s.t * 0.21).sin() + (v * 7.3 - s.t * 0.13).sin() * 0.5),
                v + push * ((u * 3.7 - s.t * 0.17).cos() + (u * 6.1 + s.t * 0.11).sin() * 0.5),
            )
        },
        keep: (0.972, 0.955, 0.985),
    },
    // Tunnel: everything rushes outward past the eye; a kick lunges forward.
    Bend {
        from: |s, u, v| {
            let (x, y) = rotate(u, v, 0.012 + 0.02 * (s.t * 0.2).sin());
            let k = 0.935 - 0.06 * s.kick - 0.02 * s.energy;
            (x * k, y * k)
        },
        keep: (0.992, 0.975, 0.998),
    },
    // Bars: light climbs away from the middle line and thins out.
    Bend {
        from: |s, u, v| {
            (
                u + 0.0015 * (v * 30.0 + s.t * 3.0).sin(),
                v * (0.955 - 0.03 * s.kick),
            )
        },
        keep: (0.9, 0.93, 0.96),
    },
    // Storm: a low wind; bolts burn out fast and leave a violet stain.
    Bend {
        from: |s, u, v| (u + 0.004 + 0.003 * (v * 12.0 + s.t).sin(), v - 0.002),
        keep: (0.86, 0.85, 0.93),
    },
    // Mirror: ink currents, seen through a kaleidoscope when shown.
    Bend {
        from: |s, u, v| {
            let push = 0.006 + 0.01 * s.energy;
            let (x, y) = rotate(u, v, 0.006);
            (
                x + push * (y * 4.3 + s.t * 0.3).sin(),
                y + push * (x * 3.9 - s.t * 0.23).cos(),
            )
        },
        keep: (0.965, 0.95, 0.975),
    },
    // Mycelium: nothing moves but the growing threads; old growth dims slowly.
    Bend {
        from: |s, u, v| (u * (0.9985 - 0.004 * s.kick), v * (0.9985 - 0.004 * s.kick)),
        keep: (0.975, 0.985, 0.97),
    },
    // Warp: streaks fly outward from a vanishing point.
    Bend {
        from: |s, u, v| {
            let k = 0.95 - 0.05 * s.energy - 0.05 * s.kick;
            (u * k, v * k)
        },
        keep: (0.985, 0.992, 0.999),
    },
    // Lissajous: the figure turns and swells, leaving ghosts of itself.
    Bend {
        from: |s, u, v| {
            let (x, y) = rotate(u, v, 0.03 + 0.03 * s.snare);
            (x * (0.985 - 0.03 * s.kick), y * (0.985 - 0.03 * s.kick))
        },
        keep: (0.95, 0.9, 0.965),
    },
];

/// Draw this frame's light over the bent picture.
fn inject(st: &mut State, s: &Sound, scene: usize) {
    let n = s.scope.len();
    let tint = s.tint();
    let aspect = st.w as f32 / st.h.max(1) as f32;
    match scene {
        0 => {
            // The waveform as a thread of light low in the frame.
            for i in 0..n {
                let f = i as f32 / (n - 1) as f32;
                let u = (f - 0.5) * aspect * 0.86;
                let v = 0.22 + s.scope[i] * (0.1 + 0.16 * s.energy);
                let hue = 0.5 + 0.12 * (f * 2.0 + s.t * 0.11).sin();
                let c = lerp(wheel(hue), tint, 0.4);
                st.glow(u, v, scale(c, 0.1 + 0.3 * s.energy), 1.0);
            }
            if s.hit {
                // A beat leaves a pale breath that the drift carries off.
                for k in 0..5 {
                    let u = (st.random() - 0.5) * aspect * 0.7;
                    st.glow(
                        u,
                        0.3,
                        scale(lerp(tint, (0.8, 0.85, 1.0), 0.5), 0.35),
                        2.5 + k as f32 * 0.4,
                    );
                }
            }
        }
        1 => {
            // The waveform bent into a ring at the rim of the whirlpool.
            for i in 0..n {
                let a = i as f32 / n as f32 * TAU;
                let r = 0.4 + s.scope[i] * (0.05 + 0.1 * s.energy);
                let c = lerp(wheel(0.9 + 0.1 * (a * 2.0 + s.t * 0.2).sin()), tint, 0.35);
                st.glow(
                    r * a.cos(),
                    r * a.sin(),
                    scale(c, 0.08 + 0.32 * s.energy + 0.2 * s.beat),
                    0.9,
                );
            }
        }
        2 => {
            // Each instrument throws sparks in proportion to how loud it is.
            let tracks = s.tracks.clone();
            for (i, (level, colour)) in tracks.iter().enumerate() {
                let want = level * level * 2.2 + if s.hit { level * 3.0 } else { 0.0 };
                let count = want as usize + usize::from(st.random() < want.fract());
                let home = ((i as f32 + 0.5) / tracks.len() as f32 - 0.5) * aspect * 0.8;
                for _ in 0..count.min(6) {
                    if st.sparks.len() >= 420 {
                        break;
                    }
                    let (a, b, c, d) = (st.random(), st.random(), st.random(), st.random());
                    st.sparks.push(Spark {
                        x: home + (a - 0.5) * 0.1,
                        y: 0.46,
                        vx: (b - 0.5) * 0.012,
                        vy: -(0.006 + 0.016 * c * (0.5 + level)),
                        life: 0.5 + 0.5 * d,
                        colour: lerp(*colour, (1.0, 0.55, 0.15), 0.45),
                    });
                }
            }
            let t = s.t;
            let mut sparks = std::mem::take(&mut st.sparks);
            for p in &mut sparks {
                // They wander as they rise, like sparks over a fire.
                p.vx += 0.0009 * (p.y * 21.0 + t * 2.0 + p.x * 9.0).sin();
                p.vy += 0.00012;
                p.x += p.vx;
                p.y += p.vy;
                p.life -= 0.012;
                st.glow(p.x, p.y, scale(p.colour, 0.5 * p.life.max(0.0)), 0.8);
            }
            sparks.retain(|p| p.life > 0.0 && p.y > -0.6);
            st.sparks = sparks;
        }
        3 => {
            // One short stroke of the waveform, repeated around a centre and
            // mirrored, so the trails weave a seal.
            const ARMS: usize = 7;
            for i in (0..n).step_by(2) {
                let f = i as f32 / n as f32;
                let r = 0.06 + f * 0.3;
                let bend = s.scope[i] * (0.25 + 0.5 * s.energy) + (s.t * 0.3 + f * 3.0).sin() * 0.2;
                let c = lerp(wheel(0.42 + f * 0.25 + s.t * 0.01), tint, 0.3);
                for arm in 0..ARMS {
                    let a = arm as f32 / ARMS as f32 * TAU + s.t * 0.05;
                    for side in [-1.0, 1.0] {
                        let (x, y) = rotate(r, 0.0, a + bend * side);
                        st.glow(x, y, scale(c, 0.02 + 0.07 * s.energy + 0.05 * s.beat), 0.7);
                    }
                }
            }
        }
        4 | 8 => {
            // Drops of each instrument's colour let fall into the water.
            let tracks = s.tracks.clone();
            for (i, (level, colour)) in tracks.iter().enumerate() {
                let k = i as f32;
                let u = 0.48 * aspect * 0.8 * (s.t * (0.11 + 0.017 * k) + k * 2.4).sin();
                let v = 0.36 * (s.t * (0.09 + 0.013 * k) + k * 1.3).cos();
                if *level > 0.04 {
                    st.glow(
                        u,
                        v,
                        scale(*colour, 0.05 + 0.3 * level * level),
                        1.0 + 2.2 * level,
                    );
                }
            }
            // Motes that catch the light now and then.
            for _ in 0..3 {
                let (a, b) = (st.random(), st.random());
                st.glow(
                    (a - 0.5) * aspect,
                    b - 0.5,
                    scale(lerp(tint, (0.7, 0.8, 1.0), 0.5), 0.05 + 0.2 * s.energy),
                    0.7,
                );
            }
            if s.hit {
                let v = s.wave(s.t * 0.1) * 0.2;
                st.glow(0.0, v, scale(tint, 0.25), 4.0);
            }
        }
        5 => {
            // A small ring at the vanishing point; the bend carries it past.
            for i in (0..n).step_by(2) {
                let a = i as f32 / n as f32 * TAU;
                let r = 0.035 + s.scope[i].abs() * 0.05 + 0.03 * s.kick;
                let c = lerp(wheel(s.t * 0.07 + a / TAU * 0.5), tint, 0.3);
                st.glow(
                    r * a.cos(),
                    r * a.sin(),
                    scale(c, 0.12 + 0.3 * s.energy + 0.5 * s.kick),
                    0.8,
                );
            }
            if s.hit {
                let c = scale(lerp(tint, (1.0, 1.0, 1.0), 0.4), 0.35);
                for k in 0..24 {
                    let a = k as f32 / 24.0 * TAU;
                    st.glow(0.07 * a.cos(), 0.07 * a.sin(), c, 1.0);
                }
            }
        }
        6 => {
            // One bar per instrument, mirrored about the middle line.
            let tracks = s.tracks.clone();
            let count = tracks.len().max(1) as f32;
            let pitch = aspect * 0.86 / count;
            for (i, (level, colour)) in tracks.iter().enumerate() {
                let u = (i as f32 + 0.5 - count / 2.0) * pitch;
                let hit = s.struck.get(i).copied().unwrap_or(0.0);
                let tall = 0.02 + 0.26 * level + 0.08 * hit;
                let c = scale(
                    lerp(*colour, (1.0, 1.0, 1.0), hit * 0.5),
                    0.1 + 0.25 * level + 0.3 * hit,
                );
                let rows = (tall * st.h as f32) as usize + 1;
                for k in 0..rows {
                    let v = k as f32 / st.h as f32;
                    for dx in [-0.3f32, 0.0, 0.3] {
                        st.glow(u + dx * pitch * 0.55, -v, c, 0.7);
                        st.glow(u + dx * pitch * 0.55, v, scale(c, 0.6), 0.7);
                    }
                }
            }
            // The waveform runs along the middle.
            for i in (0..n).step_by(2) {
                let f = i as f32 / (n - 1) as f32;
                st.glow(
                    (f - 0.5) * aspect * 0.86,
                    s.scope[i] * 0.05,
                    scale(tint, 0.12),
                    0.7,
                );
            }
        }
        7 => {
            // Clouds that glow from inside, rain, and a bolt on every hard hit.
            for _ in 0..(2.0 + 5.0 * s.hat + 3.0 * s.energy) as usize {
                let (a, b) = (st.random(), st.random());
                st.glow((a - 0.5) * aspect, b - 0.5, (0.12, 0.16, 0.28), 0.6);
                // Slow clouds, lit from inside in the colours of what plays.
                let c = lerp((0.1, 0.05, 0.22), tint, 0.5 * a);
                st.glow(
                    (b - 0.5) * aspect,
                    -0.3 + 0.25 * (a * 9.0 + s.t * 0.3).sin() * b,
                    scale(c, 0.1 + 0.15 * s.energy),
                    4.0,
                );
            }
            let (a, b) = (st.random(), st.random());
            st.glow(
                (a - 0.5) * aspect * 0.9,
                -0.42 + b * 0.08,
                scale(lerp(tint, (0.5, 0.4, 0.9), 0.6), 0.05 + 0.12 * s.energy),
                5.0,
            );
            if s.kick > 0.8 || s.snare > 0.78 {
                let mut x = (st.random() - 0.5) * aspect * 0.8;
                let mut y = -0.5;
                let mut fork: Option<(f32, f32)> = None;
                let c = scale(lerp((0.75, 0.8, 1.0), tint, 0.25), 0.9);
                while y < 0.5 {
                    x += (st.random() - 0.5) * 0.05;
                    y += 0.012;
                    st.glow(x, y, c, 0.8);
                    if fork.is_none() && st.random() < 0.03 {
                        fork = Some((x, y));
                    }
                }
                if let Some((mut fx, mut fy)) = fork {
                    let lean = if st.random() < 0.5 { -0.02 } else { 0.02 };
                    for _ in 0..30 {
                        fx += lean + (st.random() - 0.5) * 0.04;
                        fy += 0.01;
                        st.glow(fx, fy, scale(c, 0.6), 0.7);
                    }
                }
            }
        }
        9 => {
            // Threads that feel their way outward and fork when struck.
            let tracks = s.tracks.clone();
            if st.walkers.len() < 6 || (s.hit && st.walkers.len() < 70) {
                let a = st.random() * TAU;
                let pick = (st.random() * tracks.len().max(1) as f32) as usize;
                let colour = tracks.get(pick).map_or(tint, |t| t.1);
                st.walkers.push(Walker {
                    x: 0.0,
                    y: 0.0,
                    heading: a,
                    life: 1.0,
                    colour,
                });
            }
            let mut walkers = std::mem::take(&mut st.walkers);
            let mut born = Vec::new();
            let fork = s.kick > 0.8 || s.snare > 0.78;
            for w in &mut walkers {
                let turn = (w.x * 7.0 + s.t * 0.4).sin() + (w.y * 9.0 - s.t * 0.3).cos();
                w.heading += turn * 0.09 + s.wave(w.x + w.y) * 0.5 * s.energy;
                let pace = 0.0035 + 0.006 * s.energy;
                w.x += w.heading.cos() * pace;
                w.y += w.heading.sin() * pace;
                w.life -= 0.004;
                st.glow(
                    w.x,
                    w.y,
                    scale(
                        lerp(w.colour, (0.8, 1.0, 0.85), 0.25),
                        0.2 + 0.35 * s.energy,
                    ),
                    0.7,
                );
                if fork && born.len() < 10 && w.life > 0.3 {
                    born.push(Walker {
                        heading: w.heading + 0.9,
                        life: w.life * 0.8,
                        colour: w.colour,
                        ..*w
                    });
                    w.heading -= 0.5;
                }
            }
            walkers.retain(|w| w.life > 0.0 && w.x.abs() < aspect * 0.5 && w.y.abs() < 0.52);
            if walkers.len() < 90 {
                walkers.extend(born);
            }
            st.walkers = walkers;
        }
        10 => {
            // Stars leave the centre; the louder it is, the more there are.
            let want = 2 + (8.0 * s.energy + 10.0 * s.kick) as usize;
            for _ in 0..want {
                let (a, b) = (st.random() * TAU, st.random());
                let c = lerp(lerp(tint, (0.8, 0.9, 1.0), 0.5), wheel(b), 0.25);
                let d = 0.02 + 0.3 * b * b;
                st.glow(
                    d * a.cos(),
                    d * a.sin(),
                    scale(c, 0.5 + 0.9 * s.energy),
                    0.6,
                );
            }
        }
        _ => {
            // The sound against a delayed copy of itself: a knot that
            // tightens and loosens with the harmony.
            let size = 0.16 + 0.3 * s.energy;
            for i in 0..n {
                let x = s.scope[i] * size;
                let y = s.scope[(i + n / 5) % n] * size;
                let c = lerp(
                    wheel(0.75 + i as f32 / n as f32 * 0.3 + s.t * 0.03),
                    tint,
                    0.3,
                );
                st.glow(x * 1.4, y, scale(c, 0.07 + 0.2 * s.energy), 0.7);
            }
        }
    }
}

fn to_color(c: Rgb) -> Color {
    // Push colours away from grey, then roll the brightest off softly so a
    // filament glows white-hot at its core instead of clipping flat.
    let grey = (c.0 + c.1 + c.2) / 3.0;
    let vivid = |x: f32| (grey + (x - grey) * 1.35).max(0.0);
    let tone = |x: f32| ((1.0 - (-vivid(x) * 1.5).exp()) * 255.0) as u8;
    Color::Rgb(tone(c.0), tone(c.1), tone(c.2))
}

/// Advance the picture by one frame.
fn step(st: &mut State, s: &Sound, scene: usize) {
    let bend = &BENDS[scene % BENDS.len()];
    let (w, h) = (st.w, st.h);
    let hf = h as f32;
    let punch = 1.0 - 0.035 * s.kick;
    let jitter = 0.004 * s.hat + 0.008 * s.kick;
    let shake = ((st.random() - 0.5) * jitter, (st.random() - 0.5) * jitter);
    // A bend that magnifies spreads the same light over more pixels, so
    // measure how much it zooms and dim the picture to match.
    let (a, b) = ((bend.from)(s, 0.0, 0.0), (bend.from)(s, 0.2 * punch, 0.0));
    let zoom = ((b.0 - a.0).hypot(b.1 - a.1) / 0.2).clamp(0.5, 1.0);
    let dim = zoom * zoom;
    let mut next = std::mem::take(&mut st.next);
    next.resize(w * h, (0.0, 0.0, 0.0));
    for y in 0..h {
        for x in 0..w {
            let u = (x as f32 + 0.5 - w as f32 / 2.0) / hf;
            let v = (y as f32 + 0.5 - hf / 2.0) / hf;
            // A kick shoves the whole picture; a hat makes it shiver.
            let (su, sv) = (bend.from)(s, u * punch + shake.0, v * punch + shake.1);
            let c = st.sample(su * hf + w as f32 / 2.0 - 0.5, sv * hf + hf / 2.0 - 0.5);
            next[y * w + x] = scale(
                (c.0 * bend.keep.0, c.1 * bend.keep.1, c.2 * bend.keep.2),
                dim,
            );
        }
    }
    st.next = std::mem::replace(&mut st.now, next);
    inject(st, s, scene % BENDS.len());
    st.frame += 1;
}

pub(super) fn draw(app: &App, buf: &mut Buffer, area: Rect, since: f32) {
    let level = |gain: f32| (gain * 2.6).min(1.0).sqrt();
    let tracks: Vec<(f32, Rgb)> = app
        .meters
        .iter()
        .take(app.song.insts.len())
        .enumerate()
        .map(|(i, m)| {
            let c = track_color(i);
            (
                level(*m),
                (
                    f32::from(c.0) / 255.0,
                    f32::from(c.1) / 255.0,
                    f32::from(c.2) / 255.0,
                ),
            )
        })
        .collect();
    let loud = level(app.master.0.max(app.master.1));
    let mut st = app.viz_state.borrow_mut();
    let st = &mut *st;
    let hit = app.playing && app.play_beat.floor() != st.last_beat;
    // Left alone, the picture moves on at a beat every twenty seconds or so.
    let waited = st.frame.saturating_sub(st.auto_at);
    if st.auto && ((hit && waited > 600) || waited > 1100) {
        let jump = 1 + (st.random() * (SCENES.len() - 1) as f32) as usize;
        st.shown = (st.shown + jump) % SCENES.len();
        st.auto_at = st.frame;
    }
    let scene = st.shown % SCENES.len();
    st.fit(usize::from(area.width), usize::from(area.height) * 2, scene);
    // An instrument is struck when its level jumps.
    st.before.resize(tracks.len(), 0.0);
    st.struck.resize(tracks.len(), 0.0);
    let (mut kick, mut snare, mut hat) = (0.0f32, 0.0f32, 0.0f32);
    let mut drums = false;
    for (i, (level, _)) in tracks.iter().enumerate() {
        st.struck[i] = if *level > st.before[i] + 0.1 {
            1.0
        } else {
            st.struck[i] * 0.8
        };
        st.before[i] = *level;
        let role = app
            .song
            .insts
            .get(i)
            .and_then(|inst| sounds::find(&inst.sound))
            .map(|f| f.role);
        match role {
            Some(Role::Kick) => {
                drums = true;
                kick = kick.max(st.struck[i]);
            }
            Some(Role::Snare) => snare = snare.max(st.struck[i]),
            Some(Role::Hat | Role::Perc) => hat = hat.max(st.struck[i]),
            _ => {}
        }
    }
    let beat = if app.playing {
        (1.0 - app.play_beat.fract()).powi(3)
    } else {
        0.0
    };
    if !drums {
        // No kick to follow: the beat itself pushes, and loud jumps do too.
        let any = st.struck.iter().copied().fold(0.0, f32::max);
        kick = (beat * 0.7).max(any * 0.6 * loud);
    }
    // Ease in, so a hit swells over a frame and does not flicker.
    st.kick = st.kick.max(kick) * 0.86;
    st.snare = st.snare.max(snare) * 0.82;
    st.hat = st.hat.max(hat) * 0.7;
    let s = Sound {
        kick: st.kick,
        snare: st.snare,
        hat: st.hat,
        struck: st.struck.clone(),
        // A frame is about a thirtieth of a second.
        t: st.frame as f32 / 30.0,
        // Something always stirs, even in silence.
        energy: 0.1 + 0.9 * loud,
        beat,
        hit,
        tracks,
        scope: app.scope,
    };
    st.last_beat = app.play_beat.floor();
    step(st, &s, scene);

    let (w, h) = (st.w as f32, st.h as f32);
    // The picture opens like an iris, and its corners stay in shadow.
    let iris = (since / 0.8).min(1.0);
    let reach = iris * iris * 1.8;
    let flash = 1.0 + 0.45 * s.kick;
    let split = s.snare * 3.0 + s.kick * 1.2;
    let turn = s.t * 0.05;
    for y in 0..area.height {
        for x in 0..area.width {
            let pixel = |row: usize| {
                let u = (f32::from(x) + 0.5 - w / 2.0) / h;
                let v = (row as f32 + 0.5 - h / 2.0) / h;
                let r = (u * u * 0.55 + v * v).sqrt();
                let shade =
                    smooth(reach, reach - 0.3, r) * (1.0 - 0.75 * smooth(0.3, 0.75, r)) * flash;
                let (px, py) = if scene == 8 {
                    // Six mirrors: every wedge shows the same slice of ink.
                    let wedge = TAU / 6.0;
                    let a = (v.atan2(u) + turn).rem_euclid(wedge);
                    let a = if a > wedge / 2.0 { wedge - a } else { a };
                    let d = (u * u + v * v).sqrt();
                    (d * a.cos() * h + w / 2.0, d * a.sin() * h + h / 2.0)
                } else {
                    (f32::from(x), row as f32)
                };
                // A snare pulls the colours apart sideways.
                let mid = st.sample(px, py);
                if split < 0.5 {
                    return scale(mid, shade);
                }
                scale(
                    (
                        st.sample(px + split, py).0,
                        mid.1,
                        st.sample(px - split, py).2,
                    ),
                    shade,
                )
            };
            let top = pixel(usize::from(y) * 2);
            let bottom = pixel(usize::from(y) * 2 + 1);
            if let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) {
                cell.set_symbol("▀")
                    .set_style(Style::default().fg(to_color(top)).bg(to_color(bottom)));
            }
        }
    }

    // Words fade once the picture has had a few seconds.
    let words = (1.0 - (since - 5.0) / 1.5).clamp(0.0, 1.0);
    if words > 0.0 && area.height > 2 {
        let grey = (40.0 + 120.0 * words) as u8;
        let style = Style::default()
            .fg(Color::Rgb(grey, grey, grey))
            .bg(Color::Rgb(0, 0, 0));
        let title = if app.song.title.is_empty() {
            "untitled"
        } else {
            &app.song.title
        };
        let text = format!(
            " {title} · {}   → next · 1–9 pick · a wander: {} · space plays · esc returns ",
            SCENES[scene],
            if st.auto { "on" } else { "off" }
        );
        let shown: String = text.chars().take(usize::from(area.width)).collect();
        buf.set_string(area.x, area.y + area.height - 1, shown, style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scene_stays_finite_dark_and_alive() {
        for (scene, name) in SCENES.iter().enumerate() {
            let mut st = State::default();
            st.fit(120, 70, scene);
            for frame in 0..90 {
                let mut scope = [0.0; crate::engine::SCOPE_LEN];
                for (i, v) in scope.iter_mut().enumerate() {
                    *v = (i as f32 * 0.21 + frame as f32 * 0.4).sin() * 0.7;
                }
                let s = Sound {
                    t: frame as f32 / 30.0,
                    energy: 0.8,
                    beat: 1.0 - (frame % 15) as f32 / 15.0,
                    hit: frame % 15 == 0,
                    kick: 1.0 - (frame % 15) as f32 / 15.0,
                    snare: if frame % 30 == 15 { 1.0 } else { 0.0 },
                    hat: 0.5,
                    struck: vec![1.0 - (frame % 15) as f32 / 15.0, 0.2, 0.0],
                    tracks: vec![
                        (0.9, (1.0, 0.3, 0.2)),
                        (0.5, (0.2, 0.5, 1.0)),
                        (0.0, (0.3, 1.0, 0.4)),
                    ],
                    scope,
                };
                step(&mut st, &s, scene);
            }
            let lit = st.now.iter().filter(|c| c.0 + c.1 + c.2 > 0.12).count();
            let total: f32 = st.now.iter().map(|c| (c.0 + c.1 + c.2) / 3.0).sum();
            assert!(
                st.now
                    .iter()
                    .all(|c| c.0.is_finite() && c.1.is_finite() && c.2.is_finite())
            );
            let mean = total / st.now.len() as f32;
            assert!(lit > 150, "{name} is black: {lit} lit pixels");
            assert!(mean < 0.5, "{name} has washed out: mean {mean}");
            assert!(
                st.now
                    .iter()
                    .all(|c| c.0 < 60.0 && c.1 < 60.0 && c.2 < 60.0),
                "{} runs away",
                name
            );
        }
    }
}
