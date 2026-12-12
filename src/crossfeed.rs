//! Crossfeed for headphones: a little of each side, softened and a moment late, reaches the other
//! ear, as it does from speakers. A port of the Bauer stereophonic-to-binaural filter (BS2B) of
//! libbs2b by Boris Mikhaylov, which is under the MIT licence: a low-pass on the crossed path and a
//! high boost on the direct one, so that a centred sound keeps its tone.

use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;

/// How much of each side goes to the other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Crossfeed {
    #[default]
    Off,
    /// The default of libbs2b: 700 Hz, 4.5 dB.
    Soft,
    /// Chu Moy's: 700 Hz, 6 dB.
    Normal,
    /// Jan Meier's: 650 Hz, 9.5 dB.
    Strong,
}

impl Crossfeed {
    pub const ALL: [Crossfeed; 4] = [
        Crossfeed::Off,
        Crossfeed::Soft,
        Crossfeed::Normal,
        Crossfeed::Strong,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Crossfeed::Off => "Desligado",
            Crossfeed::Soft => "Suave",
            Crossfeed::Normal => "Padrão",
            Crossfeed::Strong => "Forte",
        }
    }

    /// The name of its stage in the signal path.
    pub fn stage(self) -> &'static str {
        match self {
            Crossfeed::Off => "Crossfeed",
            Crossfeed::Soft => "Crossfeed (Suave)",
            Crossfeed::Normal => "Crossfeed (Padrão)",
            Crossfeed::Strong => "Crossfeed (Forte)",
        }
    }

    pub fn is_on(self) -> bool {
        self != Crossfeed::Off
    }

    /// The cut of the low-pass in hertz, and how much quieter the crossed side is in decibels.
    fn setting(self) -> Option<(f64, f64)> {
        match self {
            Crossfeed::Off => None,
            Crossfeed::Soft => Some((700.0, 4.5)),
            Crossfeed::Normal => Some((700.0, 6.0)),
            Crossfeed::Strong => Some((650.0, 9.5)),
        }
    }
}

/// The filters of libbs2b for one setting and one sample rate.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Coefficients {
    /// The low-pass on the crossed path: `a0 * x + b1 * y1`.
    pub low: [f64; 2],
    /// The high boost on the direct path: `a0 * x + a1 * x1 + b1 * y1`.
    pub high: [f64; 3],
    /// Brings the low notes of a centred sound back to their level.
    pub gain: f64,
}

impl Coefficients {
    pub fn new(cut: f64, feed: f64, rate: f64) -> Coefficients {
        let low_db = -5.0 / 6.0 * feed - 3.0;
        let high_db = feed / 6.0 - 3.0;
        let low = 10f64.powf(low_db / 20.0);
        let high = 1.0 - 10f64.powf(high_db / 20.0);
        let high_cut = cut * 2f64.powf((low_db - 20.0 * high.log10()) / 12.0);
        let x = (-TAU * cut / rate).exp();
        let y = (-TAU * high_cut / rate).exp();
        Coefficients {
            low: [low * (1.0 - x), x],
            high: [1.0 - high * (1.0 - y), -y, y],
            gain: 1.0 / (1.0 - high + low),
        }
    }

    /// How much of one side reaches the other at a frequency, and how much stays.
    #[cfg(test)]
    fn response(&self, hz: f64, rate: f64) -> (f64, f64) {
        let turn = TAU * hz / rate;
        let size = |re: f64, im: f64| re.hypot(im);
        // The magnitude of b(z) / a(z) at z = e^(i turn).
        let pole = |b1: f64| size(1.0 - b1 * turn.cos(), b1 * turn.sin());
        let crossed = self.low[0] / pole(self.low[1]);
        let [a0, a1, b1] = self.high;
        let direct = size(a0 + a1 * turn.cos(), -a1 * turn.sin()) / pole(b1);
        (crossed * self.gain, direct * self.gain)
    }
}

/// What a side remembers between two frames.
#[derive(Clone, Copy, Default)]
struct Memory {
    low: f64,
    high: f64,
    last: f64,
}

/// Seconds to fade the crossfeed in or out, so that turning it on or off does not click.
const FADE: f64 = 0.03;

/// Applies a [`Crossfeed`] to stereo frames, fading between settings.
pub struct Crossfeeder {
    rate: f64,
    wanted: Crossfeed,
    /// The setting the filters run with, which may still be fading out.
    playing: Crossfeed,
    coefficients: Coefficients,
    memory: [Memory; 2],
    /// From 0, the sound as it came, to 1, all through the filters.
    mix: f64,
}

impl Default for Crossfeeder {
    fn default() -> Self {
        Crossfeeder::new()
    }
}

