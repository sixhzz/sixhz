//! "Slowed + reverb" and its opposite: plays a track slower or faster, with the pitch following as
//! on a record, and puts it in a larger room. It works on what the decoder reads, so it is heard
//! the same on every output, and the volume and its limits still come after it.

use crate::resample::Resampler;
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

/// In percent of the speed of the file.
pub const SPEEDS: RangeInclusive<u8> = 50..=150;
/// Room for what the filter and the reverb add to a track that is already as loud as it can be.
const ROOM: f64 = 0.86;

/// Both in percent. The usual ones change nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effect {
    pub speed: u8,
    pub reverb: u8,
}

impl Default for Effect {
    fn default() -> Self {
        Effect {
            speed: 100,
            reverb: 0,
        }
    }
}

const fn made(speed: u8, reverb: u8) -> Effect {
    Effect { speed, reverb }
}

impl Effect {
    pub const PRESETS: [(Effect, &str); 5] = [
        (made(100, 0), "Normal"),
        (made(85, 40), "Slowed + reverb"),
        (made(75, 60), "Super slowed"),
        (made(120, 0), "Sped up"),
        (made(100, 40), "Só reverb"),
    ];

    /// The presets, and those of `more` that are none of them, each with its name.
    pub fn offered(more: [Effect; 2]) -> Vec<(Effect, String)> {
        let mut all: Vec<_> = (Self::PRESETS.iter())
            .map(|(e, name)| (*e, name.to_string()))
            .collect();
        for effect in more.map(Effect::sane) {
            if all.iter().all(|a| a.0 != effect) {
                let name = format!("{}%, reverb {}%", effect.speed, effect.reverb);
                all.push((effect, name));
            }
        }
        all
    }

    /// What a damaged file may hold becomes something that can be played.
    pub fn sane(self) -> Effect {
        made(
            self.speed.clamp(*SPEEDS.start(), *SPEEDS.end()),
            self.reverb.min(100),
        )
    }

    pub fn is_on(self) -> bool {
        self != Effect::default()
    }

    /// Seconds of the track in each second that is heard.
    pub fn pace(self) -> f64 {
        f64::from(self.sane().speed) / 100.0
    }

    /// What goes after the title of a copy made with it.
    pub fn suffix(self) -> &'static str {
        match (self.speed, self.reverb) {
            (100, 0) => "",
            (100, _) => " (reverb)",
            (..100, 0) => " (slowed)",
            (..100, _) => " (slowed + reverb)",
            (_, 0) => " (sped up)",
            (_, _) => " (sped up + reverb)",
        }
    }

    /// The steps of the signal path that it adds.
    pub fn describe(self) -> Vec<(&'static str, String)> {
        let mut all = Vec::new();
        if self.speed != 100 {
            let how = if self.speed < 100 {
                "mais lento e mais grave"
            } else {
                "mais rápido e mais agudo"
            };
            all.push(("Velocidade", format!("{}%, {how}", self.speed)));
        }
        if self.reverb > 0 {
            all.push(("Reverb", format!("{}%", self.reverb)));
        }
        all
    }
}

/// Applies an effect to the sound of one track after another.
pub struct Warp {
    effect: Effect,
    rate: u32,
    channels: usize,
    pace: Option<Resampler>,
    echo: Option<Echo>,
    input: Vec<i32>,
}

impl Warp {
    /// `None` when there is nothing to do.
    pub fn new(effect: Effect, rate: u32, channels: u16) -> Option<Warp> {
        let effect = effect.sane();
        let channels = usize::from(channels);
        if !effect.is_on() || channels == 0 || rate == 0 {
            return None;
        }
        let pace = match effect.speed {
            100 => None,
            // Read as if it had been recorded at that part of its rate.
            speed => Some(Resampler::new(speed.into(), 100, channels)?),
        };
        Some(Warp {
            effect,
            rate,
            channels,
            pace,
            echo: (effect.reverb > 0).then(|| Echo::new(effect.reverb, rate, channels)),
            input: Vec::new(),
        })
    }

    /// True when it can go on with sound like this, from where it is.
    pub fn takes(&self, rate: u32, channels: u16) -> bool {
        (self.rate, self.channels) == (rate, usize::from(channels))
    }

    pub fn pace(&self) -> f64 {
        self.effect.pace()
    }

