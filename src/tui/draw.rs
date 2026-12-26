//! Painting. Every control that is drawn also registers the rectangle it
//! occupies, so the mouse code never has to know the layout.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use ratatui::crossterm::event::KeyCode;

use super::{Act, App, Hit, Overlay, RollPitch, StepField, Target, View, edit, press};
use crate::model::Pitch;
use crate::model::{Cell, Lane, Severity, SongRow, Step};
use crate::sounds::{self, Role};
use crate::theory::pc_name;
use crate::write;

type Rgb = (u8, u8, u8);

const BG: Rgb = (13, 13, 17);
const PANEL: Rgb = (22, 22, 29);
const RAISED: Rgb = (33, 33, 43);
const LINE: Rgb = (56, 56, 72);
const TEXT: Rgb = (226, 226, 233);
const MUTED: Rgb = (132, 132, 152);
/// A knob that moves over the section.
const MOTION: Rgb = (178, 148, 255);
const AMBER: Rgb = (255, 184, 64);
const GREEN: Rgb = (92, 228, 134);
const RED: Rgb = (246, 88, 98);
const WHITE: Rgb = (255, 255, 255);
const BLACK: Rgb = (8, 8, 10);

const PALETTE: [Rgb; 12] = [
    (255, 107, 107),
    (255, 169, 77),
    (255, 212, 59),
    (148, 216, 45),
    (56, 217, 169),
    (34, 184, 207),
    (77, 171, 247),
    (116, 143, 252),
    (151, 117, 250),
    (218, 119, 242),
    (247, 131, 172),
    (173, 181, 189),
];

fn col(c: Rgb) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    (ch(a.0, b.0), ch(a.1, b.1), ch(a.2, b.2))
}

pub(super) fn track_color(i: usize) -> Rgb {
    // Step by five so neighbours contrast.
    PALETTE[(i * 5) % PALETTE.len()]
}

fn role_color(role: Role) -> Rgb {
    let i = Role::ALL.iter().position(|r| *r == role).unwrap_or(0);
    PALETTE[i % PALETTE.len()]
}

/// Green through amber to red as a level nears full scale.
fn level_color(t: f32) -> Rgb {
    if t < 0.7 {
        mix(GREEN, AMBER, t / 0.7 * 0.6)
    } else {
        mix(AMBER, RED, (t - 0.7) / 0.3)
    }
}

fn db(gain: f32) -> f32 {
    20.0 * gain.max(1e-6).log10()
}

/// A level in 0..1 on a meter that spans -48..0 dB.
fn meter_pos(gain: f32) -> f32 {
    ((db(gain) + 48.0) / 48.0).clamp(0.0, 1.0)
}

fn rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn inside(r: Rect, at: Option<(u16, u16)>) -> bool {
    at.is_some_and(|(x, y)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
}

fn fit(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        s.to_string()
    } else if width == 0 {
        String::new()
    } else {
        let mut out: String = s.chars().take(width - 1).collect();
        out.push('…');
        out
    }
}

struct Painter<'a> {
    buf: &'a mut Buffer,
    hits: &'a mut Vec<Hit>,
    hover: Option<(u16, u16)>,
    /// Seconds since the tracker opened; drives every animation.
    t: f32,
}

impl Painter<'_> {
    /// Write text clipped to `right`; returns the column after it.
    fn text_in(&mut self, x: u16, y: u16, right: u16, s: &str, style: Style) -> u16 {
        let area = self.buf.area;
        let right = right.min(area.x + area.width);
        if y < area.y || y >= area.y + area.height || x >= right {
            return x;
        }
        let room = usize::from(right - x);
        self.buf.set_stringn(x, y, s, room, style);
        x + s.chars().count().min(room) as u16
    }

    fn text(&mut self, x: u16, y: u16, s: &str, fg: Rgb, bg: Rgb) -> u16 {
        self.text_in(x, y, u16::MAX, s, Style::default().fg(col(fg)).bg(col(bg)))
    }

    fn bold(&mut self, x: u16, y: u16, s: &str, fg: Rgb, bg: Rgb) -> u16 {
        let style = Style::default()
            .fg(col(fg))
            .bg(col(bg))
            .add_modifier(Modifier::BOLD);
        self.text_in(x, y, u16::MAX, s, style)
    }

    fn fill(&mut self, r: Rect, bg: Rgb) {
        let r = r.intersection(self.buf.area);
        for y in r.y..r.y + r.height {
            for x in r.x..r.x + r.width {
                if let Some(cell) = self.buf.cell_mut((x, y)) {
                    cell.set_symbol(" ");
                    cell.set_style(Style::default().fg(col(TEXT)).bg(col(bg)));
                }
            }
        }
    }

    fn hit(&mut self, r: Rect, target: Target) {
        if r.width > 0 && r.height > 0 {
            self.hits.push(Hit { rect: r, target });
        }
    }

    fn hovered(&self, r: Rect) -> bool {
        inside(r, self.hover)
    }

    /// Brighten whatever is already painted at a cell.
    fn lighten(&mut self, x: u16, y: u16, amount: f32) {
        if let Some(cell) = self.buf.cell_mut((x, y)) {
            if let Color::Rgb(r, g, b) = cell.bg {
                cell.set_bg(col(mix((r, g, b), WHITE, amount)));
            }
        }
    }

    /// A one-line button; lights up under the pointer.
    fn button(&mut self, x: u16, y: u16, label: &str, fg: Rgb, bg: Rgb, target: Target) -> u16 {
        let r = rect(x, y, label.chars().count() as u16, 1);
        let bg = if self.hovered(r) {
            mix(bg, WHITE, 0.18)
        } else {
            bg
        };
        let end = self.bold(x, y, label, fg, bg);
        self.hit(rect(x, y, end.saturating_sub(x), 1), target);
        end
    }
}

/// Where the track columns sit; the grid and the mixer share it.
#[derive(Clone, Copy)]
struct Cols {
    x0: u16,
    width: u16,
    first: usize,
    count: usize,
}

impl Cols {
    fn x(&self, track: usize) -> u16 {
        self.x0 + (track - self.first) as u16 * self.width
    }

    fn tracks(&self, total: usize) -> std::ops::Range<usize> {
        self.first..total.min(self.first + self.count)
    }
}

const SCENE_W: u16 = 20;

pub(super) fn draw(app: &App, f: &mut Frame, hits: &mut Vec<Hit>) {
    let area = f.area();
    let mut p = Painter {
        buf: f.buffer_mut(),
        hits,
        hover: app.hover,
        t: app.started.elapsed().as_secs_f32(),
    };
    p.fill(area, BG);
    if area.width < 70 || area.height < 20 {
        p.text(
            1,
            1,
            "doinu needs a window of at least 70 × 20 — make this one bigger",
            AMBER,
            BG,
        );
        return;
    }
    if let Some((_, since)) = app.viz {
        p.hit(area, Target::Viz);
        super::viz::draw(app, p.buf, area, since.elapsed().as_secs_f32());
        let recent = since.elapsed().min(app.hover_at.elapsed());
        if recent.as_secs_f32() < 4.0 {
            viz_bar(app, &mut p, area);
        }
        return;
    }
    let header = rect(0, 0, area.width, 4);
    let footer = rect(0, area.height - 2, area.width, 2);
    let main_h = area.height - header.height - footer.height;
    let bw: u16 = if app.browser_open { 26 } else { 3 };
    let browser = rect(0, header.height, bw, main_h);
    let center = rect(bw + 1, header.height, area.width - bw - 1, main_h);

    let rows = app.song.effective_rows();
    let n = app.song.insts.len();
    let avail = center.width.saturating_sub(SCENE_W);
    let width: u16 = if n == 0 {
        12
    } else {
        (avail / n as u16).clamp(10, 16)
    };
    let count = usize::from(avail / width).max(1);
    let mut first = app.track_scroll.min(n.saturating_sub(count));
    if app.track < first {
        first = app.track;
    } else if app.track >= first + count {
        first = app.track + 1 - count;
    }
    let cols = Cols {
        x0: center.x + SCENE_W,
        width,
        first,
        count,
    };

    // The song takes what it needs, up to a little over half the height.
    let max_grid = (main_h * 11 / 20).max(8);
    let wanted = |scene_h: u16| 4 + (rows.len() as u16 + 1) * scene_h;
    let scene_h: u16 = if wanted(2) <= max_grid { 2 } else { 1 };
    let grid_h = wanted(scene_h).min(max_grid);
    let grid = rect(center.x, center.y, center.width, grid_h);
    let bar = rect(center.x, grid.y + grid_h, center.width, 1);
    let detail = rect(
        center.x,
        bar.y + 1,
        center.width,
        main_h.saturating_sub(grid_h + 1),
    );

    top_bar(app, &mut p, header);
    browser_panel(app, &mut p, browser);
    song_grid(app, &mut p, grid, &rows, cols, scene_h);
    selection_bar(app, &mut p, bar, &rows);
    p.fill(detail, PANEL);
    p.hit(detail, Target::Detail);
    detail_tabs(app, &mut p, detail);
    let body = rect(
        detail.x,
        detail.y + 1,
        detail.width,
        detail.height.saturating_sub(1),
    );
    match app.view {
        View::Notes => notes(app, &mut p, body, &rows),
        View::Mixer => mixer(app, &mut p, body, cols),
        View::Instrument => {
            // A pitched instrument gets a piano along the foot of its tab.
            let pitched = app
                .song
                .insts
                .get(app.track)
                .and_then(|i| sounds::find(&i.sound))
                .is_some_and(|f| !f.patch.is_unpitched());
            let keys: u16 = if pitched && body.height >= 17 { 4 } else { 0 };
            instrument(
                app,
                &mut p,
                rect(body.x, body.y, body.width, body.height - keys),
            );
            if keys > 0 {
                keyboard(
                    app,
                    &mut p,
                    rect(
                        body.x + 1,
                        body.y + body.height - keys,
                        body.width - 2,
                        keys,
                    ),
                    app.track,
                );
            }
        }
        View::Strip => strip(app, &mut p, body),
        View::Pads => pads(app, &mut p, body),
    }
    // A panel that just appeared wipes in from the left.
    let (seen, since) = app.view_seen.get();
    if seen != app.view {
        app.view_seen.set((app.view, std::time::Instant::now()));
    }
    let shown = (since.elapsed().as_secs_f32() / 0.22).min(1.0);
    if seen == app.view && shown < 1.0 {
        let edge = (f32::from(body.width) * shown * shown.sqrt()) as u16;
        let hidden = rect(body.x + edge, body.y, body.width - edge, body.height);
        p.hits.retain(|h| {
            !(h.rect.y >= body.y
                && h.rect.y < body.y + body.height
                && h.rect.x >= hidden.x
                && h.target != Target::Detail)
        });
        p.fill(hidden, PANEL);
        for y in body.y..body.y + body.height {
            p.text(body.x + edge, y, "▌", AMBER, PANEL);
        }
    }
    footer_bar(app, &mut p, footer);
    // A click sends a ring outward.
    if let Some((cx, cy, at)) = app.click {
        let age = at.elapsed().as_secs_f32();
        if age < 0.4 {
            let radius = age * 70.0;
            let strength = (1.0 - age / 0.4) * 0.4;
            let reach = radius as i32 + 3;
            for dy in -reach / 2..=reach / 2 {
                for dx in -reach..=reach {
                    // Cells are about twice as tall as wide.
                    let d = ((dx * dx) as f32 + (dy * dy * 4) as f32).sqrt();
                    let (x, y) = (i32::from(cx) + dx, i32::from(cy) + dy);
                    if (d - radius).abs() < 1.6 && x >= 0 && y >= 0 {
                        p.lighten(x as u16, y as u16, strength);
                    }
                }
            }
        }
    }
    match app.overlay {
        Overlay::None => {}
        Overlay::Welcome => welcome(&mut p, area),
        Overlay::Help => help(&mut p, area),
        Overlay::Diags => diags(app, &mut p, area),
        Overlay::Open => open_list(app, &mut p, area),
        Overlay::Devices => devices(app, &mut p, area),
    }
    // A song from Claude washes down the screen as it lands.
    if let Some(at) = app.arrived {
        let age = at.elapsed().as_secs_f32();
        if age < 0.9 {
            let front = (age / 0.9 * f32::from(area.height + 6)) as i32;
            for y in 0..area.height {
                let behind = front - i32::from(y);
                if (0..6).contains(&behind) {
                    let strength = 0.34 * (1.0 - behind as f32 / 6.0);
                    for x in 0..area.width {
                        p.lighten(x, y, strength);
                    }
                }
            }
        }
    }
    if let Some(prompt) = &app.prompt
        && prompt.kind == super::PromptKind::Ask
    {
        ask_box(app, &mut p, area, prompt);
    } else if let Some(prompt) = &app.prompt {
        text_box(app, &mut p, area, prompt);
    }
}

/// A line to type into, with what a mouse needs to finish it.
fn text_box(app: &App, p: &mut Painter, area: Rect, prompt: &super::Prompt) {
    let motion = match prompt.kind {
        super::PromptKind::Motion(knob) => Some(knob),
        _ => None,
    };
    let w = 66.min(area.width - 4);
    let h = if motion.is_some() { 9 } else { 6 };
    let r = rect(
        (area.width - w) / 2,
        (area.height / 2).saturating_sub(h / 2),
        w,
        h,
    );
    p.hit(area, Target::Overlay);
    p.hit(r, Target::Inert);
    p.fill(r, RAISED);
    p.fill(rect(r.x, r.y, r.width, 1), AMBER);
    p.bold(r.x + 2, r.y, &prompt.label, BLACK, AMBER);
    let field = rect(r.x + 2, r.y + 2, r.width - 4, 1);
    p.fill(field, BG);
    // The end of a long line is where the typing happens.
    let room = usize::from(field.width) - 2;
    let skip = prompt.text.chars().count().saturating_sub(room);
    let shown: String = prompt.text.chars().skip(skip).collect();
    let x = p.text(field.x, field.y, &shown, WHITE, BG);
    if p.t.fract() < 0.5 {
        p.text(x, field.y, "▌", AMBER, BG);
    }
    if let Some(knob) = motion {
        motion_ideas(app, p, rect(r.x + 2, r.y + 4, r.width - 4, 2), knob, prompt);
    }
    let y = r.y + r.height - 2;
    let x = p.button(r.x + 2, y, " OK ⏎ ", BLACK, GREEN, press(KeyCode::Enter)) + 1;
    let x = p.button(x, y, " Cancel ", TEXT, LINE, press(KeyCode::Esc)) + 1;
    if !prompt.text.is_empty() {
        p.button(
            x,
            y,
            " Clear ",
            TEXT,
            LINE,
            Target::PromptText(String::new()),
        );
    }
}

/// Ways to move a knob, and how fast, to click instead of typing.
fn motion_ideas(app: &App, p: &mut Painter, r: Rect, knob: &str, prompt: &super::Prompt) {
    let (path, curve) = prompt
        .text
        .split_once(':')
        .unwrap_or((&prompt.text, "line"));
    if let Some((_, now, min, max, _)) = app.knobs().into_iter().find(|k| k.0 == knob) {
        // A filter at 0 is out of the way: sweep what can be heard instead.
        let filter = matches!(knob, "locut" | "hicut");
        let (low, high) = if filter {
            (200.0, 12_000.0)
        } else {
            (min, max)
        };
        let n = |v: f32| write::number(v);
        let here = if filter && now <= 0.0 { high } else { now };
        let mut x = p.text(r.x, r.y, "go  ", MUTED, RAISED);
        for (label, from, to) in [
            (" ↗ up ", here, high),
            (" ↘ down ", here, low),
            (" ↗ from the bottom ", low, here),
            (" ↘ from the top ", high, here),
        ] {
            if x + label.chars().count() as u16 > r.x + r.width || n(from) == n(to) {
                continue;
            }
            let text = format!("{}>{}:{curve}", n(from), n(to));
            x = p.button(x, r.y, label, TEXT, LINE, Target::PromptText(text)) + 1;
        }
    }
    let mut x = p.text(r.x, r.y + 1, "as  ", MUTED, RAISED);
    for (_, name) in crate::model::Curve::ALL {
        let (fg, bg) = if curve.trim() == name {
            (BLACK, AMBER)
        } else {
            (TEXT, LINE)
        };
        let text = Target::PromptText(format!("{path}:{name}"));
        x = p.button(x, r.y + 1, &format!(" {name} "), fg, bg, text) + 1;
    }
}

