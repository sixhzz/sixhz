//! Crossfade: the end of a track goes out while the next one comes in. It works on what the
//! decoder reads, so it is heard the same on every output.

use crate::decode::PcmFormat;
use crate::player::Chunk;
use crate::resample::{self, Resampler};
use std::f64::consts::FRAC_PI_2;

/// The longest, in seconds.
pub const MOST: u8 = 12;
/// Shorter than this there is nothing to hear of it.
const LEAST: f64 = 0.05;

impl Chunk {
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.format.channels.max(1))
    }

    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / f64::from(self.format.rate.max(1))
    }
}

/// What is left of a track that goes out, in the format of the one that comes in.
pub struct Blend {
    old: Vec<i32>,
    channels: usize,
    /// Frames of both, and those already mixed.
    frames: usize,
    at: usize,
    /// The level of the old track next to that of the new one, which is applied after this.
    ratio: f64,
}

impl Blend {
    /// Mixes the last `seconds` of `tail` into the track that begins with `first`. Gives back what
    /// plays before it as it is: all of `tail` when the two cannot be mixed.
    pub fn new(tail: Vec<Chunk>, first: &Chunk, seconds: f64) -> (Vec<Chunk>, Option<Blend>) {
        let Some(format) = tail.first().map(|c| c.format) else {
            return (tail, None);
        };
        let have: f64 = tail.iter().map(Chunk::seconds).sum();
        let seconds = seconds.min(have);
        let same = tail.iter().all(|c| c.format == format);
        if seconds < LEAST || !same || !meet(format, first.format) {
            return (tail, None);
        }
        // The level was set for the whole track.
        let ratio = tail[0].level / first.level;
        let channels = usize::from(format.channels);
        let all: usize = tail.iter().map(Chunk::frames).sum();
        let mut before = all - ((seconds * f64::from(format.rate)) as usize).min(all);
        let mut old = Vec::new();
        let mut whole = Vec::new();
        for mut c in tail {
            let keep = before.min(c.frames());
            before -= keep;
            old.extend_from_slice(&c.samples[keep * channels..]);
            c.samples.truncate(keep * channels);
            if keep > 0 {
                whole.push(c);
            }
        }
        // A resampler begins as if there had been silence: it gets some of the sound before too.
        let step = resample::step(format.rate, first.format.rate);
        let pieces = (format.rate / 50).div_ceil(step.0);
        let lead = (pieces * step.0) as usize * channels;
        let before: Vec<i32> = match whole.last() {
            Some(c) if format.rate != first.format.rate && c.samples.len() >= lead => {
                c.samples[c.samples.len() - lead..].to_vec()
            }
            _ => Vec::new(),
        };
        let skip = if before.is_empty() {
            0
        } else {
            pieces * step.1
        };
        let mut old = convert([before, old].concat(), format, first.format);
        old.drain(..(skip as usize * usize::from(first.format.channels)).min(old.len()));
        let channels = usize::from(first.format.channels);
        let blend = Blend {
            frames: old.len() / channels,
            old,
            channels,
            at: 0,
            ratio,
        };
        (whole, Some(blend))
    }

    pub fn is_over(&self) -> bool {
        self.at >= self.frames
    }

    /// Both at equal power, so that the loudness does not dip in the middle.
    pub fn mix(&mut self, chunk: &mut Chunk) {
        if self.is_over() {
            return;
        }
        chunk.mixed = true;
        let old = self.old[self.at * self.channels..].chunks(self.channels);
        let mut at = self.at;
        for (new, old) in chunk.samples.chunks_mut(self.channels).zip(old) {
            let (up, down) = ((at as f64 + 0.5) / self.frames as f64 * FRAC_PI_2).sin_cos();
            for (n, &o) in new.iter_mut().zip(old) {
                // `as` saturates: too loud is cut at the top.
                *n = (f64::from(*n) * up + f64::from(o) * down * self.ratio).round() as i32;
            }
            at += 1;
        }
        self.at = at;
    }
}

