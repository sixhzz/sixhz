//! For speakers that are not where they should be: a delay and a polarity for each, and the bass
//! sent to a subwoofer, which also relieves small speakers of it. Works on mono and stereo, after
//! everything else that shapes the sound.

use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_1_SQRT_2, TAU};
use std::ops::RangeInclusive;

/// In milliseconds. Ten of them are 3.4 m.
pub const DELAY: RangeInclusive<f32> = 0.0..=30.0;
/// Where the subwoofer takes over, in hertz.
pub const HERTZ: RangeInclusive<f32> = 40.0..=200.0;
/// The level of the subwoofer in decibels. Never up: the bass could be cut.
pub const LEVEL: RangeInclusive<f32> = -24.0..=0.0;
/// Centimetres that sound goes in a millisecond.
pub const CM_PER_MS: f32 = 34.3;

/// The left, the right and the subwoofer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Speakers {
    /// In milliseconds.
    pub delay: [f32; 3],
    pub invert: [bool; 3],
    /// Sends the bass to a subwoofer, on a device with an output for it.
    pub sub: bool,
    pub hz: f32,
    pub level: f32,
}

impl Default for Speakers {
    fn default() -> Self {
        Speakers {
            delay: [0.0; 3],
            invert: [false; 3],
            sub: false,
            hz: 80.0,
            level: 0.0,
        }
    }
}

fn clean(v: f32, range: RangeInclusive<f32>, otherwise: f32) -> f32 {
    if v.is_finite() {
        v.clamp(*range.start(), *range.end())
    } else {
        otherwise
    }
}

impl Speakers {
    fn cleaned(self) -> Speakers {
        Speakers {
            delay: self.delay.map(|d| clean(d, DELAY, 0.0)),
            hz: clean(self.hz, HERTZ, 80.0),
            level: clean(self.level, LEVEL, 0.0),
            ..self
        }
    }

    /// True when the left or the right comes later or turned around.
    pub fn aligns(&self) -> bool {
        let s = self.cleaned();
        s.delay[..2] != [0.0; 2] || s.invert[..2] != [false; 2]
    }

    /// True when a device with or without an output for a subwoofer gets another sound.
    pub fn acts(&self, has_sub: bool) -> bool {
        self.aligns() || (self.sub && has_sub)
    }

    /// For the signal path.
    pub fn describe(&self) -> String {
        let s = self.cleaned();
        let mut all = Vec::new();
        for (i, name) in ["esquerda", "direita"].into_iter().enumerate() {
            if s.delay[i] > 0.0 {
                let ms = crate::eq::decimal(s.delay[i].into(), 1);
                all.push(format!("{name} {ms} ms depois"));
            }
            if s.invert[i] {
                all.push(format!("{name} invertida"));
            }
        }
        all.join(", ")
    }
}

/// How a device with an output for a subwoofer lays out its channels: how many, and which of them
/// go to it. The first two are the left and the right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub channels: usize,
    sub: [usize; 2],
}

/// The speaker of the bass in the channel masks of Windows.
const LOW: u32 = 0x8;

impl Layout {
    /// From the channels of a device and its mask. None without a place for a subwoofer.
    pub fn of(channels: u16, mask: u32) -> Option<Layout> {
        let channels = usize::from(channels);
        let place = (mask & (LOW - 1)).count_ones() as usize;
        match channels {
            3.. if mask & LOW != 0 && place >= 2 && place < channels => Some(Layout {
                channels,
                sub: [place; 2],
            }),
            // Interfaces with more outputs than two, which have no name for them.
            4.. => Some(Layout {
                channels,
                sub: [2, 3],
            }),
            _ => None,
        }
    }
}

/// Second order, direct form II transposed.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    /// Half of a Linkwitz-Riley crossover: two in a row are 24 dB an octave.
    fn new(high: bool, hz: f64, rate: f64) -> Biquad {
        let turn = TAU * hz.min(rate * 0.45) / rate;
        let (cos, alpha) = (turn.cos(), turn.sin() * FRAC_1_SQRT_2);
        let middle = if high { -(1.0 + cos) } else { 1.0 - cos };
        let side = middle.abs() / 2.0;
        let all = 1.0 + alpha;
        Biquad {
            b: [side / all, middle / all, side / all],
            a: [-2.0 * cos / all, (1.0 - alpha) / all],
            z: [0.0; 2],
        }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }

    /// In silence the memory shrinks for ever, and such tiny numbers are slow.
    fn settle(&mut self) {
        self.z
            .iter_mut()
            .filter(|z| z.abs() < 1e-9)
            .for_each(|z| *z = 0.0);
    }
}

/// One speaker: its filters, when there is a crossover, then its delay.
#[derive(Clone, Default)]
struct Way {
    filters: Option<[Biquad; 2]>,
    gain: f64,
    past: Vec<f64>,
    at: usize,
}