/// The visuals' own buttons, along the bottom while the pointer moves.
fn viz_bar(app: &App, p: &mut Painter, area: Rect) {
    const DARK: Rgb = (18, 18, 24);
    let y = area.y + area.height - 1;
    p.fill(rect(area.x, y, area.width, 1), DARK);
    let (shown, auto) = {
        let st = app.viz_state.borrow();
        (st.shown(), st.auto)
    };
    let key = |c| press(KeyCode::Char(c));
    let mut x = p.button(area.x, y, " ✕ Back ", WHITE, LINE, press(KeyCode::Esc)) + 1;
    let play = if app.playing {
        " ■ Stop "
    } else {
        " ▶ Play "
    };
    x = p.button(x, y, play, WHITE, LINE, key(' ')) + 1;
    let (fg, bg) = if auto { (BLACK, AMBER) } else { (TEXT, LINE) };
    x = p.button(x, y, " Wander ", fg, bg, key('a')) + 1;
    x = p.button(x, y, " ◂ ", TEXT, LINE, press(KeyCode::Left));
    x = p.button(x, y, " ▸ ", TEXT, LINE, press(KeyCode::Right)) + 1;
    for (i, name) in super::viz::SCENES.iter().enumerate() {
        // Names where they fit, else only the one showing.
        let roomy = area.width >= 130;
        if !roomy && i != shown {
            continue;
        }
        let (fg, bg) = if i == shown {
            (BLACK, AMBER)
        } else {
            (TEXT, DARK)
        };
        x = p.button(x, y, &format!(" {name} "), fg, bg, Target::VizScene(i));
    }
}

/// Break text into lines no wider than `width`, at spaces where it can.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let last = lines.last_mut().expect("starts with one line");
        let len = last.chars().count();
        if len > 0 && len + 1 + word.chars().count() > width {
            lines.push(word.to_string());
        } else {
            if len > 0 {
                last.push(' ');
            }
            last.push_str(word);
        }
    }
    lines
        .into_iter()
        .flat_map(|l| {
            let chars: Vec<char> = l.chars().collect();
            if chars.is_empty() {
                vec![String::new()]
            } else {
                chars
                    .chunks(width.max(1))
                    .map(|c| c.iter().collect())
                    .collect()
            }
        })
        .collect()
}

/// The box where a sentence becomes a song.
fn ask_box(app: &App, p: &mut Painter, area: Rect, prompt: &super::Prompt) {
    const VIOLET: Rgb = (150, 96, 240);
    let w = 78.min(area.width - 4);
    let h = 17.min(area.height - 2);
    let r = rect((area.width - w) / 2, (area.height - h) / 2, w, h);
    p.hit(area, Target::Overlay);
    p.fill(r, RAISED);
    p.hit(r, Target::Inert);
    p.fill(rect(r.x, r.y, r.width, 1), VIOLET);
    p.bold(r.x + 2, r.y, "✦ Ask Claude", WHITE, VIOLET);
    p.button(
        r.x + r.width - 4,
        r.y,
        " ✕ ",
        WHITE,
        VIOLET,
        press(KeyCode::Esc),
    );

    let x0 = r.x + 2;
    let mut x = x0;
    for (new, label) in [
        (false, "  Change this song  "),
        (true, "  Write a new song  "),
    ] {
        let on = app.ask_new == new;
        let (fg, bg) = if on { (BLACK, AMBER) } else { (TEXT, LINE) };
        x = p.button(x, r.y + 2, label, fg, bg, Target::AskMode(new)) + 1;
    }
    p.text(x + 1, r.y + 2, "tab switches", MUTED, RAISED);

    // The sentence, wrapped, with a cursor at its end.
    let field = rect(x0, r.y + 4, r.width - 4, 4);
    p.fill(field, BG);
    let inner = usize::from(field.width) - 2;
    if prompt.text.is_empty() {
        let ghost = if app.ask_new {
            "Describe the song: mood, style, instruments, tempo, length…"
        } else {
            "Say what to change: a part, a section, the mood, the ending…"
        };
        p.text_in(
            field.x + 3,
            field.y,
            field.x + field.width,
            ghost,
            Style::default().fg(col(MUTED)).bg(col(BG)),
        );
    }
    let lines = wrap(&prompt.text, inner);
    let first = lines.len().saturating_sub(usize::from(field.height));
    let mut end = (field.x + 1, field.y);
    for (i, line) in lines.iter().skip(first).enumerate() {
        let y = field.y + i as u16;
        end = (p.text(field.x + 1, y, line, WHITE, BG), y);
    }
    if p.t.fract() < 0.55 {
        p.text(end.0.min(field.x + field.width - 1), end.1, "▌", VIOLET, BG);
    }
    let count = format!("{}/{}", prompt.text.chars().count(), prompt.limit());
    p.text(
        r.x + r.width - count.len() as u16 - 2,
        field.y + field.height,
        &count,
        MUTED,
        RAISED,
    );

    // Ideas to click.
    let y0 = field.y + field.height;
    p.text(x0, y0, "or click an idea:", MUTED, RAISED);
    let ideas = if app.ask_new {
        super::ASK_NEW
    } else {
        super::ASK_CHANGES
    };
    let (mut x, mut y) = (x0, y0 + 1);
    let bottom = r.y + r.height - 3;
    for (i, idea) in ideas.iter().enumerate() {
        let label = format!(" {idea} ");
        let len = label.chars().count() as u16;
        if x > x0 && x + len > r.x + r.width - 2 {
            x = x0;
            y += 1;
        }
        if y >= bottom {
            break;
        }
        // Each chip glints in turn.
        let glint =
            (((p.t * 0.9) as usize) % ideas.len() == i) as u8 as f32 * (1.0 - (p.t * 0.9).fract());
        let bg = mix(LINE, VIOLET, 0.25 + glint * 0.35);
        x = p.button(x, y, &label, TEXT, bg, Target::AskExample(i)) + 1;
    }

    let y = r.y + r.height - 2;
    let pulse = 0.5 + 0.5 * (p.t * 3.0).sin();
    let ready = !prompt.text.trim().is_empty();
    let sbg = if ready {
        mix((40, 150, 80), GREEN, pulse * 0.5)
    } else {
        LINE
    };
    let x = p.button(
        x0,
        y,
        "  Compose ⏎  ",
        if ready { BLACK } else { MUTED },
        sbg,
        Target::AskSend,
    ) + 2;
    p.text_in(
        x,
        y,
        r.x + r.width - 1,
        "Claude Code writes it; doinu checks and renders every draft, and sends back what is off.",
        Style::default().fg(col(MUTED)).bg(col(RAISED)),
    );
}

// ── header ───────────────────────────────────────────────────────────────

/// `label ◂ value ▸`: arrows to click, a value to scroll.
fn stepper(
    p: &mut Painter,
    x: u16,
    y: u16,
    label: &str,
    value: &str,
    fg: Rgb,
    target: &Target,
) -> u16 {
    stepper_on(p, x, y, label, value, fg, target, PANEL)
}

#[expect(
    clippy::too_many_arguments,
    reason = "a drawing helper: where, what, and on which colour"
)]
fn stepper_on(
    p: &mut Painter,
    x: u16,
    y: u16,
    label: &str,
    value: &str,
    fg: Rgb,
    target: &Target,
    bg: Rgb,
) -> u16 {
    let x = p.text(x, y, label, MUTED, bg);
    let x = p.button(
        x,
        y,
        " ◂ ",
        TEXT,
        RAISED,
        Target::Nudge(Box::new(target.clone()), -1),
    );
    let x = p.button(x, y, &format!(" {value} "), fg, bg, target.clone());
    p.button(
        x,
        y,
        " ▸ ",
        TEXT,
        RAISED,
        Target::Nudge(Box::new(target.clone()), 1),
    )
}

fn top_bar(app: &App, p: &mut Painter, r: Rect) {
    // A reload from disk washes the bar green for a moment.
    let flash = (1.0 - app.flash.elapsed().as_secs_f32() / 0.8).max(0.0);
    let bg = mix(RAISED, GREEN, flash * 0.35);
    p.fill(rect(r.x, r.y, r.width, 1), bg);
    let mut x = 1;
    for (i, ch) in "doinu".chars().enumerate() {
        let phase = p.t * 0.6 + i as f32 * 0.35;
        let c = mix(
            PALETTE[(phase as usize) % 12],
            PALETTE[(phase as usize + 1) % 12],
            phase.fract(),
        );
        x = p.bold(x, 0, &ch.to_string(), c, bg);
    }
    let title = if app.song.title.is_empty() {
        "untitled"
    } else {
        &app.song.title
    };
    let title_x = x + 2;
    x = p.text_in(
        title_x,
        0,
        r.width.saturating_sub(60),
        title,
        Style::default()
            .fg(col(WHITE))
            .bg(col(bg))
            .add_modifier(Modifier::BOLD),
    );
    p.hit(
        rect(title_x, 0, x.saturating_sub(title_x), 1),
        Target::Title,
    );
    let file = app
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if x + file.chars().count() as u16 + 4 < r.width.saturating_sub(60) {
        let from = x + 1;
        x = p.text_in(
            from,
            0,
            r.width.saturating_sub(60),
            &format!("· {file}"),
            Style::default().fg(col(MUTED)).bg(col(bg)),
        );
        p.hit(rect(from, 0, x - from, 1), Target::Open);
    }
    if app.dirty && x + 13 < r.width.saturating_sub(60) {
        p.text(x + 1, 0, "· not saved", AMBER, bg);
    }
    let wide = r.width >= 104;
    let ask = match &app.ai {
        Some(job) => {
            let secs = job.started.elapsed().as_secs();
            format!("  ✦ {}:{:02}  ✕ stop  ", secs / 60, secs % 60)
        }
        None if wide => "  ✦ Ask Claude  ".to_string(),
        None => "  ✦ Ask  ".to_string(),
    };
    let export = if wide { "  Export  " } else { "" };
    let visuals = if r.width >= 120 {
        "  ◉ Visuals  "
    } else if r.width >= 84 {
        " ◉ "
    } else {
        ""
    };
    let used = ask.chars().count() + export.chars().count() + visuals.chars().count() + 49;
    let mut rx = r.width.saturating_sub(used as u16 + 1);
    // The ask button breathes; while Claude works a light runs across it.
    let glow = 0.5 + 0.5 * (p.t * 2.2).sin();
    let abg = mix((104, 60, 190), (176, 110, 255), glow * 0.5);
    let ax = rx;
    rx = p.button(rx, 0, &ask, WHITE, abg, Target::Ask) + 1;
    if app.ai.is_some() {
        let span = rx - 1 - ax;
        let head = ((p.t * 14.0) as u16) % span.max(1);
        for k in 0..3 {
            p.lighten(
                ax + (head + span - k) % span.max(1),
                0,
                0.45 - f32::from(k) * 0.13,
            );
        }
    }
    if !visuals.is_empty() {
        // The button is a little picture of what it opens.
        let vx = rx;
        rx = p.button(rx, 0, visuals, WHITE, (30, 30, 44), Target::Viz) + 1;
        for x in vx..rx - 1 {
            let phase = p.t * 0.5 + f32::from(x) * 0.09;
            let c = mix(
                PALETTE[(phase as usize) % 12],
                PALETTE[(phase as usize + 1) % 12],
                phase.fract(),
            );
            if let Some(cell) = p.buf.cell_mut((x, 0)) {
                cell.set_bg(col(mix((20, 20, 30), c, 0.45)));
            }
        }
    }
    if !export.is_empty() {
        rx = p.button(rx, 0, export, TEXT, LINE, Target::Export) + 1;
    }
    // Lit while a keyboard is connected.
    let gear = if app.listening().is_empty() {
        TEXT
    } else {
        GREEN
    };
    rx = p.button(rx, 0, " ⚙ ", gear, LINE, Target::Devices) + 1;
    let (sfg, sbg) = if app.dirty {
        (BLACK, AMBER)
    } else {
        (TEXT, LINE)
    };
    rx = p.button(rx, 0, "  Open  ", TEXT, LINE, Target::Open) + 1;
    rx = p.button(rx, 0, "  Save  ", sfg, sbg, Target::Save) + 1;
    rx = p.button(rx, 0, " Undo ", TEXT, LINE, Target::Undo);
    let redo = Target::Press {
        code: KeyCode::Char('y'),
        ctrl: true,
        edit: false,
    };
    rx = p.button(rx, 0, " ↷ ", TEXT, LINE, redo) + 1;
    rx = p.button(rx, 0, "  Help ?  ", BLACK, GREEN, Target::Help) + 1;
    p.button(rx, 0, " ✕ ", TEXT, LINE, press(KeyCode::Char('q')));

    // Transport and the song's settings.
    let y = r.y + 1;
    p.fill(rect(r.x, y, r.width, 1), PANEL);
    let beat_pulse = if app.playing {
        1.0 - app.play_beat.fract()
    } else {
        0.0
    };
    let play_bg = if app.playing {
        mix((30, 120, 64), GREEN, beat_pulse * 0.6)
    } else {
        (40, 130, 70)
    };
    let mut x = 1;
    x = p.button(
        x,
        y,
        if app.playing {
            "  ▶ Playing  "
        } else {
            "  ▶ Play  "
        },
        WHITE,
        play_bg,
        Target::Play,
    ) + 1;
    x = p.button(x, y, "  ■ Stop  ", TEXT, LINE, Target::Stop) + 1;
    let (lfg, lbg) = if app.loop_row {
        (BLACK, AMBER)
    } else {
        (TEXT, LINE)
    };
    let loop_label = if app.loop_row {
        "  ⟳ Looping section  "
    } else {
        "  ⟳ Loop section  "
    };
    x = p.button(x, y, loop_label, lfg, lbg, Target::Loop) + 2;
    let right = r.x + r.width;
    let items: [(&str, String, Rgb, Target); 5] = [
        ("Tempo", write::number(app.song.bpm), AMBER, Target::Bpm),
        (
            "Key",
            pc_name(app.song.key.root).to_string(),
            GREEN,
            Target::KeyRoot,
        ),
        (
            "",
            app.song.key.scale_name.to_string(),
            GREEN,
            Target::Scale,
        ),
        (
            "Swing",
            format!("{}%", (app.song.swing * 100.0).round()),
            TEXT,
            Target::Swing,
        ),
        (
            "Volume",
            format!("{:+} dB", app.master_gain()),
            TEXT,
            Target::MasterGain,
        ),
    ];
    for (label, value, fg, target) in items {
        let need = (label.len() + value.chars().count() + 10) as u16;
        if x + need >= right {
            break;
        }
        let label = if label.is_empty() {
            String::new()
        } else {
            format!("{label} ")
        };
        let tempo = target == Target::Bpm;
        x = stepper(p, x, y, &label, &value, fg, &target) + 2;
        if tempo && x + 60 < right {
            x = p.button(x - 1, y, " ÷2 ", TEXT, RAISED, Target::BpmScale(false));
            x = p.button(x + 1, y, " ×2 ", TEXT, RAISED, Target::BpmScale(true)) + 2;
        }
    }

    timeline(app, p, rect(r.x, r.y + 2, r.width, 1));
    scope(app, p, rect(r.x, r.y + 3, r.width, 1));
}

fn scope(app: &App, p: &mut Painter, r: Rect) {
    const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    p.fill(r, BG);
    let info_w: u16 = 50.min(r.width / 2);
    let scope_w = r.width - info_w;
    let n = app.scope.len();
    for j in 0..scope_w {
        let a = usize::from(j) * n / usize::from(scope_w);
        let b = ((usize::from(j) + 1) * n / usize::from(scope_w))
            .max(a + 1)
            .min(n);
        let peak = app.scope[a..b]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()))
            .min(1.0);
        let idx = (peak.sqrt() * 8.0).round() as usize;
        p.text(r.x + j, r.y, BLOCKS[idx.min(8)], level_color(peak), BG);
    }
    let mut x = r.x + scope_w + 1;
    let bpb = app.song.beats_per_bar.max(1) as f32;
    let pos = if app.playing {
        format!(
            "bar {:>2} beat {} ",
            (app.play_beat / bpb) as u32 + 1,
            (app.play_beat % bpb) as u32 + 1
        )
    } else {
        "stopped       ".into()
    };
    x = p.bold(x, r.y, &pos, if app.playing { GREEN } else { MUTED }, BG);
    let gr = (-db(app.limiter)).max(0.0);
    if gr > 0.5 {
        x = p.text(
            x,
            r.y,
            &format!("limiting {gr:.1} dB "),
            if gr > 3.0 { RED } else { AMBER },
            BG,
        );
    }
    // Stereo meter in what is left.
    let w = (r.x + r.width).saturating_sub(x + 1);
    let half = w / 2;
    for (k, level) in [app.master.0, app.master.1].into_iter().enumerate() {
        let lit = (meter_pos(level) * f32::from(half)) as u16;
        for j in 0..half.saturating_sub(1) {
            let t = f32::from(j) / f32::from(half.max(1));
            let c = if j < lit { level_color(t) } else { RAISED };
            p.text(x + k as u16 * half + j, r.y, "▬", c, BG);
        }
    }
}

