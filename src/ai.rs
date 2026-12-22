//! Songs from a sentence: the request goes to Claude Code, the draft that
//! comes back is checked and rendered here, and whatever is wrong with it
//! goes back for another pass until it is clean.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::analyze::mix_warnings;
use crate::cli::{GUIDE, check_source, sounds_text};
use crate::compile::compile;
use crate::model::Severity;
use crate::render::render;
use crate::sounds;

/// Drafts sent back for repair before giving up.
pub const MAX_ROUNDS: usize = 4;
const ROUND_TIMEOUT: Duration = Duration::from_secs(420);

#[derive(Debug)]
pub struct Request {
    pub prompt: String,
    /// The song on screen, for requests that change it.
    pub current: Option<String>,
    /// After a clean draft, ask once more for a producer's pass.
    pub polish: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Waiting for a draft; `fixing` is how many problems it was sent back with.
    Writing { round: usize, fixing: usize },
    /// Parsing, linting and rendering the draft.
    Checking { round: usize },
    /// A clean draft is back with a producer's notes for one more pass.
    Polishing { notes: usize },
}

#[derive(Debug)]
pub struct Outcome {
    pub source: String,
    /// One line from the model on what it made.
    pub summary: String,
    pub rounds: usize,
    /// Warnings the last draft still has. Empty for a clean song.
    pub left: Vec<String>,
}

/// Whoever answers the prompt. The real one runs `claude`.
pub trait Backend {
    fn ask(&self, system: &str, prompt: &str, cancel: &AtomicBool) -> Result<String, String>;
}

/// Claude Code in print mode: no tools, no project settings, text in and out.
#[derive(Debug)]
pub struct ClaudeCode {
    pub program: PathBuf,
    pub model: Option<String>,
}

impl ClaudeCode {
    /// `DOINU_CLAUDE` names another binary, `DOINU_CLAUDE_MODEL` a model.
    pub fn from_env() -> Self {
        Self {
            program: std::env::var_os("DOINU_CLAUDE")
                .map_or_else(|| PathBuf::from("claude"), PathBuf::from),
            model: std::env::var("DOINU_CLAUDE_MODEL")
                .ok()
                .filter(|m| !m.is_empty()),
        }
    }
}

impl Backend for ClaudeCode {
    fn ask(&self, system: &str, prompt: &str, cancel: &AtomicBool) -> Result<String, String> {
        let mut cmd = Command::new(&self.program);
        cmd.args([
            "-p",
            "--output-format",
            "text",
            "--tools",
            "",
            "--strict-mcp-config",
        ])
        .args(["--disable-slash-commands", "--no-session-persistence"])
        .args(["--system-prompt", system]);
        if let Some(model) = &self.model {
            cmd.args(["--model", model]);
        }
        // A neutral folder: the song's own folder may hold project instructions.
        cmd.current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "cannot start `{}` ({e}). Install Claude Code and sign in, or point DOINU_CLAUDE at it",
                self.program.display()
            )
        })?;
        let mut stdin = child.stdin.take().ok_or("no pipe to claude")?;
        let text = prompt.to_string();
        let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
        let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
            std::thread::spawn(move || {
                let mut out = String::new();
                if let Some(mut p) = pipe {
                    p.read_to_string(&mut out).ok();
                }
                out
            })
        };
        let out = drain(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let err = drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => return Err(format!("lost track of claude: {e}")),
            }
            let stop = cancel.load(Ordering::Relaxed);
            if stop || started.elapsed() > ROUND_TIMEOUT {
                child.kill().ok();
                child.wait().ok();
                return Err(if stop {
                    "cancelled".into()
                } else {
                    "Claude took too long to answer".into()
                });
            }
            std::thread::sleep(Duration::from_millis(60));
        };
        writer.join().ok();
        let out = out.join().unwrap_or_default();
        let err = err.join().unwrap_or_default();
        if !status.success() || out.trim().is_empty() {
            let why = [err.trim(), out.trim()]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("no output");
            let why: String = why
                .lines()
                .last()
                .unwrap_or(why)
                .chars()
                .take(200)
                .collect();
            return Err(format!("Claude Code failed: {why}"));
        }
        Ok(out)
    }
}