impl Way {
    fn run(&mut self, x: f64) -> f64 {
        let x = match &mut self.filters {
            Some([a, b]) => b.run(a.run(x)),
            None => x,
        } * self.gain;
        if self.past.is_empty() {
            return x;
        }
        let late = std::mem::replace(&mut self.past[self.at], x);
        self.at = (self.at + 1) % self.past.len();
        late
    }
}

/// All of them with one choice of the listener.
#[derive(Clone)]
struct Ways {
    set: Speakers,
    all: [Way; 3],
}

impl Ways {
    fn new(set: Speakers, sub: bool, rate: f64) -> Ways {
        let way = |i: usize| {
            let filter = Biquad::new(i < 2, set.hz.into(), rate);
            let level = if i == 2 {
                10f64.powf(f64::from(set.level) / 20.0)
            } else {
                1.0
            };
            let late = (f64::from(set.delay[i]) * rate / 1000.0).round() as usize;
            Way {
                filters: (sub && set.sub).then_some([filter; 2]),
                gain: if set.invert[i] { -level } else { level },
                past: vec![0.0; late],
                at: 0,
            }
        };
        Ways {
            set,
            all: [0, 1, 2].map(way),
        }
    }

    fn run(&mut self, left: f64, right: f64) -> [f64; 3] {
        let [l, r, sub] = &mut self.all;
        [l.run(left), r.run(right), sub.run((left + right) / 2.0)]
    }
}

pub struct Aligner {
    rate: f64,
    wanted: Speakers,
    now: Ways,
    /// What it was before a change, which fades out, and the frames left of that.
    before: Option<(Ways, usize)>,
    layout: Option<Layout>,
    /// The device has a left and a right.
    able: bool,
    out: Vec<i32>,
}

impl Default for Aligner {
    fn default() -> Self {
        Aligner::new(44_100, 2, None)
    }
}

impl Aligner {
    /// For a device with so many channels at `rate`, with the place of its subwoofer when there is
    /// one and it is wanted.
    pub fn new(rate: u32, channels: u16, layout: Option<Layout>) -> Aligner {
        let set = Speakers::default();
        Aligner {
            rate: rate.into(),
            wanted: set,
            now: Ways::new(set, layout.is_some(), rate.into()),
            before: None,
            layout,
            able: channels >= 2,
            out: Vec::new(),
        }
    }

    pub fn set(&mut self, speakers: Speakers) {
        self.wanted = speakers.cleaned();
    }

    /// Forgets the sound before. What was chosen meanwhile acts at once.
    pub fn forget(&mut self) {
        self.now = Ways::new(self.wanted, self.layout.is_some(), self.rate);
        self.before = None;
    }

    /// Frames that still come out after the music ends.
    pub fn tail(&self) -> usize {
        self.now.all.iter().map(|w| w.past.len()).max().unwrap_or(0)
    }

    /// True while the samples should not come through here.
    pub fn is_idle(&self) -> bool {
        let still = !self.wanted.aligns() && !self.now.set.aligns() && self.before.is_none();
        self.layout.is_none() && (still || !self.able)
    }

    /// The channels it gives.
    pub fn channels(&self) -> usize {
        self.layout.map_or(2, |l| l.channels)
    }

    pub fn layout(&self) -> Option<Layout> {
        self.layout
    }