/// The arrangement as one strip: each section as wide as it is long.
fn timeline(app: &App, p: &mut Painter, r: Rect) {
    p.fill(r, BG);
    let total: f64 = app.program.rows.iter().map(|x| x.beats).sum();
    if total <= 0.0 {
        return;
    }
    let mut acc = 0.0;
    for (i, row) in app.program.rows.iter().enumerate() {
        let x0 = r.x + (acc / total * f64::from(r.width)) as u16;
        acc += row.beats;
        let x1 = r.x + (acc / total * f64::from(r.width)) as u16;
        let seg = rect(x0, r.y, x1.saturating_sub(x0), 1);
        if seg.width == 0 {
            continue;
        }
        let c = track_color(i + 3);
        let playing = app.playing && app.play_row == i;
        let base = mix(
            BG,
            c,
            if p.hovered(seg) {
                0.5
            } else if i == app.row {
                0.4
            } else {
                0.24
            },
        );
        p.fill(seg, base);
        if playing {
            let done =
                (f64::from(app.play_beat) / row.beats.max(1e-9) * f64::from(seg.width)) as u16;
            p.fill(rect(seg.x, seg.y, done.min(seg.width), 1), mix(BG, c, 0.75));
        }
        let label = fit(&row.name, usize::from(seg.width.saturating_sub(1)));
        let fg = if playing || i == app.row {
            WHITE
        } else {
            mix(c, WHITE, 0.4)
        };
        // Write the label over whatever fill is there.
        let style = Style::default().fg(col(fg)).add_modifier(Modifier::BOLD);
        p.text_in(seg.x, seg.y, seg.x + seg.width, &format!("▏{label}"), style);
        p.hit(seg, Target::Scene(i));
    }
}

// ── the song ─────────────────────────────────────────────────────────────

fn song_grid(app: &App, p: &mut Painter, r: Rect, rows: &[SongRow], cols: Cols, scene_h: u16) {
    let song = &app.song;
    let n = song.insts.len();
    p.fill(r, PANEL);
    p.hit(r, Target::Center);
    p.fill(rect(r.x, r.y, r.width, 1), RAISED);
    let x = p.bold(r.x + 1, r.y, "SONG", AMBER, RAISED);
    p.text_in(
        x + 2,
        r.y,
        r.x + r.width,
        "each row is a section, each column an instrument · click a block to edit it below",
        Style::default().fg(col(MUTED)).bg(col(RAISED)),
    );

    // Track headers: name, sound, mute and solo.
    let hy = r.y + 1;
    p.text(r.x + 1, hy + 1, "sections", MUTED, PANEL);
    for t in cols.tracks(n) {
        let inst = &song.insts[t];
        let c = track_color(t);
        let w = cols.width - 1;
        let head = rect(cols.x(t), hy, w, 2);
        let selected = t == app.track;
        let bg = if selected {
            c
        } else if p.hovered(head) {
            mix(PANEL, c, 0.4)
        } else {
            mix(PANEL, c, 0.2)
        };
        let fg = if selected { BLACK } else { c };
        p.fill(head, bg);
        p.bold(head.x + 1, hy, &fit(&inst.name, usize::from(w - 2)), fg, bg);
        p.text(
            head.x + 1,
            hy + 1,
            &fit(&inst.sound, usize::from(w - 2)),
            if selected { mix(BLACK, c, 0.35) } else { MUTED },
            bg,
        );
        p.hit(head, Target::Track(t));
        let (mfg, mbg) = if app.solo.is_none() && app.mutes & (1 << t) != 0 {
            (WHITE, RED)
        } else {
            (MUTED, RAISED)
        };
        let bx = p.button(head.x, hy + 2, " M ", mfg, mbg, Target::Mute(t));
        let (sfg, sbg) = if app.solo == Some(t) {
            (BLACK, AMBER)
        } else {
            (MUTED, RAISED)
        };
        let bx = p.button(bx + 1, hy + 2, " S ", sfg, sbg, Target::Solo(t));
        // A small live meter beside them.
        let room = (head.x + w).saturating_sub(bx + 1);
        let lit = (meter_pos(app.meters[t]) * f32::from(room)) as u16;
        for j in 0..room {
            let glyph_color = if j < lit {
                level_color(f32::from(j) / f32::from(room.max(1)))
            } else {
                RAISED
            };
            p.text(bx + 1 + j, hy + 2, "▬", glyph_color, PANEL);
        }
    }
    if cols.first > 0 {
        p.text(cols.x0 - 2, hy, "◂", AMBER, PANEL);
    }
    if cols.first + cols.count < n {
        p.text(r.x + r.width - 1, hy, "▸", AMBER, PANEL);
    }
    if n == 0 {
        p.text(
            cols.x0 + 1,
            hy + 4,
            "No instruments yet. Pick a sound on the left, then click  + Add as track.",
            AMBER,
            PANEL,
        );
    }

    // Sections, scrolled to keep the selected one in view.
    let top_y = hy + 3;
    let room = (r.y + r.height).saturating_sub(top_y);
    let shown = usize::from(room / scene_h).max(1);
    let top = if app.row >= shown {
        app.row + 1 - shown
    } else {
        0
    };
    let bpb = f64::from(song.beats_per_bar.max(1));
    for (i, row) in rows.iter().enumerate().skip(top).take(shown) {
        let y = top_y + (i - top) as u16 * scene_h;
        let playing = app.playing && app.play_row == i;
        let selected = i == app.row;
        let scene = rect(r.x, y, SCENE_W - 1, scene_h);
        let bg = if selected {
            mix(RAISED, AMBER, 0.12)
        } else {
            PANEL
        };
        let bg = if p.hovered(scene) {
            mix(bg, WHITE, 0.1)
        } else {
            bg
        };
        p.fill(scene, bg);
        let beats = app.program.rows.get(i).map_or(0.0, |x| x.beats);
        if playing && beats > 0.0 {
            let done = (f64::from(app.play_beat) / beats * f64::from(scene.width)) as u16;
            p.fill(
                rect(scene.x, y, done.min(scene.width), scene_h),
                (24, 78, 48),
            );
        }
        let style = |fg: Rgb| Style::default().fg(col(fg)).add_modifier(Modifier::BOLD);
        let arrow_fg = if playing {
            GREEN
        } else if selected {
            AMBER
        } else {
            MUTED
        };
        p.text_in(scene.x + 1, y, scene.x + scene.width, "▶", style(arrow_fg));
        p.text_in(
            scene.x + 3,
            y,
            scene.x + scene.width,
            &fit(&row.name, usize::from(SCENE_W - 5)),
            style(if selected { WHITE } else { TEXT }),
        );
        let length = format!(
            "{} bars{}",
            (beats / bpb).round(),
            if row.repeat > 1 {
                format!(" · ×{}", row.repeat)
            } else {
                String::new()
            }
        );
        if scene_h == 2 {
            p.text_in(
                scene.x + 3,
                y + 1,
                scene.x + scene.width,
                &length,
                Style::default().fg(col(MUTED)),
            );
        }
        p.hit(scene, Target::Scene(i));

        for t in cols.tracks(n) {
            let inst = &song.insts[t];
            let c = track_color(t);
            let w = cols.width - 1;
            let cell = rect(cols.x(t), y, w, scene_h);
            let hover = p.hovered(cell);
            let here = selected && t == app.track;
            match edit::clip_at(song, i, t) {
                Some((pi, li)) => {
                    let off = row.mutes.contains(&inst.name);
                    let silenced = off || app.is_muted(t);
                    let mut strength = if silenced { 0.1 } else { 0.34 };
                    if playing && !silenced {
                        // Playing clips breathe with the beat and jump with their meter.
                        strength = 0.4
                            + 0.2 * (1.0 - app.play_beat.fract())
                            + 0.3 * meter_pos(app.meters[t]);
                    }
                    if hover {
                        strength += 0.14;
                    }
                    let bg = mix(PANEL, c, strength);
                    p.fill(cell, bg);
                    let fg = if silenced { MUTED } else { WHITE };
                    let name = if off {
                        "off here".to_string()
                    } else {
                        song.patterns[pi].name.clone()
                    };
                    p.bold(cell.x + 1, y, &fit(&name, usize::from(w - 2)), fg, bg);
                    if scene_h == 2 {
                        let fg = if silenced { LINE } else { mix(c, WHITE, 0.45) };
                        p.text(
                            cell.x + 1,
                            y + 1,
                            &thumbnail(&song.patterns[pi].lanes[li], usize::from(w - 2)),
                            fg,
                            bg,
                        );
                    }
                    if playing && !silenced {
                        // A bright bar sweeps the block as its pattern loops.
                        let loop_beats = (song.patterns[pi].bars() as f32 * bpb as f32).max(1.0);
                        let at = (app.play_beat % loop_beats) / loop_beats * f32::from(w);
                        for j in 0..w {
                            let near = 1.0 - (f32::from(j) - at).abs() / 2.5;
                            if near > 0.0 {
                                for k in 0..scene_h {
                                    p.lighten(cell.x + j, y + k, near * 0.45);
                                }
                            }
                        }
                    }
                    if here {
                        for j in 0..scene_h {
                            p.bold(cell.x, y + j, "▌", WHITE, bg);
                        }
                    }
                }
                None => {
                    let bg = if hover {
                        mix(PANEL, c, 0.22)
                    } else if here {
                        RAISED
                    } else {
                        (17, 17, 23)
                    };
                    p.fill(cell, bg);
                    if hover {
                        p.text(cell.x + 1, y, "+ add", c, bg);
                    } else if here {
                        p.bold(cell.x, y, "▌", WHITE, bg);
                        p.text(cell.x + 1, y, "empty", MUTED, bg);
                    }
                }
            }
            p.hit(cell, Target::Clip { row: i, track: t });
        }
    }
    let add_y = top_y + rows.len().saturating_sub(top).min(shown) as u16 * scene_h;
    if add_y < r.y + r.height {
        p.button(
            r.x + 1,
            add_y,
            " + Add section ",
            BLACK,
            GREEN,
            Target::AddScene,
        );
    }
}

/// Buttons for whatever is selected, so nothing hides behind a gesture.
fn selection_bar(app: &App, p: &mut Painter, r: Rect, rows: &[SongRow]) {
    p.fill(r, BG);
    let right = r.x + r.width;
    let mut x = r.x + 1;
    if let Some(row) = rows.get(app.row) {
        x = p.text(x, r.y, "Section ", MUTED, BG);
        let rename = Target::Act(Act::RenameSection);
        x = p.button(x, r.y, &fit(&row.name, 12), AMBER, BG, rename) + 1;
        x = p.button(
            x,
            r.y,
            " ▶ Loop ",
            BLACK,
            GREEN,
            Target::Act(Act::LoopSection),
        ) + 1;
        x = p.button(
            x,
            r.y,
            " Rename ",
            TEXT,
            RAISED,
            Target::Act(Act::RenameSection),
        ) + 1;
        x = p.button(
            x,
            r.y,
            " Duplicate ",
            TEXT,
            RAISED,
            Target::Act(Act::DuplicateSection),
        ) + 1;
        x = p.button(
            x,
            r.y,
            " Remove ",
            TEXT,
            RAISED,
            Target::Act(Act::RemoveSection),
        ) + 1;
        let repeat = Target::SceneRepeat(app.row);
        x = p.text(x, r.y, " plays", MUTED, BG);
        x = p.button(
            x,
            r.y,
            " ◂ ",
            TEXT,
            RAISED,
            Target::Nudge(Box::new(repeat.clone()), -1),
        );
        x = p.button(
            x,
            r.y,
            &format!(" ×{} ", row.repeat.max(1)),
            AMBER,
            BG,
            repeat.clone(),
        );
        x = p.button(
            x,
            r.y,
            " ▸ ",
            TEXT,
            RAISED,
            Target::Nudge(Box::new(repeat), 1),
        ) + 2;
        if x + 30 < right && !app.song.rows.is_empty() {
            let value = row.bpm.map_or("song".to_string(), write::number);
            let fg = if row.bpm.is_some() { AMBER } else { MUTED };
            x = stepper_on(p, x, r.y, "tempo ", &value, fg, &Target::SectionBpm, BG) + 2;
        } else {
            x += 1;
        }
    }
    if let Some(inst) = app.song.insts.get(app.track) {
        if x + 50 < right {
            let c = track_color(app.track);
            x = p.text(x, r.y, "Track ", MUTED, BG);
            let rename = Target::Act(Act::RenameTrack);
            x = p.button(x, r.y, &fit(&inst.name, 12), c, BG, rename) + 1;
            let off = rows
                .get(app.row)
                .is_some_and(|row| row.mutes.contains(&inst.name));
            let label = if off {
                " Turn on in this section "
            } else {
                " Turn off in this section "
            };
            x = p.button(x, r.y, label, TEXT, RAISED, Target::Act(Act::MuteHere)) + 1;
            x = p.button(
                x,
                r.y,
                " Rename ",
                TEXT,
                RAISED,
                Target::Act(Act::RenameTrack),
            ) + 1;
            if x + 9 < right {
                p.button(
                    x,
                    r.y,
                    " Remove ",
                    WHITE,
                    (120, 44, 52),
                    Target::Act(Act::RemoveTrack),
                );
            }
        }
    }
}

fn detail_tabs(app: &App, p: &mut Painter, r: Rect) {
    p.fill(rect(r.x, r.y, r.width, 1), RAISED);
    let mut x = r.x + 1;
    for (view, label) in [
        (View::Notes, "  ♪ Notes  "),
        (View::Mixer, "  ≡ Mixer  "),
        (View::Instrument, "  ◉ Instrument  "),
        (View::Strip, "  ⧉ Strip  "),
        (View::Pads, "  ▦ Pads  "),
    ] {
        let (fg, bg) = if app.view == view {
            (BLACK, AMBER)
        } else {
            (TEXT, LINE)
        };
        x = p.button(x, r.y, label, fg, bg, Target::Tab(view)) + 1;
    }
    let what = match app.view {
        View::Notes => "write the notes of the selected block",
        View::Mixer => "set how loud each instrument is",
        View::Instrument => "shape the sound of the selected instrument",
        View::Strip => "equalise, compress and duck the selected instrument",
        View::Pads => "play the instruments by hand",
    };
    p.text_in(
        x + 1,
        r.y,
        r.x + r.width,
        what,
        Style::default().fg(col(MUTED)).bg(col(RAISED)),
    );
}

/// How dense a lane is, drawn in `width` characters.
fn thumbnail(lane: &Lane, width: usize) -> String {
    let steps: Vec<&Step> = lane.bars.iter().flatten().collect();
    if steps.is_empty() || width == 0 {
        return String::new();
    }
    (0..width)
        .map(|j| {
            let a = j * steps.len() / width;
            let b = ((j + 1) * steps.len() / width).max(a + 1).min(steps.len());
            let slice = &steps[a..b];
            let onsets = slice
                .iter()
                .filter(|s| !matches!(s.cell, Cell::Rest | Cell::Hold))
                .count();
            if onsets * 2 > slice.len() {
                '█'
            } else if onsets > 0 {
                '▅'
            } else if slice.iter().any(|s| matches!(s.cell, Cell::Hold)) {
                '▂'
            } else {
                ' '
            }
        })
        .collect()
}

fn step_text(step: &Step) -> String {
    let mut s = match &step.cell {
        Cell::Rest => "·".to_string(),
        Cell::Hold => "─".to_string(),
        Cell::Hit => match step.vel {
            Some(v) if v >= 110 => "◆".to_string(),
            Some(v) if v < 80 => "○".to_string(),
            _ => "●".to_string(),
        },
        Cell::Notes(ps) => {
            let mut s = ps.first().map(|p| write::pitch(*p)).unwrap_or_default();
            if ps.len() > 1 {
                s.push('+');
            }
            s
        }
        Cell::Chord(None) => "@".to_string(),
        Cell::Chord(Some(name)) => format!("@{name}"),
    };
    if step.glide {
        s.insert(0, '~');
    }
    if step.ratchet > 1 {
        s.push('≡');
    }
    if step.chance < 100 {
        s.push('?');
    }
    s
}