/// Everything the model is told before the request.
pub fn system_prompt() -> String {
    let mut s = String::from(
        "You are the composer inside doinu, a terminal music tracker. You write complete songs in \
         doinu's text language. Your reply is loaded straight into the tracker and played, so it \
         must be a valid song.\n\n\
         Reply with exactly two things and nothing else:\n\
         1. one line starting `SUMMARY:` that says in plain words what you made or changed, under 90 characters;\n\
         2. the whole song inside one ```doinu fenced block.\n\n\
         What makes a song good here:\n\
         - Harmony first. Pick a key and a chord progression that suits the mood, and make every \
           pitched part follow it: basses on `@1`, chords with `@`, melodies from scale degrees that \
           land on chord tones on strong beats. Use a second progression for a contrasting section.\n\
         - A melody a person could hum: a short motif, repeated, varied, answered. Leave rests.\n\
         - An arrangement that moves: an intro with few parts, sections that add and remove \
           instruments, a break, a peak, an ending. At least five sections and a minute and a half \
           unless asked for something shorter.\n\
         - One job per instrument, each in its own register. Five to nine instruments is plenty.\n\
         - Use only sounds from the library below and only knobs the guide names.\n\
         - When asked to change the current song, keep everything that was not asked about exactly \
           as it is. When asked for a new song, start fresh and give it a title.\n\
         - Never use the tracker's `check` or `analyze` commands yourself: doinu runs them on your \
           reply and sends back anything to fix.\n\n\
         # The language\n\n",
    );
    s.push_str(GUIDE);
    s.push_str("\n\n# The sound library (`doinu sounds`)\n\n");
    s.push_str(&sounds_text(None));
    s.push_str(&sample_overview(&sounds::list_samples()));
    s
}

/// The packs on this machine and what folders each holds: enough to know
/// what exists, not enough to name a file.
fn sample_overview(samples: &[String]) -> String {
    if samples.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\n# Recordings on this machine\n\n\
         Used as `sample:PATH` (played as recorded) or `tuned:PATH` (played as notes). Below are the \
         packs and their folders, with file counts. The exact file names of the folders that match a \
         request come with the request: use only paths given there, never a guessed one.\n\n",
    );
    let mut packs: Vec<(String, Vec<(String, usize)>)> = Vec::new();
    for f in samples {
        let dir = f.rsplit_once('/').map_or("", |(d, _)| d);
        let (pack, rest) = dir.split_once('/').unwrap_or((dir, ""));
        if packs.last().is_none_or(|(p, _)| p != pack) {
            packs.push((pack.to_string(), Vec::new()));
        }
        let folders = &mut packs.last_mut().expect("just pushed").1;
        match folders.last_mut() {
            Some((name, n)) if name == rest => *n += 1,
            _ => folders.push((rest.to_string(), 1)),
        }
    }
    for (pack, folders) in &packs {
        let total: usize = folders.iter().map(|(_, n)| n).sum();
        let names: Vec<String> = folders
            .iter()
            .filter(|(name, _)| !name.is_empty())
            .take(60)
            .map(|(name, n)| format!("{name} ({n})"))
            .collect();
        let pack = if pack.is_empty() {
            "beside the song"
        } else {
            pack
        };
        writeln!(
            s,
            "  {pack}/ — {total} files{}{}",
            if names.is_empty() { "" } else { ": " },
            names.join(", ")
        )
        .ok();
    }
    s
}

/// The files in folders that the request mentions by pack, folder or kind.
fn matching_samples(prompt: &str, samples: &[String]) -> String {
    let words: Vec<String> = prompt
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(str::to_string)
        .collect();
    let mut out = String::new();
    let mut listed = 0;
    let mut last = "";
    for f in samples {
        let dir = f.rsplit_once('/').map_or("", |(d, _)| d);
        let low = dir.to_ascii_lowercase();
        let hit = low.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
            !part.is_empty()
                && words
                    .iter()
                    .any(|w| part == w || (w.len() >= 5 && part.contains(w.as_str())))
        });
        // Files beside the song are always offered.
        if !(hit || dir.is_empty()) {
            continue;
        }
        if listed >= 260 {
            out.push_str("  …\n");
            break;
        }
        if dir != last {
            last = dir;
            writeln!(out, "  {}/", if dir.is_empty() { "." } else { dir }).ok();
        }
        writeln!(out, "    {}", f.rsplit('/').next().unwrap_or(f)).ok();
        listed += 1;
    }
    out
}