    pub fn run(&mut self, samples: &[i32]) -> Vec<i32> {
        self.input.clear();
        // `as` saturates, but nothing gets louder here.
        let softer = samples.iter().map(|&s| (f64::from(s) * ROOM) as i32);
        self.input.extend(softer);
        let mut out = match &mut self.pace {
            Some(pace) => {
                pace.push(&self.input);
                pace.take(usize::MAX).to_vec()
            }
            None => std::mem::take(&mut self.input),
        };
        if let Some(echo) = &mut self.echo {
            echo.run(&mut out);
        }
        out
    }

    /// What is still on its way when the sound ends, with the reverb dying away.
    pub fn finish(&mut self) -> Vec<i32> {
        let mut out = Vec::new();
        if let Some(pace) = &mut self.pace {
            pace.finish();
            out = pace.take(usize::MAX).to_vec();
        }
        if let Some(echo) = &mut self.echo {
            out.resize(out.len() + self.rate as usize * 3 * self.channels, 0);
            echo.run(&mut out);
        }
        out
    }
}

/// The delays of Freeverb, in frames at 44.1 kHz. The right side has them a little longer, which
/// is what makes the room wide.
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const PASSES: [usize; 4] = [556, 441, 341, 225];
const WIDER: usize = 23;
/// How much of the sound comes back from the walls, and how much of the treble they take.
const WALLS: f32 = 0.86;
const DAMP: f32 = 0.35;
const INTO: f32 = 0.015;

struct Comb {
    line: Vec<f32>,
    at: usize,
    low: f32,
}

impl Comb {
    fn next(&mut self, input: f32) -> f32 {
        let out = self.line[self.at];
        self.low = out * (1.0 - DAMP) + self.low * DAMP;
        // Too small to hear, and slow for the processor.
        if self.low.abs() < 1e-20 {
            self.low = 0.0;
        }
        self.line[self.at] = input + self.low * WALLS;
        self.at = (self.at + 1) % self.line.len();
        out
    }
}

struct Pass {
    line: Vec<f32>,
    at: usize,
}

impl Pass {
    fn next(&mut self, input: f32) -> f32 {
        let old = self.line[self.at];
        let kept = input + old * 0.5;
        self.line[self.at] = if kept.abs() < 1e-20 { 0.0 } else { kept };
        self.at = (self.at + 1) % self.line.len();
        old - input
    }
}

struct Side {
    combs: Vec<Comb>,
    passes: Vec<Pass>,
}

impl Side {
    fn new(rate: u32, wider: usize) -> Side {
        let long = |frames: usize| {
            let frames = (frames + wider) as f64 * f64::from(rate) / 44_100.0;
            vec![0.0; (frames as usize).max(1)]
        };
        Side {
            combs: (COMBS.iter())
                .map(|&n| Comb {
                    line: long(n),
                    at: 0,
                    low: 0.0,
                })
                .collect(),
            passes: (PASSES.iter())
                .map(|&n| Pass {
                    line: long(n),
                    at: 0,
                })
                .collect(),
        }
    }

    fn next(&mut self, input: f32) -> f32 {
        let all: f32 = self.combs.iter_mut().map(|c| c.next(input)).sum();
        self.passes.iter_mut().fold(all, |s, p| p.next(s))
    }
}

/// The reverb. Of a file with more than two channels, the front ones get it.
struct Echo {
    sides: Vec<Side>,
    channels: usize,
    dry: f32,
    wet: f32,
}

impl Echo {
    fn new(percent: u8, rate: u32, channels: usize) -> Echo {
        let much = f32::from(percent) / 100.0;
        Echo {
            sides: (0..channels.min(2))
                .map(|side| Side::new(rate, side * WIDER))
                .collect(),
            channels,
            dry: 1.0 - 0.45 * much,
            wet: 2.2 * much,
        }
    }