    /// Takes frames of one or two channels.
    pub fn run(&mut self, samples: &[i32], channels: usize) -> &[i32] {
        if self.before.is_none() && self.now.set != self.wanted {
            let new = Ways::new(self.wanted, self.layout.is_some(), self.rate);
            let old = std::mem::replace(&mut self.now, new);
            self.before = Some((old, (self.rate / 50.0) as usize));
        }
        self.out.clear();
        let out = self.channels();
        let slope = 50.0 / self.rate;
        for frame in samples.chunks_exact(channels) {
            let [left, right] = [0, channels - 1].map(|c| f64::from(frame[c]));
            let mut sound = self.now.run(left, right);
            if let Some((old, frames)) = &mut self.before {
                let part = *frames as f64 * slope;
                for (new, old) in sound.iter_mut().zip(old.run(left, right)) {
                    *new += (old - *new) * part.min(1.0);
                }
                *frames -= 1;
                if *frames == 0 {
                    self.before = None;
                }
            }
            // Out of range becomes the loudest value, not noise.
            let [left, right, sub] = sound.map(|v| v.round() as i32);
            let at = self.out.len();
            self.out.resize(at + out, 0);
            let frame = &mut self.out[at..];
            (frame[0], frame[1]) = (left, right);
            if let Some(layout) = self.layout
                && self.now.set.sub
            {
                layout.sub.iter().for_each(|&i| frame[i] = sub);
            }
        }
        for filter in self
            .now
            .all
            .iter_mut()
            .flat_map(|w| w.filters.iter_mut().flatten())
        {
            filter.settle();
        }
        &self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn tone(hz: f64, frames: usize) -> Vec<i32> {
        (0..frames)
            .flat_map(|i| {
                let v = (TAU * hz * i as f64 / f64::from(RATE)).sin() * 1e9;
                [v as i32; 2]
            })
            .collect()
    }

    /// The level of one channel against the tone that went in, in decibels, once it is steady.
    fn level(out: &[i32], channels: usize, c: usize) -> f64 {
        let frames = out.len() / channels;
        let late = out.chunks_exact(channels).skip(frames / 2);
        let power: f64 = late.map(|f| f64::from(f[c]).powi(2)).sum::<f64>() / (frames / 2) as f64;
        10.0 * (power / 0.5e18).log10()
    }

    fn with(set: Speakers, layout: Option<Layout>) -> Aligner {
        let mut a = Aligner::new(RATE, 2, layout);
        a.set(set);
        a.forget();
        a
    }

    #[test]
    fn the_bass_goes_to_the_subwoofer_and_the_rest_to_the_speakers() {
        let surround = Layout::of(6, 0x3F).unwrap();
        let set = Speakers {
            sub: true,
            level: -6.0,
            ..Default::default()
        };
        let run = |hz: f64| with(set, Some(surround)).run(&tone(hz, 48_000), 2).to_vec();
        let low = run(30.0);
        assert!(level(&low, 6, 0) < -30.0 && (level(&low, 6, 3) + 6.2).abs() < 0.3);
        let high = run(400.0);
        assert!(level(&high, 6, 1).abs() < 0.1 && level(&high, 6, 3) < -50.0);
        // Both are 6 dB down where they meet.
        let middle = run(80.0);
        assert!((level(&middle, 6, 0) + 6.0).abs() < 0.1);
        assert!((level(&middle, 6, 3) + 12.0).abs() < 0.1);
        // The centre and the back stay silent.
        assert!(low.chunks(6).all(|f| (f[2], f[4], f[5]) == (0, 0, 0)));

        // Where the subwoofer is on other devices.
        assert_eq!(Layout::of(3, 0xB).unwrap().sub, [2, 2]);
        assert_eq!(Layout::of(4, 0x33).unwrap().sub, [2, 3]);
        assert_eq!(Layout::of(8, 0x63F).unwrap().sub, [3, 3]);
        assert_eq!(Layout::of(2, 0x3), None);
        assert_eq!(Layout::of(3, 0x7), None);
        // Without a place for it the speakers keep their bass.
        let alone = with(set, None);
        assert!(alone.is_idle() && alone.channels() == 2);
    }

    #[test]
    fn a_speaker_comes_later_or_turned_around() {
        let set = Speakers {
            delay: [0.0, 10.0, 0.0],
            invert: [true, false, false],
            ..Default::default()
        };
        assert!(set.acts(false) && !Speakers::default().acts(true));
        assert_eq!(set.describe(), "esquerda invertida, direita 10,0 ms depois");
        let mut a = with(set, None);
        assert!(!a.is_idle());
        assert_eq!(a.tail(), 480);
        let sound = tone(300.0, 4800);
        let out = a.run(&sound, 2).to_vec();
        for i in 0..4800 {
            assert_eq!(out[2 * i], -sound[2 * i]);
            let late = i.checked_sub(480).map_or(0, |j| sound[2 * j + 1]);
            assert_eq!(out[2 * i + 1], late);
        }
        // A mono file goes to both.
        let out = with(set, None).run(&[5, 6], 1).to_vec();
        assert_eq!(out, [-5, 0, -6, 0]);
    }

    #[test]
    fn a_change_is_heard_without_a_click() {
        let mut a = with(Speakers::default(), None);
        let sound = tone(100.0, 9600);
        let (first, rest) = sound.split_at(2 * 3000);
        a.set(Speakers {
            invert: [true, false, false],
            delay: [0.0, 4.0, 0.0],
            ..Default::default()
        });
        assert!(!a.is_idle(), "the change waits for ever");
        let mut out = a.run(first, 2).to_vec();
        out.extend(a.run(rest, 2));
        let jump = |c: usize| {
            let side: Vec<i32> = out.iter().skip(c).step_by(2).copied().collect();
            side.windows(2).map(|w| w[0].abs_diff(w[1])).max().unwrap()
        };
        // The tone itself moves 13 million from one sample to the next.
        assert!(
            jump(0) < 20_000_000 && jump(1) < 20_000_000,
            "{} {}",
            jump(0),
            jump(1)
        );
        a.set(Speakers::default());
        a.run(&tone(100.0, 4800), 2);
        assert!(a.is_idle());
    }

    #[test]
    fn nonsense_from_a_damaged_file_is_replaced() {
        let set = Speakers {
            delay: [f32::NAN, 1e9, -4.0],
            hz: 0.0,
            level: 40.0,
            sub: true,
            ..Default::default()
        };
        let s = set.cleaned();
        assert_eq!(s.delay, [0.0, *DELAY.end(), 0.0]);
        assert_eq!((s.hz, s.level), (*HERTZ.start(), 0.0));
    }
}
