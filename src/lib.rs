//! doinu — a terminal tracker and agentic music station.
//!
//! A song is a text file: instruments named from a built-in sound library,
//! chord progressions, patterns, and an arrangement. [`parse`] reads it,
//! [`compile`] turns it into timed notes, [`engine`] plays them, [`render`]
//! measures them, [`bounce`] writes them to files, and [`analyze`] says what the result sounds like
//! in numbers.

pub mod ai;
pub mod analyze;
pub mod audio;
pub mod bounce;
pub mod cli;
pub mod compile;
pub mod dawproject;
pub mod devices;
pub mod dsp;
pub mod engine;
pub mod export;
pub mod fx;
pub mod instrument;
pub mod live;
pub mod master;
pub mod meter;
pub mod midi;
pub mod model;
pub mod packs;
pub mod parse;
pub mod render;
pub mod reverb;
pub mod sounds;
pub mod strip;
pub mod synth;
pub mod theory;
pub mod tui;
pub mod wav;
pub mod write;
pub mod zip;