// ── browser ──────────────────────────────────────────────────────────────

fn browser_panel(app: &App, p: &mut Painter, r: Rect) {
    p.fill(r, PANEL);
    if !app.browser_open {
        p.button(r.x, r.y, " ▸ ", AMBER, RAISED, Target::BrowserToggle);
        for (i, ch) in "SOUNDS".chars().enumerate() {
            p.text(r.x + 1, r.y + 2 + i as u16, &ch.to_string(), MUTED, PANEL);
        }
        p.hit(
            rect(r.x, r.y + 1, r.width, r.height.saturating_sub(1)),
            Target::BrowserToggle,
        );
        return;
    }
    p.hit(r, Target::Browser);
    let right = r.x + r.width - 1;
    p.fill(rect(r.x, r.y, r.width - 1, 1), RAISED);
    p.button(r.x, r.y, " ◂ ", AMBER, RAISED, Target::BrowserToggle);
    p.bold(r.x + 3, r.y, "SOUNDS", TEXT, RAISED);
    let count = format!("{} ", app.visible_sounds().len());
    p.text(
        right.saturating_sub(count.len() as u16),
        r.y,
        &count,
        MUTED,
        RAISED,
    );

    // Search box.
    let search = rect(r.x + 1, r.y + 1, r.width - 3, 1);
    let sbg = if p.hovered(search) { LINE } else { RAISED };
    p.fill(search, sbg);
    let shown = if app.filter.is_empty() {
        "/ search…".to_string()
    } else {
        format!("/ {}", app.filter)
    };
    p.text_in(
        search.x + 1,
        search.y,
        search.x + search.width,
        &shown,
        Style::default()
            .fg(col(if app.filter.is_empty() { MUTED } else { AMBER }))
            .bg(col(sbg)),
    );
    p.hit(search, Target::Search);
    if !app.filter.is_empty() {
        p.button(
            search.x + search.width - 3,
            search.y,
            " ✕ ",
            TEXT,
            LINE,
            Target::ClearSearch,
        );
    }

    // Actions on the picked sound.
    let x = r.x + 1;
    p.button(
        x,
        r.y + 2,
        " + Add as track ",
        BLACK,
        GREEN,
        Target::AddTrack,
    );

    enum Line {
        Role(Role, usize),
        Sound(usize),
        Samples(usize),
        Folder(usize, usize),
        Sample(usize),
        Hint(&'static str),
    }
    let lib = sounds::library();
    let visible = app.visible_sounds();
    let mut lines = Vec::new();
    for role in Role::ALL {
        let of_role: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|i| lib.get(*i).is_some_and(|s| s.role == role))
            .collect();
        if of_role.is_empty() {
            continue;
        }
        lines.push(Line::Role(role, of_role.len()));
        if !app.collapsed.contains(&role) {
            lines.extend(of_role.into_iter().map(Line::Sound));
        }
    }
    // Recordings found beside the song come first: they are the reason
    // someone put them there.
    let mut own: Vec<Line> = Vec::new();
    if app.samples.is_empty() {
        if app.filter.is_empty() {
            lines.push(Line::Samples(0));
            lines.push(Line::Hint("put .wav files beside"));
            lines.push(Line::Hint("the song, or run"));
            lines.push(Line::Hint("doinu packs get --starter"));
        }
    } else if app.filter.is_empty() {
        // Folders stay shut until clicked: there may be thousands of files.
        own.push(Line::Samples(app.samples.len()));
        for (f, (name, range)) in app.folders.iter().enumerate() {
            if app.samples_shut {
                break;
            }
            own.push(Line::Folder(f, range.len()));
            if app.open_folders.contains(name) {
                own.extend(range.clone().map(Line::Sample));
            }
        }
    } else {
        let found: Vec<usize> = visible
            .iter()
            .filter_map(|i| i.checked_sub(lib.len()))
            .collect();
        if !found.is_empty() {
            own.push(Line::Samples(found.len()));
            own.extend(found.into_iter().take(400).map(Line::Sample));
        }
    }
    lines.splice(0..0, own);
    let list = rect(r.x, r.y + 4, r.width - 1, r.height.saturating_sub(4));
    let max_scroll = lines.len().saturating_sub(usize::from(list.height));
    let scroll = app.browser_scroll.min(max_scroll);
    for (row, line) in lines
        .iter()
        .skip(scroll)
        .take(usize::from(list.height))
        .enumerate()
    {
        let y = list.y + row as u16;
        let line_rect = rect(list.x, y, list.width, 1);
        match line {
            Line::Role(role, n) => {
                let open = !app.collapsed.contains(role);
                let c = role_color(*role);
                let bg = if p.hovered(line_rect) { RAISED } else { PANEL };
                p.fill(line_rect, bg);
                let x = p.bold(list.x + 1, y, if open { "▾ " } else { "▸ " }, c, bg);
                let x = p.bold(x, y, &role.name().to_ascii_uppercase(), c, bg);
                p.text(x + 1, y, &n.to_string(), MUTED, bg);
                p.hit(line_rect, Target::BrowserRole(*role));
            }
            Line::Samples(n) => {
                let bg = if p.hovered(line_rect) { RAISED } else { PANEL };
                p.fill(line_rect, bg);
                let label = if app.samples_shut {
                    "▸ YOUR SAMPLES"
                } else {
                    "▾ YOUR SAMPLES"
                };
                let x = p.bold(list.x + 1, y, label, WHITE, bg);
                p.text(x + 1, y, &n.to_string(), MUTED, bg);
                p.hit(line_rect, Target::Samples);
            }
            Line::Folder(f, n) => {
                let Some((name, _)) = app.folders.get(*f) else {
                    continue;
                };
                let open = app.open_folders.contains(name);
                let bg = if p.hovered(line_rect) { RAISED } else { PANEL };
                p.fill(line_rect, bg);
                let shown = if name.is_empty() {
                    "beside the song"
                } else {
                    name.as_str()
                };
                let count = n.to_string();
                let room = usize::from(list.width).saturating_sub(count.len() + 6);
                let x = p.bold(list.x + 2, y, if open { "▾ " } else { "▸ " }, AMBER, bg);
                let x = p.text(x, y, &fit(shown, room), TEXT, bg);
                p.text(x + 1, y, &count, MUTED, bg);
                p.hit(line_rect, Target::Folder(*f));
            }
            Line::Hint(text) => {
                p.fill(line_rect, PANEL);
                p.text(list.x + 3, y, text, MUTED, PANEL);
            }
            Line::Sample(k) => {
                let index = lib.len() + k;
                let picked = index == app.browser_sound;
                let bg = if picked {
                    mix(PANEL, WHITE, 0.25)
                } else if p.hovered(line_rect) {
                    RAISED
                } else {
                    PANEL
                };
                p.fill(line_rect, bg);
                p.text(list.x + 3, y, if picked { "♪" } else { "≈" }, AMBER, bg);
                let full = app.samples.get(*k).map_or("", String::as_str);
                // Inside its folder a file needs only its own name.
                let name = if app.filter.is_empty() {
                    full.rsplit('/').next().unwrap_or(full)
                } else {
                    full
                };
                // The end of a path says more than its start.
                let room = usize::from(list.width.saturating_sub(5));
                let chars: Vec<char> = name.chars().collect();
                let shown: String = if chars.len() > room {
                    std::iter::once('…')
                        .chain(chars[chars.len() + 1 - room..].iter().copied())
                        .collect()
                } else {
                    name.to_string()
                };
                p.text(list.x + 4, y, &shown, if picked { WHITE } else { TEXT }, bg);
                p.hit(line_rect, Target::Sound(index));
            }
            Line::Sound(i) => {
                let Some(sound) = lib.get(*i) else {
                    continue;
                };
                let picked = *i == app.browser_sound;
                let c = role_color(sound.role);
                let bg = if picked {
                    mix(PANEL, c, 0.3)
                } else if p.hovered(line_rect) {
                    RAISED
                } else {
                    PANEL
                };
                p.fill(line_rect, bg);
                p.text(list.x + 2, y, if picked { "♪" } else { "·" }, c, bg);
                let fg = if picked { WHITE } else { TEXT };
                p.text_in(
                    list.x + 4,
                    y,
                    list.x + list.width,
                    sound.name,
                    Style::default().fg(col(fg)).bg(col(bg)),
                );
                p.hit(line_rect, Target::Sound(*i));
            }
        }
    }
    // Scroll bar.
    if max_scroll > 0 && list.height > 0 {
        let at = scroll * usize::from(list.height - 1) / max_scroll;
        for j in 0..list.height {
            let c = if usize::from(j) == at { AMBER } else { RAISED };
            p.text(right, list.y + j, "▐", c, PANEL);
        }
        p.hit(
            rect(right, list.y, 1, list.height),
            Target::BrowserScroll(max_scroll),
        );
    }
}

// ── notes ────────────────────────────────────────────────────────────────

/// Where a lane's steps fall on screen.
struct Grid {
    x0: u16,
    bar_w: u16,
    first_bar: usize,
    visible: usize,
}

impl Grid {
    /// Columns of step `si` of `steps` in visible bar slot `b`.
    fn span(&self, b: usize, si: usize, steps: usize) -> (u16, u16) {
        let x0 = self.x0 + b as u16 * (self.bar_w + 1);
        let xa = x0 + (si * usize::from(self.bar_w) / steps) as u16;
        let xb = x0 + ((si + 1) * usize::from(self.bar_w) / steps) as u16;
        (xa, xb.saturating_sub(xa).max(1))
    }
}

/// How brightly a step glows: 1 under the playhead, fading behind it.
fn trail(play: Option<f32>, position: f32, length: f32) -> f32 {
    let Some(play) = play else {
        return 0.0;
    };
    let behind = (play - position).rem_euclid(length);
    (1.0 - behind / 1.5).max(0.0)
}

const NAME_W: u16 = 14;

fn notes(app: &App, p: &mut Painter, r: Rect, rows: &[SongRow]) {
    let song = &app.song;
    if r.height < 6 {
        return;
    }
    // Pattern tabs.
    let mut x = p.text(r.x + 1, r.y, "pattern ", MUTED, PANEL);
    let tab_first = app.pattern.saturating_sub(4);
    for (i, pat) in song.patterns.iter().enumerate().skip(tab_first) {
        if x + pat.name.len() as u16 + 18 > r.x + r.width {
            p.text(x, r.y, "…", MUTED, PANEL);
            break;
        }
        let (fg, bg) = if i == app.pattern {
            (BLACK, TEXT)
        } else {
            (TEXT, RAISED)
        };
        x = p.button(
            x,
            r.y,
            &format!(" {} ", pat.name),
            fg,
            bg,
            Target::PatternTab(i),
        ) + 1;
    }
    p.button(x, r.y, " + New pattern ", BLACK, GREEN, Target::AddPattern);

    let track_name = song.insts.get(app.track).map_or("", |i| i.name.as_str());
    let section = rows.get(app.row).map_or("", |x| x.name.as_str());
    let Some(pat) = song.patterns.get(app.pattern) else {
        p.text(
            r.x + 2,
            r.y + 2,
            "Nothing to edit yet. Click an empty slot in the song above to write its first block.",
            AMBER,
            PANEL,
        );
        return;
    };
    // An empty slot is selected: offer to fill it.
    if edit::clip_at(song, app.row, app.track).is_none() && !track_name.is_empty() && !app.editing {
        let y = r.y + 2;
        let x = p.text(
            r.x + 2,
            y,
            &format!("`{track_name}` does not play in `{section}` yet."),
            TEXT,
            PANEL,
        );
        let pulse = 0.5 + 0.5 * (p.t * 3.0).sin();
        p.button(
            x + 2,
            y,
            "  + Write a block here  ",
            BLACK,
            mix(GREEN, WHITE, pulse * 0.3),
            Target::Act(Act::CreateClip),
        );
        p.text(
            r.x + 2,
            y + 2,
            "Or pick another block above, or a pattern in the row of tabs.",
            MUTED,
            PANEL,
        );
        return;
    }

    let bpb = song.beats_per_bar.max(1) as u16;
    let grid_w = r.width.saturating_sub(NAME_W + 1);
    let bar_w = [12u16, 8, 4, 2]
        .into_iter()
        .map(|k| bpb * k)
        .find(|w| *w < grid_w)
        .unwrap_or(bpb * 2);
    let visible = usize::from((grid_w / (bar_w + 1)).max(1));
    app.visible_bars.set(visible);
    let grid = Grid {
        x0: r.x + NAME_W,
        bar_w,
        first_bar: app.scroll_x.min(pat.bars().saturating_sub(1)),
        visible,
    };

    // Ruler.
    let ruler_y = r.y + 1;
    let used: Vec<&str> = rows
        .iter()
        .filter(|x| x.patterns.contains(&pat.name))
        .map(|x| x.name.as_str())
        .collect();
    p.text(
        r.x + 1,
        ruler_y,
        &fit(
            &format!(
                "{} bar{}",
                pat.bars(),
                if pat.bars() == 1 { "" } else { "s" }
            ),
            12,
        ),
        MUTED,
        PANEL,
    );
    for b in 0..visible {
        let bar = grid.first_bar + b;
        if bar >= pat.bars() {
            break;
        }
        for beat in 0..bpb {
            let x = grid.x0 + b as u16 * (bar_w + 1) + beat * bar_w / bpb;
            let label = if beat == 0 {
                format!("bar {}", bar + 1)
            } else {
                format!("{}", beat + 1)
            };
            p.text(
                x,
                ruler_y,
                &label,
                if beat == 0 { AMBER } else { MUTED },
                PANEL,
            );
        }
    }
    if grid.first_bar > 0 {
        p.text(grid.x0 - 2, ruler_y, "◂", AMBER, PANEL);
    }
    if grid.first_bar + visible < pat.bars() {
        p.text(r.x + r.width - 1, ruler_y, "▸", AMBER, PANEL);
    }

    let toolbar_h: u16 = if r.height >= 18 { 3 } else { 2 };
    let body_h = r.height.saturating_sub(2 + toolbar_h);
    let playing_here = app.playing
        && rows
            .get(app.play_row)
            .is_some_and(|x| x.patterns.contains(&pat.name));
    let current = pat.lanes.get(app.cursor.lane);
    let pitched = current.is_some_and(|l| !app.lane_is_drum_at(l));
    // Lanes get what the piano roll does not need.
    let roll_min: u16 = if pitched && body_h >= 14 { 9 } else { 0 };
    let lanes_max = usize::from(body_h.saturating_sub(roll_min).max(1));
    let lane_count = pat.lanes.len().min(lanes_max);
    let lane_first = if app.cursor.lane >= lane_count {
        app.cursor.lane + 1 - lane_count
    } else {
        0
    };

    for (li, lane) in pat
        .lanes
        .iter()
        .enumerate()
        .skip(lane_first)
        .take(lane_count)
    {
        let y = r.y + 2 + (li - lane_first) as u16;
        lane_row(app, p, r, &grid, li, lane, y, playing_here);
    }

    let roll_y = r.y + 2 + lane_count as u16 + 1;
    let roll_h = (r.y + r.height).saturating_sub(roll_y + toolbar_h);
    // With room to spare, a pitched line gets a piano under its roll.
    let keys_h: u16 = if pitched && roll_h >= 13 { 4 } else { 0 };
    if keys_h > 0
        && let Some(track) = current.and_then(|l| song.inst(&l.inst))
    {
        keyboard(
            app,
            p,
            rect(r.x + 1, roll_y + roll_h - keys_h, r.width - 2, keys_h),
            track,
        );
    }
    let roll_h = roll_h - keys_h - u16::from(keys_h > 0);
    if let Some(lane) = current.filter(|_| pitched && roll_h >= 6) {
        piano_roll(
            app,
            p,
            rect(r.x, roll_y, r.width, roll_h),
            &grid,
            lane,
            playing_here,
        );
    } else if !pitched && roll_h >= 2 {
        p.text(r.x + 2, roll_y, "Drums: click a step to add or remove a hit. Scroll over a hit to make it louder or softer.", MUTED, PANEL);
    }
    let _ = used;
    step_toolbar(
        app,
        p,
        rect(r.x, r.y + r.height - toolbar_h, r.width, toolbar_h),
        pat.lanes.iter().any(|l| l.inst == track_name),
        track_name,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "one row of a table; the arguments are its coordinates"
)]
fn lane_row(
    app: &App,
    p: &mut Painter,
    r: Rect,
    grid: &Grid,
    li: usize,
    lane: &Lane,
    y: u16,
    playing_here: bool,
) {
    let song = &app.song;
    let bpb = song.beats_per_bar.max(1) as usize;
    let track = song.inst(&lane.inst);
    let c = track.map_or(MUTED, track_color);
    let current = li == app.cursor.lane;
    let name_rect = rect(r.x, y, NAME_W - 1, 1);
    let nbg = if current {
        mix(PANEL, c, 0.35)
    } else if p.hovered(name_rect) {
        RAISED
    } else {
        PANEL
    };
    p.fill(name_rect, nbg);
    let level = track.map_or(0.0, |t| meter_pos(app.meters[t]));
    p.text(
        r.x + 1,
        y,
        "●",
        mix(mix(PANEL, c, 0.6), WHITE, level * 0.8),
        nbg,
    );
    p.bold(
        r.x + 3,
        y,
        &fit(&lane.inst, usize::from(NAME_W - 5)),
        if current { WHITE } else { c },
        nbg,
    );
    p.hit(name_rect, Target::LaneName(li));

    let lane_bars = lane.bars.len().max(1) as f32;
    let play = playing_here.then_some((app.play_beat / bpb as f32) % lane_bars);
    for b in 0..grid.visible {
        let bar_i = grid.first_bar + b;
        let Some(bar) = lane.bars.get(bar_i) else {
            if b == 0 || bar_i == lane.bars.len() {
                let (x, _) = grid.span(b, 0, 1);
                p.text(x + 1, y, "↻ repeats", MUTED, PANEL);
            }
            continue;
        };
        let steps = bar.len().max(1);
        for (si, step) in bar.iter().enumerate() {
            let (xa, w) = grid.span(b, si, steps);
            let cell = rect(xa, y, w, 1);
            let beat = si * bpb / steps;
            let sounding = !matches!(step.cell, Cell::Rest);
            let onset = !matches!(step.cell, Cell::Rest | Cell::Hold);
            let vel = f32::from(step.vel.unwrap_or(100)) / 127.0;
            let mut bg = if beat % 2 == 0 {
                (28, 28, 37)
            } else {
                (21, 21, 28)
            };
            if sounding {
                bg = mix(bg, c, if onset { 0.22 + 0.3 * vel } else { 0.16 });
            }
            let mut fg = if onset {
                mix(c, WHITE, 0.3 + 0.5 * vel)
            } else if sounding {
                mix(PANEL, c, 0.8)
            } else {
                LINE
            };
            if step.chance < 100 {
                fg = mix(fg, bg, 0.4);
            }
            // The playhead leaves a fading trail; hits flare as it passes.
            let glow = trail(play, bar_i as f32 + si as f32 / steps as f32, lane_bars);
            if glow > 0.0 {
                bg = mix(
                    bg,
                    if onset { mix(c, WHITE, 0.6) } else { WHITE },
                    glow * if onset { 0.9 } else { 0.22 },
                );
                if onset && glow > 0.5 {
                    fg = BLACK;
                }
            }
            if current && app.editing && app.cursor.bar == bar_i && app.cursor.step == si {
                bg = mix(AMBER, WHITE, 0.15 + 0.15 * (p.t * 5.0).sin());
                fg = BLACK;
            } else if p.hovered(cell) {
                bg = mix(bg, WHITE, 0.18);
            }
            p.fill(cell, bg);
            let body = if matches!(step.cell, Cell::Hold) {
                "─".repeat(usize::from(w))
            } else {
                step_text(step)
            };
            let style = Style::default()
                .fg(col(fg))
                .bg(col(bg))
                .add_modifier(if onset {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                });
            p.text_in(xa, y, xa + w, &body, style);
            p.hit(
                cell,
                Target::Step {
                    lane: li,
                    bar: bar_i,
                    step: si,
                },
            );
        }
    }
}