    fn run(&mut self, samples: &mut [i32]) {
        let count = self.sides.len() as f32;
        for frame in samples.chunks_exact_mut(self.channels) {
            let front = &frame[..self.sides.len()];
            let input = front.iter().map(|&s| s as f32).sum::<f32>() / count * 2.0 * INTO;
            for (sample, side) in frame.iter_mut().zip(&mut self.sides) {
                let wet = side.next(input) * self.wet;
                // In 64 bits, so that what is dry keeps all of its own.
                let sum = f64::from(*sample) * f64::from(self.dry) + f64::from(wet);
                *sample = sum.round() as i32;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn tone(hz: f64, rate: u32, seconds: f64) -> Vec<i32> {
        let frames = (f64::from(rate) * seconds) as usize;
        let at = |i: usize| (i as f64 * hz / f64::from(rate) * TAU).sin() * f64::from(1 << 29);
        (0..frames).flat_map(|i| [at(i) as i32; 2]).collect()
    }

    /// How often the left side goes up through zero in a second.
    fn hertz(samples: &[i32], rate: u32) -> f64 {
        let left: Vec<i32> = samples.iter().step_by(2).copied().collect();
        let ups = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        ups as f64 * f64::from(rate) / left.len() as f64
    }

    #[test]
    fn slower_is_longer_and_lower_and_faster_the_other_way() {
        for (speed, rate) in [(85, 44_100), (75, 96_000), (120, 48_000), (150, 44_100)] {
            let input = tone(1000.0, rate, 2.0);
            let mut warp = Warp::new(made(speed, 0), rate, 2).unwrap();
            let mut out = Vec::new();
            for part in input.chunks(8820) {
                out.extend(warp.run(part));
            }
            out.extend(warp.finish());
            let pace = f64::from(speed) / 100.0;
            let long = out.len() as f64 / input.len() as f64;
            assert!((long - 1.0 / pace).abs() < 1e-4, "{speed}: {long}");
            let hz = hertz(&out, rate);
            assert!((hz - 1000.0 * pace).abs() < 2.0, "{speed}: {hz}");
            assert_eq!(warp.pace(), pace);
        }
    }

    #[test]
    fn the_reverb_goes_on_after_the_sound_and_dies_away() {
        let mut warp = Warp::new(made(100, 100), 44_100, 2).unwrap();
        warp.run(&tone(440.0, 44_100, 1.0));
        let tail = warp.finish();
        let loud = |part: &[i32]| part.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let second = 88_200;
        let (first, last) = (
            loud(&tail[..second / 10]),
            loud(&tail[tail.len() - second..]),
        );
        assert!(first > 1 << 22, "{first}");
        assert!(last < first / 100, "{first} {last}");
        // Each side has a room of its own.
        assert!(tail[..second].chunks(2).any(|f| f[0] != f[1]));
    }

    #[test]
    fn a_track_as_loud_as_can_be_does_not_wrap_around() {
        for (preset, name) in Effect::PRESETS {
            let Some(mut warp) = Warp::new(preset, 44_100, 2) else {
                assert_eq!(name, "Normal");
                continue;
            };
            let full: Vec<i32> = (tone(200.0, 44_100, 1.0).iter())
                .map(|s| s.saturating_mul(4))
                .collect();
            let out = warp.run(&full);
            // A wrap would be a jump from one end to the other.
            let jump = out.chunks(2).map(|f| f[0]).collect::<Vec<_>>();
            let most = (jump.windows(2))
                .map(|w| (i64::from(w[0]) - i64::from(w[1])).abs())
                .max();
            assert!(most < Some(1 << 30), "{name}: {most:?}");
        }
    }

    #[test]
    fn silence_stays_silent_and_normal_does_nothing() {
        assert!(Warp::new(Effect::default(), 44_100, 2).is_none());
        let mut warp = Warp::new(made(85, 40), 44_100, 2).unwrap();
        assert!(warp.run(&vec![0; 44_100]).iter().all(|&s| s == 0));
        // One channel, and more than two.
        for channels in [1u16, 6] {
            let mut warp = Warp::new(made(90, 30), 48_000, channels).unwrap();
            let out = warp.run(&vec![1 << 28; 4800 * usize::from(channels)]);
            assert_eq!(out.len() % usize::from(channels), 0);
        }
    }

    #[test]
    fn a_damaged_choice_can_still_be_played() {
        let odd = made(0, 255).sane();
        assert_eq!((odd.speed, odd.reverb), (50, 100));
        assert_eq!(made(85, 40).suffix(), " (slowed + reverb)");
        assert_eq!(made(120, 0).suffix(), " (sped up)");
        assert_eq!(Effect::default().suffix(), "");
        assert!(Effect::default().describe().is_empty());
        let offered = Effect::offered([made(85, 40), made(90, 10)]);
        assert_eq!(offered.len(), Effect::PRESETS.len() + 1);
        assert_eq!(offered.last().unwrap().1, "90%, reverb 10%");
    }
}