/// The starter song closest to what is being asked for.
fn exemplar(prompt: &str) -> (&'static str, &'static str) {
    let p = prompt.to_ascii_lowercase();
    let hints: [(&str, &[&str]); 10] = [
        (
            "lofi",
            &[
                "lo-fi", "lofi", "chill", "study", "mellow", "jazzy", "hip hop", "hip-hop",
                "boom bap",
            ],
        ),
        (
            "techno",
            &["techno", "rave", "industrial", "acid", "minimal"],
        ),
        (
            "synthwave",
            &["synthwave", "80s", "retro", "outrun", "neon"],
        ),
        ("trap", &["trap", "808", "drill"]),
        (
            "dnb",
            &[
                "dnb",
                "drum and bass",
                "drum & bass",
                "jungle",
                "breakbeat",
                "break",
            ],
        ),
        (
            "ambient",
            &["ambient", "drone", "no drums", "meditat", "space", "calm"],
        ),
        (
            "chiptune",
            &["chip", "8-bit", "8 bit", "game", "arcade", "nes"],
        ),
        ("funk", &["funk", "disco", "groov", "slap", "soul"]),
        (
            "ballad",
            &[
                "ballad",
                "piano",
                "sad",
                "strings",
                "slow",
                "love",
                "cinematic",
                "orchestral",
            ],
        ),
        ("house", &["house", "dance", "club", "edm", "pop"]),
    ];
    let style = hints
        .iter()
        .find(|(_, words)| words.iter().any(|w| p.contains(w)))
        .map_or("house", |(s, _)| s);
    crate::cli::STYLES
        .iter()
        .find(|(name, ..)| name == &style)
        .map_or(
            (crate::cli::STYLES[0].0, crate::cli::STYLES[0].2),
            |(name, _, song)| (*name, *song),
        )
}

fn polish_prompt(req: &Request, draft: &str, review: &Review) -> String {
    let mut p = first_prompt(req);
    p.push_str("\nYour draft, which checks clean:\n\n```doinu\n");
    p.push_str(draft.trim_end());
    p.push_str("\n```\n\nWhat doinu measured when it rendered the draft:\n\n```\n");
    p.push_str(review.report.trim_end());
    p.push_str("\n```\n\nA producer's notes on it:\n\n");
    for line in &review.craft {
        writeln!(p, "- {line}").ok();
    }
    p.push_str(
        "\nMake one more pass as the producer: act on the notes, and on anything the numbers show \
         (a part far outside the others' level, an empty register, sections that all sound alike). \
         Keep what already works, keep it in key, and do not add errors. Reply in the same format \
         with the whole song; the SUMMARY line still describes the song, not this pass.\n",
    );
    p
}

fn first_prompt(req: &Request) -> String {
    let mut p = String::new();
    match req.current.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(song) => {
            p.push_str("The song open in the tracker now:\n\n```doinu\n");
            p.push_str(song.trim_end());
            p.push_str("\n```\n\n");
        }
        None => {
            p.push_str("The tracker is empty.\n\n");
            let (style, song) = exemplar(&req.prompt);
            p.push_str(&format!(
                "For the idiom of the language, here is a finished {style} song that checks clean. \
                 Learn its layout and how its parts fit; do not reuse its notes, title or progressions.\n\n```doinu\n{}\n```\n\n",
                song.trim_end()
            ));
        }
    }
    let files = matching_samples(&req.prompt, &sounds::list_samples());
    if !files.is_empty() {
        p.push_str("Recordings whose folder matches the request (path = folder + file name):\n\n");
        p.push_str(&files);
        p.push('\n');
    }
    p.push_str("The request:\n\n");
    p.push_str(req.prompt.trim());
    p.push('\n');
    p
}

fn repair_prompt(req: &Request, draft: &str, problems: &[String]) -> String {
    let mut p = first_prompt(req);
    p.push_str("\nYour previous draft:\n\n```doinu\n");
    p.push_str(draft.trim_end());
    p.push_str("\n```\n\ndoinu checked and rendered it and reported:\n\n");
    for line in problems {
        writeln!(p, "- {line}").ok();
    }
    p.push_str(
        "\nFix every one of these and reply with the whole corrected song in the same format. \
         Line numbers refer to your draft. Change only what the reports need.\n",
    );
    p
}