/// The rows a step lights up in the piano roll.
fn roll_rows(step: &Step, rows: &[RollPitch]) -> Vec<usize> {
    let find = |want: RollPitch| rows.iter().position(|r| *r == want);
    match &step.cell {
        Cell::Hit => find(RollPitch::Tone(1)).into_iter().collect(),
        Cell::Chord(None) => find(RollPitch::Chord).into_iter().collect(),
        Cell::Notes(ps) => ps
            .iter()
            .filter_map(|pitch| match *pitch {
                Pitch::Degree {
                    degree,
                    alter: 0,
                    octave,
                } => find(RollPitch::Degree { degree, octave }),
                Pitch::Tone { index, .. } => find(RollPitch::Tone(index)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A grid of pitches against steps for the selected lane: click to place a
/// note. The top rows are scale degrees, the bottom ones follow the chord.
fn piano_roll(app: &App, p: &mut Painter, r: Rect, grid: &Grid, lane: &Lane, playing_here: bool) {
    let song = &app.song;
    let key = &song.key;
    let n = key.scale.len().max(1) as i32;
    let bpb = song.beats_per_bar.max(1) as usize;
    let c = song.inst(&lane.inst).map_or(MUTED, track_color);

    // Chord rows at the bottom, scale degrees above, centred on the home octave.
    let chord_rows: u16 = if r.height >= 13 { 5 } else { 0 };
    let degree_rows = i32::from(r.height - chord_rows - u16::from(chord_rows > 0));
    let low = -((degree_rows - n).max(0) / 2);
    let mut rows: Vec<RollPitch> = (low..low + degree_rows)
        .rev()
        .map(|pos| RollPitch::Degree {
            degree: pos.rem_euclid(n) + 1,
            octave: pos.div_euclid(n),
        })
        .collect();
    if chord_rows > 0 {
        rows.extend([
            RollPitch::Chord,
            RollPitch::Tone(4),
            RollPitch::Tone(3),
            RollPitch::Tone(2),
            RollPitch::Tone(1),
        ]);
    }

    // Which rows sound at each step, holds included.
    let lane_bars = lane.bars.len().max(1) as f32;
    let play = playing_here.then_some((app.play_beat / bpb as f32) % lane_bars);
    let mut carried: Vec<usize> = Vec::new();
    let mut lit: Vec<Vec<Vec<(usize, bool)>>> = Vec::new();
    for bar in &lane.bars {
        let mut per_bar = Vec::new();
        for step in bar {
            let here: Vec<(usize, bool)> = match step.cell {
                Cell::Rest => {
                    carried.clear();
                    Vec::new()
                }
                Cell::Hold => carried.iter().map(|row| (*row, false)).collect(),
                _ => {
                    carried = roll_rows(step, &rows);
                    carried.iter().map(|row| (*row, true)).collect()
                }
            };
            per_bar.push(here);
        }
        lit.push(per_bar);
    }

    for (ri, row) in rows.iter().enumerate() {
        let y = r.y + ri as u16 + u16::from(chord_rows > 0 && ri >= rows.len() - 5);
        let (label, home) = match *row {
            RollPitch::Degree { degree, octave } => {
                let marks = if octave >= 0 {
                    "'".repeat(octave as usize)
                } else {
                    ",".repeat((-octave) as usize)
                };
                let name = pc_name(key.root + key.degree(degree));
                (format!("{degree}{marks:<2} {name}"), degree == 1)
            }
            RollPitch::Tone(1) => ("@1 root".to_string(), true),
            RollPitch::Tone(2) => ("@2 third".to_string(), false),
            RollPitch::Tone(3) => ("@3 fifth".to_string(), false),
            RollPitch::Tone(_) => ("@4 seventh".to_string(), false),
            RollPitch::Chord => ("@  chord".to_string(), false),
        };
        let chordal = !matches!(row, RollPitch::Degree { .. });
        let label_fg = if home {
            AMBER
        } else if chordal {
            GREEN
        } else {
            MUTED
        };
        p.text(
            r.x + 1,
            y,
            &fit(&label, usize::from(NAME_W - 2)),
            label_fg,
            PANEL,
        );
        for b in 0..grid.visible {
            let bar_i = grid.first_bar + b;
            let Some(bar) = lane.bars.get(bar_i) else {
                continue;
            };
            let steps = bar.len().max(1);
            for (si, here) in lit[bar_i].iter().enumerate() {
                let (xa, w) = grid.span(b, si, steps);
                let cell = rect(xa, y, w, 1);
                let beat = si * bpb / steps;
                let mut bg = if beat % 2 == 0 {
                    (26, 26, 34)
                } else {
                    (19, 19, 26)
                };
                if home {
                    bg = mix(bg, AMBER, 0.06);
                }
                let state = here
                    .iter()
                    .find(|(row, _)| *row == ri)
                    .map(|(_, onset)| *onset);
                let glow = trail(play, bar_i as f32 + si as f32 / steps as f32, lane_bars);
                let mut glyph = " ".to_string();
                let mut fg = c;
                match state {
                    Some(true) => {
                        bg = mix(c, WHITE, 0.1 + glow * 0.7);
                        fg = BLACK;
                        glyph = format!("▎{}", " ".repeat(usize::from(w.saturating_sub(1))));
                    }
                    Some(false) => bg = mix(bg, c, 0.5 + glow * 0.4),
                    None => {
                        if glow > 0.0 {
                            bg = mix(bg, WHITE, glow * 0.12);
                        }
                        if app.editing && app.cursor.bar == bar_i && app.cursor.step == si {
                            bg = mix(bg, AMBER, 0.22);
                        }
                    }
                }
                if p.hovered(cell) {
                    bg = mix(bg, WHITE, 0.25);
                    if state.is_none() {
                        glyph = "+".to_string();
                        fg = WHITE;
                    }
                }
                p.fill(cell, bg);
                p.text_in(
                    xa,
                    y,
                    xa + w,
                    &glyph,
                    Style::default().fg(col(fg)).bg(col(bg)),
                );
                p.hit(
                    cell,
                    Target::Roll {
                        pitch: *row,
                        bar: bar_i,
                        step: si,
                    },
                );
            }
        }
    }
    if chord_rows > 0 {
        let y = r.y + rows.len() as u16 - 5;
        p.text(r.x + 1, y, "chord tones", GREEN, PANEL);
        p.text(grid.x0, y, "these rows move with the chords, so they always fit — click any square to place a note, again to remove it", MUTED, PANEL);
    }
}

fn step_toolbar(app: &App, p: &mut Painter, r: Rect, has_lane: bool, track_name: &str) {
    p.fill(r, BG);
    let c = app.cursor;
    let step = app
        .song
        .patterns
        .get(app.pattern)
        .and_then(|pat| pat.lanes.get(c.lane))
        .and_then(|l| l.bars.get(c.bar))
        .and_then(|b| b.get(c.step));
    let mut x = r.x + 1;
    if let Some(step) = step {
        x = p.text(
            x,
            r.y,
            &format!("Step {}.{} ", c.bar + 1, c.step + 1),
            MUTED,
            BG,
        );
        x = p.bold(x, r.y, &format!(" {} ", write::step(step)), BLACK, AMBER) + 2;
        let fields = [
            (
                StepField::Velocity,
                "Loudness ",
                step.vel.map_or("normal".to_string(), |v| v.to_string()),
            ),
            (
                StepField::Nudge,
                "Timing ",
                match step.nudge {
                    0 => "on grid".to_string(),
                    n if n < 0 => format!("{}% early", -i16::from(n)),
                    n => format!("{n}% late"),
                },
            ),
            (StepField::Chance, "Chance ", format!("{}%", step.chance)),
            (StepField::Ratchet, "Repeats ", format!("×{}", step.ratchet)),
        ];
        for (field, label, value) in fields {
            let need = (label.len() + value.chars().count() + 10) as u16;
            if x + need + 13 > r.x + r.width {
                continue;
            }
            x = p.text(x, r.y, label, MUTED, BG);
            let target = Target::Field(field);
            x = p.button(
                x,
                r.y,
                " ◂ ",
                TEXT,
                RAISED,
                Target::Nudge(Box::new(target.clone()), -1),
            );
            x = p.button(x, r.y, &format!(" {value} "), TEXT, BG, target.clone());
            x = p.button(
                x,
                r.y,
                " ▸ ",
                TEXT,
                RAISED,
                Target::Nudge(Box::new(target), 1),
            ) + 2;
        }
        let (gfg, gbg) = if step.glide {
            (BLACK, AMBER)
        } else {
            (TEXT, RAISED)
        };
        p.button(
            x,
            r.y,
            if step.glide {
                " Slide: on "
            } else {
                " Slide: off "
            },
            gfg,
            gbg,
            Target::Field(StepField::Glide),
        );
    }
    let y = r.y + 1;
    let mut x = r.x + 1;
    x = p.button(x, y, " Hold _ ", TEXT, RAISED, Target::Act(Act::Hold)) + 1;
    x = p.button(x, y, " Silence . ", TEXT, RAISED, Target::Act(Act::Rest)) + 1;
    x = p.button(x, y, " Chord @ ", TEXT, RAISED, Target::Act(Act::Chord)) + 2;
    x = p.button(x, y, " + Bar ", TEXT, RAISED, Target::AddBar) + 1;
    x = p.button(x, y, " − Bar ", TEXT, RAISED, Target::DropBar) + 2;
    if let Some(n) = app.grid_steps() {
        let value = if n % 3 == 0 {
            format!("{n} triplet")
        } else {
            n.to_string()
        };
        x = stepper_on(p, x, y, "Grid ", &value, AMBER, &Target::Grid, BG) + 2;
    }
    if !has_lane && !track_name.is_empty() {
        p.button(
            x,
            y,
            &format!(" + Add {track_name} to this pattern "),
            BLACK,
            GREEN,
            Target::AddLane,
        );
    }
    if r.height >= 3 && has_lane {
        let y = r.y + 2;
        let mut x = p.text(r.x + 1, y, "Whole line ", MUTED, BG);
        for (tool, label) in edit::LaneTool::ALL {
            if x + label.chars().count() as u16 + 1 > r.x + r.width {
                break;
            }
            x = p.button(x, y, label, TEXT, RAISED, Target::Act(Act::Lane(tool))) + 1;
        }
    }
}

// ── mixer ────────────────────────────────────────────────────────────────

fn mixer(app: &App, p: &mut Painter, r: Rect, cols: Cols) {
    const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    let song = &app.song;
    if r.height < 6 {
        return;
    }
    p.text(r.x + 1, r.y + 1, "Drag a fader", TEXT, PANEL);
    p.text(r.x + 1, r.y + 2, "up or down,", TEXT, PANEL);
    p.text(r.x + 1, r.y + 3, "or scroll it.", TEXT, PANEL);
    p.text(r.x + 1, r.y + 5, "Click twice", MUTED, PANEL);
    p.text(r.x + 1, r.y + 6, "for 0 dB.", MUTED, PANEL);
    let fader_h = r.height - 3;
    for t in cols.tracks(song.insts.len()) {
        let c = track_color(t);
        let x = cols.x(t);
        let w = cols.width - 1;
        let level = song.insts[t].opt("level").unwrap_or(0.0);
        let muted = app.is_muted(t);
        let selected = t == app.track;
        let strip_bg = if selected { mix(PANEL, c, 0.12) } else { PANEL };
        p.fill(rect(x, r.y, w, r.height), strip_bg);
        let fader = rect(x, r.y, w, fader_h);
        let hover = p.hovered(fader);
        let knob_row = ((1.0 - ((level + 30.0) / 36.0).clamp(0.0, 1.0)) * f32::from(fader_h - 1))
            .round() as u16;
        let meter = meter_pos(app.meters[t]) * f32::from(fader_h);
        let hold = (meter_pos(app.holds[t]) * f32::from(fader_h)) as u16;
        for j in 0..fader_h {
            let y = r.y + j;
            let from_bottom = f32::from(fader_h - 1 - j);
            let frac = (meter - from_bottom).clamp(0.0, 1.0);
            let glyph = BLOCKS[(frac * 8.0).round() as usize];
            let mc = if muted {
                LINE
            } else {
                level_color((from_bottom + 1.0) / f32::from(fader_h))
            };
            for k in 1..4 {
                p.text(x + k, y, glyph, mc, RAISED);
            }
            if hold > 0 && fader_h - j == hold && frac < 0.1 {
                p.text(x + 1, y, "▔▔▔", mc, RAISED);
            }
            if j == knob_row {
                p.bold(x + 5, y, "━━━━", if hover { WHITE } else { c }, strip_bg);
            } else {
                p.text(
                    x + 6,
                    y,
                    "┃",
                    if j > knob_row {
                        mix(strip_bg, c, 0.6)
                    } else {
                        LINE
                    },
                    strip_bg,
                );
            }
        }
        p.hit(fader, Target::Fader(t));
        let y = r.y + fader_h;
        p.bold(
            x + 1,
            y,
            &fit(&song.insts[t].name, usize::from(w - 2)),
            c,
            strip_bg,
        );
        p.text(
            x + 1,
            y + 1,
            &format!("{level:+.0} dB"),
            if level == 0.0 { MUTED } else { TEXT },
            strip_bg,
        );
        p.hit(rect(x, y, w, 1), Target::Track(t));
        p.hit(rect(x, y + 1, w, 1), Target::LevelReset(t));
        let (mfg, mbg) = if app.solo.is_none() && app.mutes & (1 << t) != 0 {
            (WHITE, RED)
        } else {
            (TEXT, RAISED)
        };
        let bx = p.button(x + 1, y + 2, " Mute ", mfg, mbg, Target::Mute(t)) + 1;
        if bx + 6 <= x + w {
            let (sfg, sbg) = if app.solo == Some(t) {
                (BLACK, AMBER)
            } else {
                (TEXT, RAISED)
            };
            p.button(bx, y + 2, " Solo ", sfg, sbg, Target::Solo(t));
        }
    }
}

// ── instrument ───────────────────────────────────────────────────────────

fn instrument(app: &App, p: &mut Painter, r: Rect) {
    let Some(inst) = app.song.insts.get(app.track) else {
        p.text(
            r.x + 2,
            r.y + 1,
            "No instrument selected. Click a column in the song above.",
            AMBER,
            PANEL,
        );
        return;
    };
    if r.height < 4 {
        return;
    }
    let c = track_color(app.track);
    let mut x = p.bold(r.x + 1, r.y, &format!(" {} ", inst.name), BLACK, c) + 1;
    x = p.bold(x, r.y, &inst.sound, c, PANEL) + 1;
    if let Some(sound) = sounds::find(&inst.sound) {
        x = p.text_in(
            x,
            r.y,
            r.x + r.width.saturating_sub(34),
            &format!("— {}", sound.desc),
            Style::default().fg(col(MUTED)).bg(col(PANEL)),
        );
    }
    if let Some(picked) = app.sound_name(app.browser_sound) {
        let label = format!(" ⇄ Change sound to {} ", fit(&picked, 24));
        let bx = (r.x + r.width).saturating_sub(label.chars().count() as u16 + 1);
        if bx > x + 1 {
            p.button(bx, r.y, &label, BLACK, AMBER, Target::SwapSound);
        }
    }

    // A recording shows its shape, the part that plays, and its slices.
    let mut top = r.y + 2;
    if let Some(crate::synth::Patch::Sample(sp)) = sounds::find(&inst.sound).map(|s| &s.patch)
        && r.height >= 11
        && r.width > 20
    {
        const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
        let wave = rect(r.x + 1, r.y + 1, r.width - 2, 3);
        p.fill(wave, BG);
        let frames = sp.data.l.len();
        let start = inst.opt("start").unwrap_or(0.0);
        let end = inst.opt("end").unwrap_or(1.0).max(start);
        let cells = usize::from(wave.width);
        let mut cut = sp.clone();
        for (k, v) in &inst.opts {
            if matches!(k.as_str(), "start" | "end" | "slices" | "hits") {
                cut.set(k, *v);
            }
        }
        let cuts = cut.cuts();
        let slices = cuts.len();
        // Which slice the playing step is on, to light it.
        for cx in 0..cells {
            let (a, b) = (
                cx * frames / cells,
                ((cx + 1) * frames / cells).max(cx * frames / cells + 1),
            );
            let stride = ((b - a) / 48).max(1);
            let peak = (a..b.min(frames))
                .step_by(stride)
                .map(|i| sp.data.l[i].abs().max(sp.data.r[i].abs()))
                .fold(0.0f32, f32::max);
            let at = cx as f32 / cells as f32;
            let inside = at >= start && at < end;
            let frame = at as f64 * frames as f64;
            let slice = cuts
                .iter()
                .position(|(lo, hi)| frame >= *lo && frame < *hi)
                .unwrap_or(0);
            let fg = if !inside {
                LINE
            } else if slices > 1 {
                mix(c, PALETTE[slice % 12], 0.6)
            } else {
                c
            };
            let eighths = (peak.sqrt().min(1.0) * 24.0).round() as usize;
            for row in 0..3 {
                let fill = eighths.saturating_sub((2 - row) * 8).min(8);
                let glyph = if fill == 0 && row == 2 {
                    "▁"
                } else {
                    BLOCKS[fill]
                };
                p.text(wave.x + cx as u16, wave.y + row as u16, glyph, fg, BG);
            }
        }
        let fitted = inst.opt("bars").filter(|b| *b > 0.0);
        let caption = format!(
            "{:.2} s · plays {:.0}–{:.0}%{}{}",
            sp.data.seconds(),
            start * 100.0,
            end * 100.0,
            if slices > 1 {
                format!(" · {slices} slices: write 1 to {slices} in its lane")
            } else {
                String::new()
            },
            fitted.map_or(String::new(), |b| format!(
                " · stretched to {} bars of the song",
                write::number(b)
            )),
        );
        p.text_in(
            wave.x,
            wave.y + 3,
            r.x + r.width,
            &caption,
            Style::default().fg(col(MUTED)).bg(col(PANEL)),
        );
        top = wave.y + 5;
    }
    let knobs: Vec<_> = (app.knobs().into_iter())
        .filter(|k| !sounds::STRIP_KNOBS.contains(&k.0))
        .collect();
    knob_columns(
        app,
        p,
        rect(r.x, top, r.width, (r.y + r.height).saturating_sub(top)),
        &knobs,
    );
}

/// Sliders laid out column by column.
fn knob_columns(
    app: &App,
    p: &mut Painter,
    r: Rect,
    knobs: &[(&'static str, f32, f32, f32, &'static str)],
) {
    let Some(inst) = app.song.insts.get(app.track) else {
        return;
    };
    let c = track_color(app.track);
    let top = r.y;
    let rows = usize::from((r.y + r.height).saturating_sub(top)).max(1);
    let cols = knobs.len().div_ceil(rows.max(1)).max(1);
    let kw = (r.width / cols as u16).clamp(28, 64);
    let slider_w: u16 = if kw >= 44 { 16 } else { 10 };
    for (i, (name, value, min, max, help)) in knobs.iter().enumerate() {
        // Column by column, so related knobs stay together.
        let (cx, cy) = (i / rows, i % rows);
        let x = r.x + cx as u16 * kw + 1;
        if x + kw > r.x + r.width + 1 {
            break;
        }
        let y = top + cy as u16;
        let set = inst.opt(name).is_some();
        let name_at = rect(x, y, 9, 1);
        let name_bg = if p.hovered(name_at) { RAISED } else { PANEL };
        p.text(
            x,
            y,
            &format!("{name:<9}"),
            if set { WHITE } else { TEXT },
            name_bg,
        );
        p.hit(name_at, Target::KnobName(name));
        let bar = rect(x + 9, y, slider_w, 1);
        let t = super::knob_place(name, *value, *min, *max);
        let at = (t * f32::from(bar.width - 1)).round() as u16;
        let hover = p.hovered(bar);
        for j in 0..bar.width {
            let (glyph, fg) = if j == at {
                ("●", if hover { WHITE } else { c })
            } else if j < at {
                ("━", if set { c } else { mix(PANEL, c, 0.6) })
            } else {
                ("─", LINE)
            };
            p.text(bar.x + j, y, glyph, fg, if hover { RAISED } else { PANEL });
        }
        p.hit(
            bar,
            Target::Knob {
                name,
                min: *min,
                max: *max,
            },
        );
        let end = x + kw - 1;
        let at = bar.x + bar.width + 1;
        let motion = app.motion(name).map(|s| format!("∿{s}"));
        let (shown, fg) = match &motion {
            Some(m) => (fit(m, usize::from(end.saturating_sub(at)).min(18)), MOTION),
            None => (
                fit(&write::number(*value), 6),
                if set { AMBER } else { MUTED },
            ),
        };
        let value_at = rect(at, y, (shown.chars().count() as u16).max(6), 1);
        let bg = if p.hovered(value_at) { RAISED } else { PANEL };
        let vx = p.text(at, y, &format!("{shown:<6}"), fg, bg);
        p.hit(value_at, Target::Motion(name));
        if vx + 6 < end && motion.is_none() {
            p.text_in(
                vx + 1,
                y,
                end,
                help,
                Style::default().fg(col(MUTED)).bg(col(PANEL)),
            );
        }
    }
}

// ── strip ────────────────────────────────────────────────────────────────

/// The channel strip of one instrument: filters, equaliser with its curve,
/// compressor with its meter, and what ducks it.
fn strip(app: &App, p: &mut Painter, r: Rect) {
    const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    /// dB from the middle of the picture to its edge.
    const REACH: f32 = 18.0;
    let Some(inst) = app.song.insts.get(app.track) else {
        p.text(
            r.x + 2,
            r.y + 1,
            "No instrument selected. Click a column in the song above.",
            AMBER,
            PANEL,
        );
        return;
    };
    if r.height < 4 {
        return;
    }
    let c = track_color(app.track);
    let x = p.bold(r.x + 1, r.y, &format!(" {} ", inst.name), BLACK, c) + 1;
    let by = inst.duck_by.as_deref().unwrap_or("any kick");
    stepper(p, x, r.y, "ducked by ", by, TEXT, &Target::DuckBy);

    let mut top = r.y + 2;
    if r.height >= 14 && r.width >= 40 {
        let h: u16 = 6;
        let plot = rect(r.x + 1, r.y + 2, (r.width - 24).min(72), h);
        p.fill(plot, BG);
        let value = |k: &str| app.knob_value(k).unwrap_or(0.0);
        let eq = crate::strip::EqCfg {
            low: value("eqlow"),
            mid: value("eqmid"),
            mid_hz: value("eqfreq"),
            q: value("eqq"),
            high: value("eqhigh"),
        };
        let (locut, hicut) = (value("locut"), value("hicut"));
        for cx in 0..plot.width {
            let hz = 20.0 * 1000f32.powf(f32::from(cx) / f32::from(plot.width - 1));
            let mut db = eq.response(hz, 48_000.0);
            // Both filters fall 12 dB an octave past their corner.
            if locut > 0.0 {
                db -= 10.0 * (1.0 + (locut / hz).powi(4)).log10();
            }
            if hicut > 0.0 {
                db -= 10.0 * (1.0 + (hz / hicut).powi(4)).log10();
            }
            let level = ((db + REACH) / (2.0 * REACH)).clamp(0.0, 1.0) * f32::from(h);
            for j in 0..h {
                let fill = (level - f32::from(h - 1 - j)).clamp(0.0, 1.0);
                let glyph = BLOCKS[(fill * 8.0).round() as usize];
                let shade = 0.35 + 0.5 * f32::from(h - j) / f32::from(h);
                p.text(plot.x + cx, plot.y + j, glyph, mix(BG, c, shade), BG);
            }
        }
        for (hz, label) in [(100.0f32, "100"), (1000.0, "1k"), (10_000.0, "10k")] {
            let at = (hz / 20.0).ln() / 1000f32.ln() * f32::from(plot.width - 1);
            p.text(plot.x + at as u16, plot.y + h, label, MUTED, PANEL);
        }
        let mx = plot.x + plot.width + 2;
        let down = app.reduction;
        p.text(mx, plot.y, "compressor", TEXT, PANEL);
        for j in 0..10 {
            let lit = down > f32::from(j) * 2.0 + 0.2;
            p.text(
                mx + j,
                plot.y + 1,
                "▬",
                if lit { AMBER } else { LINE },
                PANEL,
            );
        }
        p.text(
            mx,
            plot.y + 2,
            &if value("comp") < 0.0 {
                format!("-{down:.1} dB")
            } else {
                "off: lower comp".to_string()
            },
            MUTED,
            PANEL,
        );
        top = plot.y + h + 2;
    }
    let knobs: Vec<_> = (sounds::STRIP_KNOBS.iter())
        .filter_map(|name| app.knobs().into_iter().find(|k| k.0 == *name))
        .collect();
    knob_columns(
        app,
        p,
        rect(r.x, top, r.width, (r.y + r.height).saturating_sub(top)),
        &knobs,
    );
}

// ── piano ────────────────────────────────────────────────────────────────

/// A piano keyboard for one instrument. Keys it is sounding light up in
/// its colour; the notes of the step under the cursor are outlined; dots
/// mark the notes of the song's key. Every key can be clicked.
fn keyboard(app: &App, p: &mut Painter, r: Rect, track: usize) {
    const WHITE_KEYS: [i32; 7] = [0, 2, 4, 5, 7, 9, 11];
    const BLACK_AFTER: [usize; 5] = [0, 1, 3, 4, 5];
    if r.height < 3 || r.width < 16 {
        return;
    }
    let kw: u16 = if r.width >= 21 * 3 { 3 } else { 2 };
    let octaves = i32::from((r.width / (7 * kw)).clamp(1, 7));
    let home = crate::compile::inst_octave(&app.song, track);
    // Middle of the keyboard on the instrument's own register.
    let low = (12 * (home + 1) - 12 * ((octaves - 1) / 2)).clamp(0, 120 - 12 * octaves);
    let width = octaves as u16 * 7 * kw;
    let x0 = r.x + (r.width - width) / 2;
    let c = track_color(track);
    let sounding = app.sounding(track);
    let marked = app.cursor_notes(track);
    let key = &app.song.key;
    let in_key = |pitch: i32| {
        (1..=key.scale.len() as i32)
            .any(|d| (key.root + key.degree(d)).rem_euclid(12) == pitch.rem_euclid(12))
    };
    let upper = r.height - (r.height / 3).max(1);
    let ivory: Rgb = (214, 212, 204);
    p.fill(rect(x0, r.y, width, r.height), ivory);
    for o in 0..octaves {
        for (i, semis) in WHITE_KEYS.iter().enumerate() {
            let pitch = low + 12 * o + semis;
            let x = x0 + (o as u16 * 7 + i as u16) * kw;
            let key_rect = rect(x, r.y, kw, r.height);
            let on = sounding.contains(&pitch);
            let mut bg = if on { mix(c, WHITE, 0.25) } else { ivory };
            if p.hovered(key_rect) && !on {
                bg = mix(bg, c, 0.25);
            }
            p.fill(key_rect, bg);
            for y in r.y..r.y + r.height {
                p.text(x, y, "▏", (120, 118, 112), bg);
            }
            let bottom = r.y + r.height - 1;
            let label = if on {
                pc_name(pitch).to_string()
            } else if *semis == 0 {
                format!("C{}", pitch / 12 - 1)
            } else if pitch.rem_euclid(12) == key.root.rem_euclid(12) {
                "◆".into()
            } else if in_key(pitch) {
                "·".into()
            } else {
                String::new()
            };
            let fg = if on {
                BLACK
            } else if *semis == 0 {
                (90, 88, 84)
            } else {
                (150, 110, 40)
            };
            let label: String = label.chars().take(usize::from(kw - 1).max(1)).collect();
            p.bold(
                x + u16::from(kw > 2 || label.chars().count() < 2),
                bottom,
                &label,
                fg,
                bg,
            );
            if marked.contains(&pitch) && !on && r.height > 1 {
                p.bold(x + kw / 2, bottom - 1, "▲", AMBER, bg);
            }
            p.hit(key_rect, Target::Key(pitch));
        }
        // Black keys sit over the joins, above the lower part of the whites.
        for (i, semis) in BLACK_AFTER.iter().map(|w| (*w, WHITE_KEYS[*w] + 1)) {
            let pitch = low + 12 * o + semis;
            let x = x0 + (o as u16 * 7 + i as u16 + 1) * kw - 1;
            let key_rect = rect(x, r.y, if kw > 2 { 2 } else { 1 }, upper);
            let on = sounding.contains(&pitch);
            let mut bg = if on { mix(c, WHITE, 0.1) } else { (16, 16, 22) };
            if p.hovered(key_rect) && !on {
                bg = mix(bg, c, 0.45);
            }
            p.fill(key_rect, bg);
            if marked.contains(&pitch) && !on {
                p.bold(x, r.y + upper - 1, "▲", AMBER, bg);
            } else if in_key(pitch) && !on {
                p.text(x, r.y + upper - 1, "·", (150, 110, 40), bg);
            }
            p.hit(key_rect, Target::Key(pitch));
        }
    }
    // What is sounding, spelled out beside the keys.
    let mut names: Vec<i32> = sounding.clone();
    names.sort_unstable();
    names.dedup();
    if !names.is_empty() && x0 > r.x + 9 {
        let text: Vec<String> = names.iter().map(|n| crate::theory::midi_name(*n)).collect();
        p.text_in(
            r.x + 1,
            r.y,
            x0 - 1,
            &text.join(" "),
            Style::default()
                .fg(col(c))
                .bg(col(PANEL))
                .add_modifier(Modifier::BOLD),
        );
    }
}

// ── pads ─────────────────────────────────────────────────────────────────

fn pads(app: &App, p: &mut Painter, r: Rect) {
    if r.height < 4 || r.width < 30 {
        return;
    }
    let (fg, bg) = if app.pad_rec {
        // The light blinks while it is armed.
        (
            WHITE,
            mix((120, 20, 30), RED, 0.5 + 0.5 * (p.t * 5.0).sin()),
        )
    } else {
        (TEXT, LINE)
    };
    let label = if app.pad_rec {
        "  ● Rec: on  "
    } else {
        "  ● Rec: off  "
    };
    let x = p.button(r.x + 1, r.y, label, fg, bg, Target::PadRecord) + 2;
    let hint = if app.pad_rec && !app.playing {
        "press Space to start the song, then play: hits snap to the grid"
    } else if app.pad_rec {
        "play: each hit lands on the nearest step of the playing section"
    } else {
        "click a pad or press its key · Enter arms recording · Esc leaves the pads"
    };
    p.text_in(
        x,
        r.y,
        r.x + r.width,
        hint,
        Style::default().fg(col(MUTED)).bg(col(PANEL)),
    );

    let n = app.song.insts.len().min(16);
    let rows = n.div_ceil(4).max(1) as u16;
    let pw = ((r.width - 2) / 4).min(34);
    let ph = ((r.height - 1) / rows).clamp(2, 5);
    let keys: Vec<char> = super::PAD_KEYS.chars().collect();
    for (i, inst) in app.song.insts.iter().take(16).enumerate() {
        let (cx, cy) = ((i % 4) as u16, (i / 4) as u16);
        let pad = rect(
            r.x + 1 + cx * pw,
            r.y + 1 + cy * ph,
            pw - 1,
            ph - u16::from(ph > 2),
        );
        if pad.y + pad.height > r.y + r.height {
            break;
        }
        let c = track_color(i);
        let struck = app
            .pad_hit
            .get(i)
            .copied()
            .flatten()
            .map_or(0.0, |at| (1.0 - at.elapsed().as_secs_f32() / 0.3).max(0.0));
        let level = app.meters.get(i).map_or(0.0, |m| meter_pos(*m));
        let hover = if p.hovered(pad) { 0.12 } else { 0.0 };
        let bg = mix(
            mix(PANEL, c, 0.22 + 0.45 * level + hover),
            WHITE,
            struck * 0.7,
        );
        p.fill(pad, bg);
        let key = keys.get(i).map_or(' ', |k| k.to_ascii_uppercase());
        let x = p.bold(
            pad.x + 1,
            pad.y,
            &format!(" {key} "),
            BLACK,
            mix(c, WHITE, 0.25),
        );
        p.text_in(
            x + 1,
            pad.y,
            pad.x + pad.width,
            &inst.name,
            Style::default()
                .fg(col(WHITE))
                .bg(col(bg))
                .add_modifier(Modifier::BOLD),
        );
        if pad.height > 1 {
            p.text_in(
                pad.x + 1,
                pad.y + 1,
                pad.x + pad.width,
                &inst.sound,
                Style::default().fg(col(mix(c, WHITE, 0.5))).bg(col(bg)),
            );
        }
        // The ring a struck pad throws.
        if struck > 0.0 {
            for x in pad.x..pad.x + pad.width {
                p.lighten(x, pad.y + pad.height - 1, struck * 0.3);
            }
        }
        p.hit(pad, Target::Pad(i));
    }
    if n == 0 {
        p.text(
            r.x + 2,
            r.y + 2,
            "No instruments yet: add one from the sound list.",
            AMBER,
            PANEL,
        );
    }
}

// ── footer and overlays ──────────────────────────────────────────────────

/// What the thing under the pointer does.
fn tip(app: &App, target: &Target) -> Option<String> {
    Some(match target {
        Target::Play => "Play or stop the song (space)".into(),
        Target::Stop => "Stop".into(),
        Target::Loop => "Repeat the selected section instead of playing the song through (L)".into(),
        Target::Bpm => "Tempo. Click this number in time with the beat to tap it in, or scroll, or use the arrows".into(),
        Target::BpmScale(false) => "Half time: the same song at half the tempo".into(),
        Target::BpmScale(true) => "Double time: the same song at twice the tempo".into(),
        Target::SectionBpm => "This section's own tempo, for a slow intro or a faster ending. Right-click to follow the song again".into(),
        Target::Grid => "Steps per bar for this instrument: 16 is sixteenths, 12 and 24 are triplets. Notes snap to the new grid".into(),
        Target::Field(StepField::Nudge) => "Play this one step a little early or late, for a lazy snare or a rushed hat. Right-click puts it back".into(),
        Target::Ask if app.ai.is_some() => "Claude is writing. Click to stop and keep the song as it is".into(),
        Target::Ask => "Describe a song, or a change to this one, and Claude writes it (C)".into(),
        Target::AskMode(false) => "Claude gets the song on screen and changes only what you ask".into(),
        Target::AskMode(true) => "Claude starts from nothing. Undo brings this song back".into(),
        Target::AskExample(_) => "Use this sentence. You can edit it before composing".into(),
        Target::AskSend => "Send the request (enter)".into(),
        Target::Viz => "Fill the window with pictures that move to the music (V). Click for the next one, Esc to come back".into(),
        Target::Export => "Write the mix and separate drums, bass, chords and melody WAV files beside the song (ctrl-e)".into(),
        Target::KeyRoot => "The key. Change it and every note written as a scale step follows".into(),
        Target::Scale => "The scale: minor is dark, major bright, dorian and others in between".into(),
        Target::Swing => "Swing: 50% is straight, higher delays every second sixteenth for a shuffle".into(),
        Target::MasterGain => "Overall volume. Lower it if the word `limiting` shows next to the meter".into(),
        Target::Nudge(inner, _) => return tip(app, inner),
        Target::Save => "Write the song to its file (ctrl-s)".into(),
        Target::Undo => "Undo the last change (ctrl-z). Ctrl-y redoes".into(),
        Target::Sound(i) => {
            let s = sounds::library().get(*i)?;
            format!("{} — {}. Click to hear it, click twice to add it as a track", s.name, s.desc)
        }
        Target::AddTrack => "Add the highlighted sound as a new instrument".into(),
        Target::SwapSound => "Make the selected instrument play the highlighted sound".into(),
        Target::Search => "Type to filter the sounds (/)".into(),
        Target::Track(_) => "Select this instrument. Its sound and knobs are under the Instrument tab".into(),
        Target::Mute(_) => "Mute this instrument (M)".into(),
        Target::Solo(_) => "Hear only this instrument (S)".into(),
        Target::Clip { row, track } => match edit::clip_at(&app.song, *row, *track) {
            Some((pi, _)) => format!("Block from pattern `{}`. Click to edit its notes below", app.song.patterns[pi].name),
            None => "Empty. Click twice to write a block for this instrument in this section".into(),
        },
        Target::Scene(_) => "Click to hear this section on repeat".into(),
        Target::SceneRepeat(_) => "How many times this section plays".into(),
        Target::AddScene => "Add a section: a copy of the selected one, for you to change".into(),
        Target::PatternTab(_) => "Edit this pattern. Click twice to rename it".into(),
        Target::AddPattern => "Start a new empty pattern for the selected instrument".into(),
        Target::Step { .. } => "Click a drum step to add or remove a hit. Scroll over a step to change it. Right-click clears".into(),
        Target::Roll { .. } => "Click to put a note here; click it again to remove it".into(),
        Target::Field(_) => "Applies to the highlighted step".into(),
        Target::Fader(_) => "Volume of this instrument. Drag, or scroll. Right-click returns to 0 dB".into(),
        Target::Knob { name, .. } => {
            let help = app.knobs().into_iter().find(|k| k.0 == *name).map(|k| k.4)?;
            format!("{name}: {help}. Drag or scroll; right-click returns it to the sound's own setting")
        }
        Target::Title => "Rename the song (T)".into(),
        Target::KnobName(name) => format!("Click to put {name} back to the sound's own value"),
        Target::LevelReset(_) => "Click to put this fader back to 0 dB".into(),
        Target::ClearSearch => "Show every sound again".into(),
        Target::Press { code: KeyCode::Char('q'), .. } => "Quit; unsaved changes are asked about first (Q)".into(),
        Target::Press { code: KeyCode::Char('y'), ctrl: true, .. } => "Do again what was undone (ctrl-y)".into(),
        Target::DuckBy => "Whose notes push this instrument down. `duck` says how far, `duckrel` how long".into(),
        Target::Tab(View::Strip) => "The selected instrument's equaliser, compressor and ducking".into(),
        Target::Motion(knob) => match app.motion(knob) {
            Some(s) => format!("{knob} goes {s} over this section. Click to change it, right-click to let it go"),
            None => format!("Click to move {knob} over the selected section, e.g. 0.2>0.9 or 0.2>0.9>0.4:smooth"),
        },
        Target::Act(Act::LoopSection) => "Play the selected section on repeat".into(),
        Target::Act(Act::MuteHere) => "Silence or restore this instrument in this one section".into(),
        Target::Act(Act::RemoveTrack) => "Remove this instrument and its blocks. Asks once; undo restores it".into(),
        Target::Act(Act::Hold) => "Keep the previous note sounding through this step".into(),
        Target::Act(Act::Rest) => "Silence on this step".into(),
        Target::Act(Act::Chord) => "Play the whole current chord on this step".into(),
        Target::AddBar => "Make the selected lane one bar longer".into(),
        Target::DropBar => "Remove the selected lane's last bar".into(),
        Target::Diags => "Show what `doinu check` found in the song".into(),
        Target::Help => "Every key and mouse gesture".into(),
        Target::Devices => "Choose the sound card, its buffer size and the MIDI keyboard (ctrl-a)".into(),
        Target::Buffer(_) => "Smaller answers your keys sooner; larger is safer against crackling".into(),
        Target::Open => "Open another song from this folder (ctrl-o)".into(),
        Target::OpenFile(_) => "Open this song".into(),
        Target::Tab(View::Notes) => "Write notes for the selected block".into(),
        Target::Tab(View::Mixer) => "Volume, mute and solo for every instrument".into(),
        Target::Tab(View::Pads) => "Sixteen pads, one per instrument: play them with the mouse or the keyboard, and record what you play".into(),
        Target::Key(pitch) => format!("{}: click to hear it. While you write notes it goes on the selected step", crate::theory::midi_name(*pitch)),
        Target::Act(Act::Lane(tool)) => tool.tip().into(),
        Target::Pad(_) => "Strike this instrument. With Rec on and the song playing, the hit is written at the nearest step".into(),
        Target::PadRecord => "Write pad hits into the section that is playing (Enter). Undo takes a hit back".into(),
        Target::Tab(View::Instrument) => "The selected instrument's sound and its knobs".into(),
        _ => return None,
    })
}

/// A key as a button, and what it does; both can be clicked.
fn keycap(p: &mut Painter, x: u16, y: u16, key: &str, what: &str, bg: Rgb, target: Target) -> u16 {
    let long = (key.chars().count() + what.chars().count() + 3) as u16;
    let whole = rect(x, y, long, 1);
    let (cap, ink) = if p.hovered(whole) {
        (AMBER, WHITE)
    } else {
        (MUTED, TEXT)
    };
    let end = p.bold(x, y, &format!(" {key} "), BLACK, cap);
    let end = p.text(end + 1, y, what, ink, bg);
    p.hit(rect(x, y, end - x, 1), target);
    end
}

fn footer_bar(app: &App, p: &mut Painter, r: Rect) {
    // Line one: what the pointer is over, or the latest message.
    p.fill(rect(r.x, r.y, r.width, 1), RAISED);
    let hovered = app.hover.and_then(|at| {
        p.hits
            .iter()
            .rev()
            .find(|h| inside(h.rect, Some(at)))
            .map(|h| h.target.clone())
    });
    let tip = hovered.and_then(|t| tip(app, &t));
    let age = app.message_age();
    let working = app.ai.as_ref().map(|job| {
        let dots = ".".repeat(1 + (p.t * 2.0) as usize % 3);
        match &job.stage {
            crate::ai::Stage::Writing { round: 1, .. } => {
                format!("Claude is writing your song{dots}")
            }
            crate::ai::Stage::Writing { round, fixing } => format!(
                "draft {} had {fixing} thing{} to fix — Claude is writing draft {round}{dots}",
                round - 1,
                if *fixing == 1 { "" } else { "s" }
            ),
            crate::ai::Stage::Polishing { notes } => format!(
                "it checks clean — Claude is making a producer's pass over {notes} note{}{dots}",
                if *notes == 1 { "" } else { "s" }
            ),
            crate::ai::Stage::Checking { round } => {
                format!("checking draft {round}: harmony, ranges and the mix{dots}")
            }
        }
    });
    let (mark, text, fg) = match (tip, working) {
        (_, Some(w)) if age >= 4.0 => ("✦", w, (200, 160, 255)),
        (Some(t), _) if age >= 4.0 => ("?", t, WHITE),
        _ => (
            "›",
            app.message.clone(),
            mix(AMBER, TEXT, (age / 6.0).min(1.0)),
        ),
    };
    // A new message slides in from the right.
    let slide = ((1.0 - age / 0.25).max(0.0) * 12.0) as u16;
    p.bold(r.x + 1, r.y, mark, AMBER, RAISED);
    p.text_in(
        r.x + 3 + slide,
        r.y,
        r.x + r.width,
        &text,
        Style::default().fg(col(fg)).bg(col(RAISED)),
    );

    // Line two: the keys that matter right now, and the song's health.
    let y = r.y + 1;
    p.fill(rect(r.x, y, r.width, 1), BG);
    let (errors, warnings) = (app.errors(), app.warnings());
    let label = match (errors, warnings) {
        (0, 0) => " ✓ song is fine ".to_string(),
        (0, w) => format!(" {w} thing{} to check ", if w == 1 { "" } else { "s" }),
        (e, _) => format!(" {e} error{} ", if e == 1 { "" } else { "s" }),
    };
    let (fg, bg) = if errors > 0 {
        (WHITE, RED)
    } else if warnings > 0 {
        (BLACK, AMBER)
    } else {
        (GREEN, BG)
    };
    let bx = (r.x + r.width).saturating_sub(label.chars().count() as u16);
    p.button(bx, y, &label, fg, bg, Target::Diags);
    let ch = |c| press(KeyCode::Char(c));
    let keys: Vec<(&str, &str, Target)> = if app.editing && app.view == View::Notes {
        vec![
            ("Esc", "back to song", press(KeyCode::Esc)),
            ("x", "hit", ch('x')),
            (".", "silence", ch('.')),
            ("_", "hold", ch('_')),
            ("@", "chord", ch('@')),
            ("+", "up", ch('+')),
            ("−", "down", ch('-')),
            ("←", "", press(KeyCode::Left)),
            ("→", "move", press(KeyCode::Right)),
            ("1", "", ch('1')),
            ("2", "", ch('2')),
            ("3", "", ch('3')),
            ("4", "", ch('4')),
            ("5", "", ch('5')),
            ("6", "", ch('6')),
            ("7", "note", ch('7')),
            ("Space", "play", ch(' ')),
        ]
    } else if app.view == View::Pads {
        vec![
            ("Space", "play", ch(' ')),
            ("Enter", "arm recording", press(KeyCode::Enter)),
            ("Esc", "leave the pads", press(KeyCode::Esc)),
            ("Tab", "next panel", press(KeyCode::Tab)),
        ]
    } else {
        vec![
            ("Space", "play", ch(' ')),
            ("Enter", "edit block", press(KeyCode::Enter)),
            ("P", "loop section", ch('p')),
            ("D", "duplicate", ch('d')),
            ("X", "off here", ch('x')),
            ("M", "mute", ch('m')),
            ("S", "solo", ch('s')),
            ("C", "ask Claude", ch('c')),
            ("V", "visuals", ch('v')),
            ("Tab", "next panel", press(KeyCode::Tab)),
            ("?", "help", ch('?')),
        ]
    };
    let mut x = r.x + 1;
    for (key, what, target) in keys {
        let need = (key.chars().count() + what.chars().count() + 5) as u16;
        if x + need > bx {
            break;
        }
        x = keycap(p, x, y, key, what, BG, target);
        x += if what.is_empty() { 0 } else { 2 };
    }
}

fn welcome(p: &mut Painter, area: Rect) {
    let from = p.hits.len();
    let lines: Vec<(Rgb, String)> = [
        (AMBER, "Make a song in four moves"),
        (TEXT, ""),
        (
            GREEN,
            "1  Press Space, or click  ▶ Play.  You will hear the whole song.",
        ),
        (
            TEXT,
            "   The coloured strip at the top is the song; click a part to loop it.",
        ),
        (TEXT, ""),
        (GREEN, "2  Click any coloured block in the SONG grid."),
        (
            TEXT,
            "   Its notes open below. Click squares to add notes, click again to remove.",
        ),
        (TEXT, ""),
        (GREEN, "3  Click a sound on the left to hear it."),
        (TEXT, "   + Add as track  gives the song a new instrument."),
        (TEXT, ""),
        (
            GREEN,
            "4  Use the tabs  Notes · Mixer · Instrument  to shape it, then  Save.",
        ),
        (TEXT, ""),
        (
            (176, 130, 255),
            "Or skip all that:  ✦ Ask Claude  (top right) and describe the song you want.",
        ),
        (TEXT, ""),
        (
            MUTED,
            "Hover over anything and the bar at the bottom says what it does.",
        ),
        (
            MUTED,
            "Every value has ◂ ▸ arrows, and also changes when you scroll over it.",
        ),
        (
            MUTED,
            "Undo is always there: nothing you click can break the song.",
        ),
    ]
    .into_iter()
    .map(|(c, s)| (c, s.to_string()))
    .collect();
    modal(
        p,
        area,
        "Welcome to doinu  —  click anywhere to start",
        &lines,
        &[
            (" ▶ Play the song ", press(KeyCode::Char(' '))),
            (" ✦ Ask Claude ", press(KeyCode::Char('c'))),
            (" All the keys ", press(KeyCode::Char('?'))),
        ],
    );
    // Here a click on the text starts too.
    let mut at = 0..;
    p.hits
        .retain(|h| at.next().is_none_or(|i| i < from) || h.target != Target::Inert);
}

/// Every key there is, each one a button that does it.
fn help(p: &mut Painter, area: Rect) {
    use KeyCode::{Backspace, Char, Down, Enter, Esc, F, Left, PageDown, PageUp, Right, Tab, Up};
    type Keys = &'static [(&'static str, &'static str, KeyCode, bool)];
    // Section, whether its keys work on the notes, and the keys.
    const PAGES: &[(&str, bool, Keys)] = &[
        (
            "ANYWHERE",
            false,
            &[
                ("Space", "play or stop", Char(' '), false),
                ("Tab", "next panel", Tab, false),
                ("L", "loop the section or play on", Char('l'), false),
                ("Ctrl-S", "save", Char('s'), true),
                ("Ctrl-Z", "undo", Char('z'), true),
                ("Ctrl-Y", "redo", Char('y'), true),
                ("Ctrl-O", "open another song", Char('o'), true),
                ("Ctrl-R", "reload the file", Char('r'), true),
                ("Ctrl-E", "export mix, stems, session", Char('e'), true),
                ("Ctrl-A", "sound card and keyboard", Char('a'), true),
                ("C", "ask Claude", Char('c'), false),
                ("V", "visuals", Char('v'), false),
                ("/", "search the sounds", Char('/'), false),
                ("B", "hide the sound list", Char('b'), false),
                ("T", "rename the song", Char('t'), false),
                ("W", "welcome", Char('w'), false),
                ("F1", "this page", F(1), false),
                ("Q", "quit", Char('q'), false),
            ],
        ),
        (
            "IN THE SONG GRID",
            false,
            &[
                ("←", "", Left, false),
                ("↑", "", Up, false),
                ("↓", "", Down, false),
                ("→", "move", Right, false),
                ("Enter", "edit the block", Enter, false),
                ("P", "loop this section", Char('p'), false),
                ("M", "mute", Char('m'), false),
                ("S", "solo", Char('s'), false),
                ("X", "instrument off here", Char('x'), false),
                ("D", "duplicate the section", Char('d'), false),
                ("A", "add the picked sound", Char('a'), false),
                ("Del", "remove the instrument", Backspace, false),
                ("+", "", Char('+'), false),
                ("−", "tempo", Char('-'), false),
            ],
        ),
        (
            "IN THE NOTES",
            true,
            &[
                ("1", "", Char('1'), false),
                ("2", "", Char('2'), false),
                ("3", "", Char('3'), false),
                ("4", "", Char('4'), false),
                ("5", "", Char('5'), false),
                ("6", "", Char('6'), false),
                ("7", "a scale step", Char('7'), false),
                ("@", "the chord", Char('@'), false),
                ("x", "hit", Char('x'), false),
                ("X", "loud hit", Char('X'), false),
                ("o", "soft hit", Char('o'), false),
                (".", "silence", Char('.'), false),
                ("_", "hold", Char('_'), false),
                ("+", "", Char('+'), false),
                ("-", "a step up, down", Char('-'), false),
                ("'", "", Char('\''), false),
                (",", "an octave up, down", Char(','), false),
                ("!", "accent", Char('!'), false),
                ("~", "slide", Char('~'), false),
                ("c", "chance", Char('c'), false),
                ("r", "repeats", Char('r'), false),
                ("[", "", Char('['), false),
                ("]", "fewer, more steps", Char(']'), false),
                ("n", "add a bar", Char('n'), false),
                ("N", "remove a bar", Char('N'), false),
                ("PgUp", "", PageUp, false),
                ("PgDn", "other pattern", PageDown, false),
                ("Esc", "back to the grid", Esc, false),
            ],
        ),
    ];
    const MOUSE: &str = "Click anything, these keys too. ◂ ▸ or the wheel change a value. Click a knob's name, or a fader twice, to put it back; right-click does the same and clears a step. Pads: 1234 QWER ASDF ZXCV, Enter arms recording.";
    let w = 100.min(area.width - 4);
    // Lay the keys out in lines first, to know how tall the box is.
    let mut at: Vec<(u16, u16)> = Vec::new();
    let mut heads: Vec<u16> = Vec::new();
    let mut y = 0;
    for (_, _, keys) in PAGES {
        heads.push(y);
        y += 1;
        let mut x = 0;
        for (cap, what, ..) in *keys {
            let need = (cap.chars().count() + what.chars().count() + 3) as u16;
            if x > 0 && x + need > w - 4 {
                x = 0;
                y += 1;
            }
            at.push((x, y));
            x += need + if what.is_empty() { 0 } else { 2 };
        }
        y += 2;
    }
    let mouse = wrap(MOUSE, usize::from(w) - 4);
    let wanted = y + mouse.len() as u16 + 3;
    // Without room to spare, do without the empty lines.
    let tight = u16::from(wanted > area.height - 2);
    let h = (wanted - tight * PAGES.len() as u16).min(area.height - 2);
    let r = frame(p, area, w, h, "Keys and mouse  —  click a key to use it");
    let bottom = r.y + r.height - 1;
    let mut places = at.into_iter();
    for (i, ((title, edit, keys), head)) in PAGES.iter().zip(heads).enumerate() {
        let shift = r.y + 2 - tight - tight * i as u16;
        if head + shift < bottom {
            p.bold(r.x + 2, head + shift, title, AMBER, RAISED);
        }
        for ((cap, what, code, ctrl), (x, y)) in keys.iter().zip(&mut places) {
            if y + shift < bottom {
                let target = Target::Press {
                    code: *code,
                    ctrl: *ctrl,
                    edit: *edit,
                };
                keycap(p, r.x + 2 + x, y + shift, cap, what, RAISED, target);
            }
        }
    }
    let top = y + r.y + 2 - tight - tight * PAGES.len() as u16;
    for (i, line) in mouse.iter().enumerate() {
        let y = top + i as u16;
        if y < bottom {
            p.text(r.x + 2, y, line, MUTED, RAISED);
        }
    }
}

/// An empty box in the middle: a click outside it or on its ✕ closes it.
fn frame(p: &mut Painter, area: Rect, w: u16, h: u16, title: &str) -> Rect {
    let r = rect((area.width - w) / 2, (area.height - h) / 2, w, h);
    p.hit(area, Target::Overlay);
    p.hit(r, Target::Inert);
    p.fill(r, RAISED);
    p.fill(rect(r.x, r.y, r.width, 1), AMBER);
    p.bold(r.x + 2, r.y, title, BLACK, AMBER);
    p.button(
        r.x + r.width - 4,
        r.y,
        " ✕ ",
        BLACK,
        AMBER,
        press(KeyCode::Esc),
    );
    r
}

/// Lines of text in a box, with buttons under them.
fn modal(
    p: &mut Painter,
    area: Rect,
    title: &str,
    lines: &[(Rgb, String)],
    buttons: &[(&str, Target)],
) -> Rect {
    let w = (lines
        .iter()
        .map(|(_, l)| l.chars().count())
        .chain([title.chars().count() + 4])
        .max()
        .unwrap_or(20) as u16
        + 4)
    .clamp(30, area.width - 4);
    let foot = if buttons.is_empty() { 0 } else { 2 };
    let h = (lines.len() as u16 + 4 + foot).min(area.height - 2);
    let r = frame(p, area, w, h, title);
    for (i, (fg, line)) in lines
        .iter()
        .take(usize::from(h.saturating_sub(3 + foot)))
        .enumerate()
    {
        p.text_in(
            r.x + 2,
            r.y + 2 + i as u16,
            r.x + r.width - 1,
            line,
            Style::default().fg(col(*fg)).bg(col(RAISED)),
        );
    }
    let mut x = r.x + 2;
    for (label, target) in buttons {
        x = p.button(x, r.y + r.height - 2, label, BLACK, GREEN, target.clone()) + 1;
    }
    r
}

fn open_list(app: &App, p: &mut Painter, area: Rect) {
    let w = 86.min(area.width.saturating_sub(4)).max(30);
    let rows = usize::from(area.height.saturating_sub(8)).max(3);
    let h = (app.files.len().min(rows) as u16 + 5).min(area.height.saturating_sub(2));
    let r = frame(p, area, w, h, "open a song");
    if app.files.is_empty() {
        p.text(
            r.x + 2,
            r.y + 2,
            "no .doinu files in this folder yet",
            MUTED,
            RAISED,
        );
        return;
    }
    // Keep the chosen line in view.
    let first = app
        .file_at
        .saturating_sub(rows.saturating_sub(1))
        .min(app.files.len().saturating_sub(rows));
    for (line, (i, f)) in app
        .files
        .iter()
        .enumerate()
        .skip(first)
        .take(rows)
        .enumerate()
    {
        let y = r.y + 2 + line as u16;
        let row = rect(r.x + 1, y, r.width - 2, 1);
        let here = f.path == app.path;
        let bg = if i == app.file_at {
            mix(RAISED, AMBER, 0.3)
        } else if p.hovered(row) {
            mix(RAISED, WHITE, 0.12)
        } else {
            RAISED
        };
        p.fill(row, bg);
        p.text(r.x + 2, y, if here { "♪" } else { " " }, GREEN, bg);
        let name = if f.title.is_empty() {
            f.shown.clone()
        } else {
            f.title.clone()
        };
        let half = usize::from(r.width) / 2 - 6;
        let half = half.min(26);
        p.bold(
            r.x + 4,
            y,
            &fit(&name, half),
            if here { GREEN } else { WHITE },
            bg,
        );
        let x = r.x + 6 + half as u16;
        p.text(x, y, &fit(&f.about, 20), track_color(i), bg);
        let x = x + 20;
        if !f.title.is_empty() {
            p.text_in(
                x + 2,
                y,
                r.x + r.width - 2,
                &f.shown,
                Style::default().fg(col(MUTED)).bg(col(bg)),
            );
        }
        p.hit(row, Target::OpenFile(i));
    }
    p.text_in(
        r.x + 2,
        r.y + r.height - 2,
        r.x + r.width - 2,
        "click a song, scroll for more · `doinu ask FILE \"…\" --new` writes a new one",
        Style::default().fg(col(MUTED)).bg(col(RAISED)),
    );
}

/// Sound card, buffer size and MIDI keyboard.
fn devices(app: &App, p: &mut Painter, area: Rect) {
    let w = 74.min(area.width.saturating_sub(4)).max(30);
    let h = ((app.outputs.len() + app.inputs.len()) as u16 + 14).min(area.height.saturating_sub(2));
    let r = frame(p, area, w, h, "sound card and keyboard");
    let bottom = r.y + r.height - 2;
    let mut y = r.y + 2;
    let mut row = |p: &mut Painter, text: &str, on: bool, target: Option<Target>| {
        if y >= bottom {
            return;
        }
        match target {
            None => {
                p.text(r.x + 2, y, text, MUTED, RAISED);
            }
            Some(target) => {
                let line = rect(r.x + 1, y, r.width - 2, 1);
                let bg = if p.hovered(line) {
                    mix(RAISED, WHITE, 0.12)
                } else {
                    RAISED
                };
                p.fill(line, bg);
                let (mark, fg) = if on { ("●", GREEN) } else { ("○", TEXT) };
                p.text(r.x + 3, y, mark, fg, bg);
                p.text(r.x + 5, y, &fit(text, usize::from(r.width) - 8), fg, bg);
                p.hit(line, target);
            }
        }
        y += 1;
    };
    let prefs = &app.prefs;
    row(p, "play through", false, None);
    row(
        p,
        "the system's default",
        prefs.output.is_none(),
        Some(Target::Output(0)),
    );
    for (i, name) in app.outputs.iter().enumerate() {
        let on = prefs.output.as_ref() == Some(name);
        row(p, name, on, Some(Target::Output(i + 1)));
    }
    row(p, "", false, None);
    row(p, "listen to", false, None);
    row(p, "no keyboard", prefs.midi_off, Some(Target::Keyboard(0)));
    let all = !prefs.midi_off && prefs.midi.is_none();
    row(p, "every keyboard", all, Some(Target::Keyboard(1)));
    for (i, name) in app.inputs.iter().enumerate() {
        let on = !prefs.midi_off && prefs.midi.as_ref() == Some(name);
        row(p, name, on, Some(Target::Keyboard(i + 2)));
    }
    row(p, "", false, None);
    if y < bottom {
        let mut x = p.text(r.x + 2, y, "buffer ", MUTED, RAISED);
        let sizes = std::iter::once(None).chain(crate::devices::BUFFERS.map(Some));
        for size in sizes {
            let (fg, bg) = if prefs.buffer == size {
                (BLACK, GREEN)
            } else {
                (TEXT, LINE)
            };
            let label = size.map_or(" auto ".to_string(), |b| format!(" {b} "));
            if x + label.len() as u16 + 1 < r.x + r.width {
                x = p.button(x, y, &label, fg, bg, Target::Buffer(size)) + 1;
            }
        }
    }
    let about = match &app.audio {
        Some(a) => {
            let broke = match a.shared.dropouts() {
                0 => "no dropouts".to_string(),
                n => format!("{n} dropouts: a larger buffer helps"),
            };
            format!(
                "{} · {:.0} Hz · {:.0} ms behind your hands · {broke}",
                a.device,
                a.sample_rate,
                a.shared.latency() * 1000.0
            )
        }
        None => "no sound card in use".into(),
    };
    p.text_in(
        r.x + 2,
        bottom,
        r.x + r.width - 2,
        &about,
        Style::default().fg(col(MUTED)).bg(col(RAISED)),
    );
}

fn diags(app: &App, p: &mut Painter, area: Rect) {
    let mut lines: Vec<(Rgb, String)> = app
        .diags
        .iter()
        .map(|d| {
            let (c, word) = match d.severity {
                Severity::Error => (RED, "error"),
                Severity::Warning => (AMBER, "warning"),
                Severity::Hint => (MUTED, "hint"),
            };
            let at = if d.line > 0 {
                format!(" line {}", d.line)
            } else {
                String::new()
            };
            (c, format!("{word}{at}: {}", d.message))
        })
        .collect();
    if lines.is_empty() {
        lines.push((
            GREEN,
            "nothing to fix — `doinu analyze` reports on the mix".into(),
        ));
    }
    let shown = lines.len();
    let r = modal(
        p,
        area,
        "what to check  —  click a line to go there",
        &lines,
        &[],
    );
    let rows = usize::from(r.height.saturating_sub(3)).min(shown);
    for (i, d) in app.diags.iter().take(rows).enumerate() {
        if d.line > 0 {
            let y = r.y + 2 + i as u16;
            p.hit(rect(r.x + 1, y, r.width - 2, 1), Target::Problem(d.line));
        }
    }
}