impl Crossfeeder {
    pub fn new() -> Crossfeeder {
        Crossfeeder {
            rate: 0.0,
            wanted: Crossfeed::Off,
            playing: Crossfeed::Off,
            coefficients: Coefficients::default(),
            memory: Default::default(),
            mix: 0.0,
        }
    }

    pub fn set(&mut self, crossfeed: Crossfeed) {
        if self.is_idle() {
            // What it remembers is from long ago.
            self.reset();
        }
        self.wanted = crossfeed;
    }

    /// A new sample rate starts at once with the wanted setting.
    pub fn prepare(&mut self, rate: u32) {
        if rate as f64 != self.rate {
            self.rate = rate as f64;
            self.switch();
            self.mix = if self.wanted.is_on() { 1.0 } else { 0.0 };
        }
    }

    /// Forgets the sound before, when a new one starts.
    pub fn reset(&mut self) {
        self.memory = Default::default();
    }

    /// True while the frames pass untouched.
    pub fn is_idle(&self) -> bool {
        !self.wanted.is_on() && self.mix == 0.0
    }

    fn switch(&mut self) {
        self.playing = self.wanted;
        if let Some((cut, feed)) = self.wanted.setting() {
            self.coefficients = Coefficients::new(cut, feed, self.rate);
        }
        self.reset();
    }

    /// Takes one stereo frame, left then right.
    pub fn run(&mut self, frame: &mut [f64]) {
        let aim = if self.playing == self.wanted && self.wanted.is_on() {
            1.0
        } else {
            0.0
        };
        if self.mix != aim {
            let step = 1.0 / (FADE * self.rate);
            self.mix = if aim > self.mix {
                (self.mix + step).min(1.0)
            } else {
                (self.mix - step).max(0.0)
            };
        }
        if self.mix == 0.0 && self.playing != self.wanted {
            // Silent now, so the new setting can start from nothing.
            self.switch();
        }
        if !self.playing.is_on() {
            return;
        }
        let dry = [frame[0], frame[1]];
        let wet = self.filter(dry);
        for (side, out) in frame.iter_mut().take(2).enumerate() {
            *out = dry[side] * (1.0 - self.mix) + wet[side] * self.mix;
        }
    }

    fn filter(&mut self, dry: [f64; 2]) -> [f64; 2] {
        let c = &self.coefficients;
        for (m, x) in self.memory.iter_mut().zip(dry) {
            m.low = c.low[0] * x + c.low[1] * m.low;
            m.high = c.high[0] * x + c.high[1] * m.last + c.high[2] * m.high;
            m.last = x;
        }
        let [left, right] = self.memory;
        [
            (left.high + right.low) * c.gain,
            (right.high + left.low) * c.gain,
        ]
    }

