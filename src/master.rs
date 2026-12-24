//! The master chain applied after the fact. It is worked out as one gain per
//! frame from the full mix, so the same gains can be put on every stem — and
//! the stems then add up to the finished master.

use crate::dsp::{db_to_gain, gain_to_db};
use crate::fx::{Glue, LOOKAHEAD, Limiter};
use crate::meter::{Loudness, measure};

/// True peak a finished file stays under, dBTP. Lossy encoders need the room.
pub const CEILING_DB: f32 = -1.0;

const ROUNDS: usize = 10;
/// How far a loudness target may push the mix into the limiter, dB.
const MAX_DRIVE_DB: f32 = 24.0;
/// How close to a loudness target counts as there, LU.
const CLOSE: f32 = 0.1;

#[derive(Clone, Debug)]
pub struct Master {
    gains: Vec<f32>,
    pub loudness: Loudness,
    /// Most the limiter takes off, dB, as a positive number.
    pub limiting: f32,
}

impl Master {
    /// Gain for frame `frame` of the mix.
    pub fn gain(&self, frame: usize) -> f32 {
        self.gains.get(frame).copied().unwrap_or(0.0)
    }

    /// Master a stretch of a stem (or of the mix) beginning at `frame`.
    pub fn apply(&self, frame: usize, samples: &mut [f32]) {
        for (i, s) in samples.chunks_exact_mut(2).enumerate() {
            let g = self.gain(frame + i);
            s[0] *= g;
            s[1] *= g;
        }
    }

    fn applied(&self, mix: &[f32]) -> Vec<f32> {
        let mut out = mix.to_vec();
        self.apply(0, &mut out);
        out
    }
}

/// Limiter gains on top of the compressor's, lined up with their frames.
fn limit(peaks: &[f32], glue: &[f32], drive: f32, ceiling: f32, rate: u32) -> (Vec<f32>, f32) {
    let mut limiter = Limiter::new(rate as f32);
    limiter.ceiling = ceiling;
    let mut gains = Vec::with_capacity(peaks.len());
    for i in 0..peaks.len() + LOOKAHEAD {
        let ahead = match (peaks.get(i), glue.get(i)) {
            (Some(p), Some(g)) => p * g * drive,
            _ => 0.0,
        };
        let g = limiter.step(ahead);
        if let Some(k) = i.checked_sub(LOOKAHEAD) {
            let before = glue[k] * drive;
            // What the smoothed gain leaves over the ceiling is turned down
            // as well, never clipped: clipping would not add up over stems.
            let left = (peaks[k] * before * g / ceiling).max(1.0);
            gains.push(before * g / left);
        }
    }
    (gains, limiter.min_gain)
}

/// Master a mix, optionally to a loudness target, keeping its true peak
/// under `ceiling_db`.
pub fn master(mix: &[f32], rate: u32, lufs: Option<f32>, ceiling_db: f32) -> Master {
    let mut comp = Glue::new(rate as f32);
    let (peaks, glue): (Vec<f32>, Vec<f32>) = mix
        .chunks_exact(2)
        .map(|f| (f[0].abs().max(f[1].abs()), comp.step(f[0], f[1])))
        .unzip();
    let (mut drive_db, mut ceiling) = (0.0f32, db_to_gain(ceiling_db));
    let mut round = 0;
    loop {
        let (gains, min_gain) = limit(&peaks, &glue, db_to_gain(drive_db), ceiling, rate);
        let mut m = Master {
            gains,
            loudness: Loudness {
                integrated: 0.0,
                short_max: 0.0,
                range: 0.0,
                true_peak: 0.0,
            },
            limiting: -gain_to_db(min_gain),
        };
        m.loudness = measure(&m.applied(mix), rate);
        round += 1;
        let over = m.loudness.true_peak - ceiling_db;
        let short = lufs.map_or(0.0, |want| want - m.loudness.integrated);
        let next = if short.is_finite() {
            (drive_db + short).clamp(-60.0, MAX_DRIVE_DB)
        } else {
            drive_db
        };
        let settled = short.abs() <= CLOSE || (next - drive_db).abs() < 0.01;
        if (over <= 0.0 && settled) || round == ROUNDS {
            if over > 0.0 {
                // Out of rounds: the ceiling is a promise, so turn it all down.
                let trim = db_to_gain(-over);
                m.gains.iter_mut().for_each(|g| *g *= trim);
                m.loudness.integrated -= over;
                m.loudness.short_max -= over;
                m.loudness.true_peak = ceiling_db;
            }
            return m;
        }
        if over > 0.0 {
            // Aim a hair under, so the next round lands and does not creep.
            ceiling *= db_to_gain(-over - 0.02);
        }
        if !settled {
            drive_db = next;
        }
    }
}