/// Pull the summary line and the song out of a reply.
pub fn extract(reply: &str) -> (String, String) {
    let summary = reply
        .lines()
        .find_map(|l| l.trim().strip_prefix("SUMMARY:"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let mut blocks: Vec<String> = Vec::new();
    let mut open: Option<String> = None;
    for line in reply.lines() {
        match (&mut open, line.trim_start().starts_with("```")) {
            (None, true) => open = Some(String::new()),
            (Some(body), true) => {
                blocks.push(std::mem::take(body));
                open = None;
            }
            (Some(body), false) => {
                body.push_str(line);
                body.push('\n');
            }
            (None, false) => {}
        }
    }
    // A reply cut off inside the fence still carries most of a song.
    blocks.extend(open);
    let song = blocks
        .into_iter()
        .max_by_key(String::len)
        .unwrap_or_else(|| {
            reply
                .lines()
                .filter(|l| !l.trim().starts_with("SUMMARY:"))
                .collect::<Vec<_>>()
                .join("\n")
        });
    (summary, song.trim().to_string() + "\n")
}

#[derive(Debug)]
pub struct Review {
    /// Problems that stop the song loading.
    pub errors: Vec<String>,
    /// Problems that make it sound worse.
    pub warnings: Vec<String>,
    /// Advice on the song's shape, for a clean draft.
    pub craft: Vec<String>,
    /// The numbers `doinu analyze` prints.
    pub report: String,
}

impl Review {
    pub fn all(&self) -> Vec<String> {
        self.errors.iter().chain(&self.warnings).cloned().collect()
    }
}

/// Parse, lint, render and measure a draft.
pub fn review(source: &str) -> Review {
    let (song, diags) = check_source(source);
    let mut r = Review {
        errors: Vec::new(),
        warnings: Vec::new(),
        craft: Vec::new(),
        report: String::new(),
    };
    for d in &diags {
        match d.severity {
            Severity::Error => r.errors.push(d.to_string()),
            Severity::Warning => r.warnings.push(d.to_string()),
            Severity::Hint => {}
        }
    }
    let Some(song) = song else {
        return r;
    };
    if song.insts.is_empty() || song.patterns.is_empty() {
        r.errors
            .push("the song has no instruments or no patterns".into());
        return r;
    }
    let program = Arc::new(compile(&song));
    let rendered = render(&program, 600.0);
    r.craft = crate::analyze::craft_notes(&song, &rendered);
    r.craft.extend(crate::analyze::music_notes(&song, &program));
    r.report = format!(
        "{}\n{}",
        crate::analyze::harmony_report(&song, &program),
        crate::analyze::mix_report(&program, &rendered)
    );
    r.warnings.extend(
        mix_warnings(&program, &rendered)
            .into_iter()
            .map(|w| format!("mix: {w}")),
    );
    r
}

/// Turn a request into a song. Calls `progress` as the work moves on.
pub fn compose(
    backend: &dyn Backend,
    req: &Request,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Stage),
) -> Result<Outcome, String> {
    if req.prompt.trim().is_empty() {
        return Err("say what you want to hear".into());
    }
    let system = system_prompt();
    let mut prompt = first_prompt(req);
    let mut fixing = 0;
    // The best loadable draft so far, with what is still wrong with it.
    let mut best: Option<Outcome> = None;
    let mut last_errors = Vec::new();
    let mut described = String::new();
    for round in 1..=MAX_ROUNDS {
        progress(Stage::Writing { round, fixing });
        let reply = backend.ask(&system, &prompt, cancel)?;
        let (summary, source) = extract(&reply);
        if described.is_empty() {
            described.clone_from(&summary);
        }
        progress(Stage::Checking { round });
        let review = review(&source);
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        if review.errors.is_empty() {
            let better = best
                .as_ref()
                .is_none_or(|b| review.warnings.len() <= b.left.len());
            if better {
                // The first summary describes the song; later ones only the repairs.
                let summary = if described.is_empty() {
                    summary.clone()
                } else {
                    described.clone()
                };
                best = Some(Outcome {
                    source: source.clone(),
                    summary,
                    rounds: round,
                    left: review.warnings.clone(),
                });
            }
            if review.warnings.is_empty() {
                break;
            }
        }
        last_errors = review.errors.clone();
        let problems = review.all();
        fixing = problems.len();
        prompt = repair_prompt(req, &source, &problems);
    }
    // One producer's pass over a clean draft, kept only if it stays clean.
    if req.polish
        && let Some(clean) = best.as_ref().filter(|b| b.left.is_empty())
    {
        let before = review(&clean.source);
        if !before.craft.is_empty() {
            progress(Stage::Polishing {
                notes: before.craft.len(),
            });
            let asked = backend.ask(&system, &polish_prompt(req, &clean.source, &before), cancel);
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            if let Ok(reply) = asked {
                let (_, source) = extract(&reply);
                let after = review(&source);
                if after.errors.is_empty()
                    && after.warnings.is_empty()
                    && after.craft.len() <= before.craft.len()
                {
                    if let Some(b) = best.as_mut() {
                        b.source = source;
                        b.rounds += 1;
                    }
                }
            }
        }
    }
    best.map(|mut b| {
        if b.summary.is_empty() {
            b.summary = "a new take".into();
        }
        b
    })
    .ok_or_else(|| {
        format!(
            "Claude's drafts never loaded ({} tries). Last problem: {}",
            MAX_ROUNDS,
            last_errors.first().map_or("none reported", String::as_str)
        )
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct Script {
        replies: RefCell<Vec<String>>,
        prompts: RefCell<Vec<String>>,
    }

    impl Script {
        fn new(replies: &[String]) -> Self {
            let mut r = replies.to_vec();
            r.reverse();
            Self {
                replies: RefCell::new(r),
                prompts: RefCell::new(Vec::new()),
            }
        }
    }

    impl Backend for Script {
        fn ask(&self, _system: &str, prompt: &str, _cancel: &AtomicBool) -> Result<String, String> {
            self.prompts.borrow_mut().push(prompt.to_string());
            self.replies
                .borrow_mut()
                .pop()
                .ok_or_else(|| "out of replies".to_string())
        }
    }

    fn good() -> String {
        let song = crate::cli::STYLES[0].2;
        format!("SUMMARY: a house track\n\n```doinu\n{song}```\n")
    }

    #[test]
    fn the_song_and_summary_come_out_of_a_reply() {
        let (summary, song) =
            extract("Sure!\nSUMMARY: slow and blue\n```doinu\nbpm 80\nkey A minor\n```\nEnjoy");
        assert_eq!(summary, "slow and blue");
        assert_eq!(song, "bpm 80\nkey A minor\n");
        let (_, cut) = extract("SUMMARY: x\n```doinu\nbpm 90\n");
        assert_eq!(cut, "bpm 90\n");
        let (_, bare) = extract("bpm 70\n");
        assert_eq!(bare, "bpm 70\n");
    }

    #[test]
    fn a_clean_draft_is_accepted_at_once() {
        let backend = Script::new(&[good()]);
        let mut stages = Vec::new();
        let req = Request {
            prompt: "house please".into(),
            current: None,
            polish: false,
        };
        let out = compose(&backend, &req, &AtomicBool::new(false), &mut |s| {
            stages.push(s)
        })
        .unwrap();
        assert_eq!((out.rounds, out.summary.as_str()), (1, "a house track"));
        assert!(out.left.is_empty(), "{:?}", out.left);
        assert_eq!(
            stages,
            [
                Stage::Writing {
                    round: 1,
                    fixing: 0
                },
                Stage::Checking { round: 1 }
            ]
        );
        assert!(backend.prompts.borrow()[0].contains("The tracker is empty"));
    }

    #[test]
    fn a_broken_draft_goes_back_with_its_errors() {
        let broken = "SUMMARY: oops\n```doinu\nbpm 120\ninst k kick.nope\n```\n".to_string();
        let backend = Script::new(&[broken, good()]);
        let req = Request {
            prompt: "house please".into(),
            current: Some("bpm 100\n".into()),
            polish: false,
        };
        let out = compose(&backend, &req, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(out.rounds, 2);
        let prompts = backend.prompts.borrow();
        assert!(
            prompts[0].contains("bpm 100"),
            "the current song is sent along"
        );
        assert!(
            prompts[1].contains("unknown sound `kick.nope`"),
            "{}",
            prompts[1]
        );
    }

    #[test]
    fn a_clean_draft_gets_one_producers_pass_and_a_worse_one_is_refused() {
        // A bare loop: clean, but with plenty for a producer to say.
        let plain = "SUMMARY: a loop\n```doinu\nbpm 120\nkey A minor\ninst kick kick.909 level=-6\ninst lead lead.saw\nprog p i | VI | III | VII\npattern a\n  kick x... x... x... x...\n  lead 1 . 3 . 5 . 3 .\nsong\n  one: a prog=p -lead\n  two: a prog=p\n  three: a prog=p\n  four: a prog=p -lead\n```\n".to_string();
        let (_, source) = extract(&plain);
        let before = review(&source);
        assert!(before.errors.is_empty(), "{:?}", before.errors);
        if !before.warnings.is_empty() {
            // The loop must be clean for this test to mean anything.
            panic!("{:?}", before.warnings);
        }
        assert!(
            before
                .craft
                .iter()
                .any(|n| n.contains("kick plays in every section")),
            "{:?}",
            before.craft
        );
        assert!(before.report.contains("spectrum"));

        let req = Request {
            prompt: "a loop".into(),
            current: None,
            polish: true,
        };
        let backend = Script::new(&[plain.clone(), good()]);
        let mut stages = Vec::new();
        let out = compose(&backend, &req, &AtomicBool::new(false), &mut |s| {
            stages.push(s)
        })
        .unwrap();
        assert!(stages.iter().any(|s| matches!(s, Stage::Polishing { .. })));
        assert_eq!(out.rounds, 2);
        assert!(
            out.source.contains("title"),
            "the polished song replaced the loop"
        );
        assert_eq!(out.summary, "a loop");
        assert!(backend.prompts.borrow()[1].contains("A producer's notes"));
        assert!(backend.prompts.borrow()[0].contains("here is a finished house song"));

        let broken = "SUMMARY: x\n```doinu\ninst k kick.nope\n```\n".to_string();
        let backend = Script::new(&[plain, broken]);
        let out = compose(&backend, &req, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(out.rounds, 1, "a pass that breaks the song is thrown away");
    }

    #[test]
    fn recordings_are_summarised_and_the_matching_ones_listed() {
        let files: Vec<String> = [
            "clap.wav",
            "uzu/bd/one.wav",
            "uzu/bd/two.wav",
            "uzu/sd/snare.wav",
            "vcsl/grandpiano/note_C4.wav",
            "vcsl/harp/pluck_D3.wav",
        ]
        .map(String::from)
        .to_vec();
        let all = sample_overview(&files);
        assert!(all.contains("uzu/ — 3 files: bd (2), sd (1)"), "{all}");
        assert!(
            all.contains("vcsl/ — 2 files: grandpiano (1), harp (1)"),
            "{all}"
        );
        let found = matching_samples("a sad song with a grand piano from vcsl", &files);
        assert!(
            found.contains("vcsl/grandpiano/\n    note_C4.wav"),
            "{found}"
        );
        assert!(
            found.contains("clap.wav"),
            "files beside the song are always listed: {found}"
        );
        assert!(!found.contains("snare.wav"), "{found}");
        let none = matching_samples("techno", &files[1..]);
        assert!(none.is_empty(), "{none}");
    }

    #[test]
    fn drafts_that_never_load_are_not_applied() {
        let broken = "SUMMARY: oops\n```doinu\ninst k kick.nope\n```\n".to_string();
        let backend = Script::new(&vec![broken; MAX_ROUNDS]);
        let req = Request {
            prompt: "anything".into(),
            current: None,
            polish: false,
        };
        let err = compose(&backend, &req, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert!(err.contains("never loaded"), "{err}");
    }

    #[test]
    fn the_system_prompt_carries_the_language_and_the_sounds() {
        let s = system_prompt();
        assert!(s.contains("SUMMARY:") && s.contains("kick.808") && s.contains("## Progressions"));
    }
}