    /// In silence the memory shrinks for ever, and such tiny numbers are slow.
    pub fn settle(&mut self) {
        for m in &mut self.memory {
            for v in [&mut m.low, &mut m.high, &mut m.last] {
                if v.abs() < 1e-9 {
                    *v = 0.0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn on(crossfeed: Crossfeed) -> Crossfeeder {
        let mut c = Crossfeeder::new();
        c.set(crossfeed);
        c.prepare(RATE);
        c
    }

    fn sine(hz: f64, i: usize) -> f64 {
        (TAU * hz * i as f64 / RATE as f64).sin()
    }

    /// The level of each side in decibels, for a second of a tone fed to the given sides.
    fn levels(c: &mut Crossfeeder, hz: f64, sides: [f64; 2]) -> [f64; 2] {
        let mut sum = [0.0; 2];
        for i in 0..RATE as usize {
            let x = sine(hz, i);
            let mut frame = sides.map(|s| s * x);
            c.run(&mut frame);
            if i >= RATE as usize / 2 {
                for (sum, v) in sum.iter_mut().zip(frame) {
                    *sum += v * v;
                }
            }
        }
        // A sine of height one has a power of one half.
        sum.map(|s| 10.0 * (s / (RATE as f64 / 4.0) + 1e-30).log10())
    }

    #[test]
    fn a_mono_sound_stays_mono() {
        let mut c = on(Crossfeed::Strong);
        let mut seed = 7u32;
        for _ in 0..10_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let x = (seed >> 8) as f64 - 8_388_608.0;
            let mut frame = [x, x];
            c.run(&mut frame);
            assert_eq!(frame[0], frame[1]);
        }
        // Only the level moves a little, about the same over the whole range.
        let mut c = on(Crossfeed::Normal);
        let low = levels(&mut c, 100.0, [1.0, 1.0]);
        let high = levels(&mut c, 10_000.0, [1.0, 1.0]);
        assert!(
            low[0].abs() < 0.2 && (high[0] - low[0]).abs() < 2.0,
            "{low:?} {high:?}"
        );
    }

    #[test]
    fn one_side_leaks_to_the_other_through_a_low_pass() {
        for (crossfeed, feed) in [
            (Crossfeed::Soft, 4.5),
            (Crossfeed::Normal, 6.0),
            (Crossfeed::Strong, 9.5),
        ] {
            let mut c = on(crossfeed);
            let [direct, crossed] = levels(&mut c, 100.0, [1.0, 0.0]);
            let gap = direct - crossed;
            assert!((gap - feed).abs() < 0.5, "{crossfeed:?}: {gap:.2} dB");
            let [_, far] = levels(&mut c, 10_000.0, [1.0, 0.0]);
            assert!(far < crossed - 20.0, "{crossfeed:?}: {crossed:.1} {far:.1}");
            // As the filter says, at both frequencies.
            let (cut, feed) = crossfeed.setting().unwrap();
            let k = Coefficients::new(cut, feed, RATE as f64);
            for (hz, got) in [(100.0, crossed), (10_000.0, far)] {
                let want = 20.0 * k.response(hz, RATE as f64).0.log10();
                assert!((got - want).abs() < 0.1, "{hz} Hz: {got:.2} {want:.2}");
            }
        }
    }

    /// The numbers of libbs2b for Chu Moy's setting, by its own formulas.
    #[test]
    fn coefficients_follow_the_sample_rate() {
        let expected = [
            (44_100.0, 0.037_788_750_135_520_9, 0.905_078_951_270_879_2),
            (48_000.0, 0.034_857_114_756_685_88, 0.912_442_886_401_108_4),
            (96_000.0, 0.017_827_731_303_005_34, 0.955_218_763_635_382_3),
            (
                192_000.0,
                0.009_015_958_137_071_841,
                0.977_352_937_088_430_9,
            ),
        ];
        let high = [
            (0.973_325_057_308_507, -0.870_303_331_836_855_6),
            (0.975_356_788_458_413_6, -0.880_181_844_559_216_2),
            (0.987_285_385_956_904_2, -0.938_180_070_433_824_7),
            (0.993_541_281_276_426_9, -0.968_596_959_748_390_2),
        ];
        for ((rate, a0, b1), (h0, h1)) in expected.into_iter().zip(high) {
            let c = Coefficients::new(700.0, 6.0, rate);
            let near = |a: f64, b: f64| (a - b).abs() < 1e-12;
            assert!(near(c.low[0], a0) && near(c.low[1], b1), "{rate}: {c:?}");
            assert!(near(c.high[0], h0) && near(c.high[1], h1), "{rate}: {c:?}");
            assert!(near(c.high[2], -h1) && near(c.gain, 0.838_619_849_405_636_7));
            // And so the sound is the same at every rate.
            let at_44 = Coefficients::new(700.0, 6.0, 44_100.0);
            for hz in [100.0, 700.0, 3000.0] {
                let (crossed, direct) = c.response(hz, rate);
                let (crossed_44, direct_44) = at_44.response(hz, 44_100.0);
                let db = |a: f64, b: f64| 20.0 * (a / b).log10();
                assert!(db(crossed, crossed_44).abs() < 0.2, "{rate} {hz}");
                assert!(db(direct, direct_44).abs() < 0.2, "{rate} {hz}");
            }
        }
    }

    #[test]
    fn off_leaves_every_bit_and_turning_on_does_not_jump() {
        let mut c = on(Crossfeed::Off);
        assert!(c.is_idle());
        let mut frame = [0.123_456_789, -98_765.25];
        c.run(&mut frame);
        assert_eq!(frame, [0.123_456_789, -98_765.25]);
        // A low tone on the left only, then the crossfeed on: the right side grows slowly.
        let mut right = Vec::new();
        for i in 0..RATE as usize {
            if i == 4800 {
                c.set(Crossfeed::Strong);
            }
            let mut frame = [sine(100.0, i), 0.0];
            c.run(&mut frame);
            right.push(frame[1]);
        }
        let jump = right
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f64::max);
        let tone_step = TAU * 100.0 / RATE as f64;
        assert!(jump < tone_step, "{jump}");
        assert!(right[RATE as usize - 100..].iter().any(|v| v.abs() > 0.2));
        // And off again: after the fade the sound is as it came, to the bit.
        c.set(Crossfeed::Off);
        for i in 0..RATE as usize / 10 {
            let mut frame = [sine(100.0, i), 0.5];
            c.run(&mut frame);
        }
        assert!(c.is_idle());
        let mut frame = [0.123_456_789, -98_765.25];
        c.run(&mut frame);
        assert_eq!(frame, [0.123_456_789, -98_765.25]);
    }
}
