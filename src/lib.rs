//! doinu — a terminal tracker and agentic music station.
//!
//! A song is a text file: instruments named from a built-in sound library,
//! chord progressions, patterns, and an arrangement. [`parse`] reads it,
//! [`compile`] turns it into timed notes, [`engine`] plays them, [`render`]
//! bounces them to a file, and [`analyze`] says what the result sounds like
//! in numbers.

pub mod ai;
pub mod analyze;
pub mod audio;
pub mod cli;
pub mod compile;
pub mod dsp;
pub mod engine;
pub mod fx;
pub mod model;
pub mod packs;
pub mod parse;
pub mod render;
pub mod reverb;
pub mod sounds;
pub mod stems;
pub mod synth;
pub mod theory;
pub mod tui;
pub mod write;