/// True when the sound of one format can be mixed into the other.
fn meet(from: PcmFormat, to: PcmFormat) -> bool {
    let channels = (from.channels, to.channels);
    (from.channels == to.channels || matches!(channels, (1, 2) | (2, 1)))
        && (from.rate == to.rate || resample::supports(from.rate, to.rate))
}

/// `samples` in the rate and the channels of `to`, which [`meet`] allowed.
fn convert(samples: Vec<i32>, from: PcmFormat, to: PcmFormat) -> Vec<i32> {
    let spread: Vec<i32> = match (from.channels, to.channels) {
        (1, 2) => samples.iter().flat_map(|&s| [s, s]).collect(),
        (2, 1) => (samples.as_chunks::<2>().0.iter())
            .map(|[l, r]| i32::midpoint(*l, *r))
            .collect(),
        _ => samples,
    };
    if from.rate == to.rate {
        return spread;
    }
    let Some(mut r) = Resampler::new(from.rate, to.rate, usize::from(to.channels)) else {
        return Vec::new();
    };
    r.push(&spread);
    r.finish();
    let ready = r.ready();
    r.take(ready).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(uid: u64, rate: u32, channels: u16, start: u64, frames: usize, value: i32) -> Chunk {
        Chunk {
            generation: 1,
            uid,
            turn: 0,
            format: PcmFormat {
                dsd: None,
                rate,
                channels,
                bits: Some(16),
            },
            start,
            samples: vec![value; frames * usize::from(channels)],
            level: 1.0,
            end: false,
            mixed: false,
            pace: 1.0,
        }
    }

    #[test]
    fn one_goes_out_as_the_other_comes_in() {
        let tail = vec![
            chunk(1, 1000, 2, 0, 600, 1 << 28),
            chunk(1, 1000, 2, 600, 600, 1 << 28),
        ];
        let mut first = chunk(2, 1000, 2, 0, 700, 0);
        let (before, blend) = Blend::new(tail, &first, 0.5);
        let mut blend = blend.unwrap();
        assert_eq!(before.iter().map(Chunk::frames).sum::<usize>(), 700);
        assert!(before.iter().all(|c| c.uid == 1 && !c.mixed));
        blend.mix(&mut first);
        assert!(blend.is_over() && first.mixed);
        let left: Vec<i32> = first.samples.iter().step_by(2).copied().collect();
        assert!(left[0] > (1 << 28) - 10_000 && left[499] < 1 << 20);
        assert!(left[..500].is_sorted_by(|a, b| a >= b));
        assert!(left[500..].iter().all(|&s| s == 0), "past the end");
    }

    #[test]
    fn the_level_of_each_is_kept_and_nothing_wraps() {
        let mut tail = vec![chunk(1, 1000, 1, 0, 1000, i32::MAX)];
        tail[0].level = 0.5;
        let mut first = chunk(2, 1000, 1, 0, 1000, i32::MAX);
        let mut blend = Blend::new(tail, &first, 1.0).1.unwrap();
        blend.mix(&mut first);
        assert!((f64::from(first.samples[0]) / f64::from(i32::MAX) - 0.5).abs() < 0.01);
        assert!(first.samples.iter().all(|&s| s > 0));
    }

    #[test]
    fn rates_and_channels_meet_or_both_stay_whole() {
        let tail = vec![chunk(1, 48_000, 1, 0, 48_000, 1 << 20)];
        let first = chunk(2, 44_100, 2, 0, 4410, 0);
        let blend = Blend::new(tail, &first, 1.0).1.unwrap();
        assert!((blend.frames as i64 - 44_100).abs() < 3, "{}", blend.frames);

        let tail = vec![chunk(1, 48_000, 6, 0, 48_000, 7)];
        let (before, blend) = Blend::new(tail, &first, 0.5);
        assert!(blend.is_none());
        assert_eq!(before.iter().map(Chunk::frames).sum::<usize>(), 48_000);
        assert!(before.iter().all(|c| c.uid == 1));
    }
}
