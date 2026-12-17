//! The equalizer, with ten fixed bands or up to ten filters of any shape, and the balance between
//! left and right.

use crate::crossfeed::{Crossfeed, Crossfeeder};
use crate::room::{Impulse, Room};
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, SQRT_2, TAU};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;

pub const COUNT: usize = 10;
/// The middle of each band, in hertz, one octave apart.
pub const BANDS: [f32; COUNT] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// How far a band or a filter goes up or down, in decibels.
pub const LIMIT: f32 = 12.0;
/// What the preamp of the filters can be, in decibels.
pub const PREAMP: RangeInclusive<f32> = -24.0..=12.0;
pub const HERTZ: RangeInclusive<f32> = 10.0..=24_000.0;
/// How narrow a filter can be.
pub const Q: RangeInclusive<f32> = 0.1..=10.0;

pub const PRESETS: [(&str, [f32; COUNT]); 8] = [
    ("Plano", [0.0; COUNT]),
    ("Graves", [6.0, 5.0, 4.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Trap", [7.0, 6.0, 3.0, 0.0, -1.0, 0.0, 1.0, 2.0, 3.0, 3.0]),
    ("Voz", [-4.0, -3.0, -1.0, 1.0, 3.0, 4.0, 4.0, 3.0, 1.0, 0.0]),
    ("Agudos", [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 3.0, 4.0, 5.0, 6.0]),
    ("Rock", [5.0, 4.0, 2.0, 0.0, -1.0, 0.0, 2.0, 3.0, 4.0, 4.0]),
    (
        "Volume baixo",
        [6.0, 4.0, 2.0, 0.0, -1.0, -1.0, 0.0, 2.0, 4.0, 5.0],
    ),
    (
        "Menos graves",
        [-8.0, -6.0, -4.0, -2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    ),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// The ten bands.
    #[default]
    Graphic,
    /// The filters, often from a profile made for one headphone.
    Parametric,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Around one frequency.
    #[default]
    Peak,
    /// Everything below a frequency.
    LowShelf,
    /// Everything above a frequency.
    HighShelf,
}

/// One filter of the parametric equalizer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    /// Turned off it stays in the list and does nothing.
    pub on: bool,
    pub kind: Kind,
    pub hz: f32,
    /// In decibels.
    pub gain: f32,
    pub q: f32,
}

impl Default for Filter {
    fn default() -> Self {
        Filter {
            on: true,
            kind: Kind::Peak,
            hz: 1000.0,
            gain: 0.0,
            q: 0.71,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Parametric {
    /// The name of the imported profile, empty when there is none.
    pub name: String,
    /// Added to everything, in decibels.
    pub preamp: f32,
    pub filters: Vec<Filter>,
}

/// One control that says how the music should feel instead of naming a frequency.
pub struct Feeling {
    pub name: &'static str,
    /// What its two ends do.
    pub less: &'static str,
    pub more: &'static str,
    kind: Kind,
    hz: f32,
    q: f32,
    /// In decibels, at either end.
    most: f32,
}

const fn feeling(
    [name, less, more]: [&'static str; 3],
    kind: Kind,
    [hz, q, most]: [f32; 3],
) -> Feeling {
    Feeling {
        name,
        less,
        more,
        kind,
        hz,
        q,
        most,
    }
}

pub const FEELINGS: [Feeling; 5] = [
    feeling(
        ["Grave", "Menos grave", "Mais grave"],
        Kind::LowShelf,
        [95.0, 0.71, 8.0],
    ),
    feeling(
        ["Corpo", "Mais enxuto", "Mais corpo"],
        Kind::Peak,
        [230.0, 0.7, 5.0],
    ),
    feeling(
        ["Voz", "Mais para trás", "Mais na frente"],
        Kind::Peak,
        [2200.0, 0.7, 5.0],
    ),
    feeling(
        ["Chiado", "Menos chiado", "Mais brilho"],
        Kind::Peak,
        [7000.0, 0.9, 7.0],
    ),
    feeling(
        ["Ar", "Mais fechado", "Mais ar"],
        Kind::HighShelf,
        [11_500.0, 0.71, 6.0],
    ),
];

impl Feeling {
    /// The filter that does it, `part` of the way to one of the ends.
    fn filter(&self, part: f32) -> Filter {
        Filter {
            on: true,
            kind: self.kind,
            hz: self.hz,
            gain: clean(part, -1.0..=1.0, 0.0) * self.most,
            q: self.q,
        }
    }
}

/// The filters of the mode, and then those of the feelings.
const ALL: usize = COUNT + FEELINGS.len();

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Equalizer {
    /// Turns the bands or the filters on. The balance always counts.
    pub on: bool,
    pub bands: [f32; COUNT],
    /// From -1, only the left side, to 1, only the right.
    pub balance: f32,
    pub mode: Mode,
    pub parametric: Parametric,
    /// How far each of the [`FEELINGS`] is, from -1 to 1, on top of either mode.
    pub feel: [f32; FEELINGS.len()],
    /// For headphones, on its own: the bands, the filters and the balance leave it alone.
    pub crossfeed: Crossfeed,
}

/// The bands or the filters under a name. The balance and the crossfeed belong to the listener and
/// the headphone of the moment, not to the preset.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub mode: Mode,
    pub bands: [f32; COUNT],
    pub parametric: Parametric,
    pub feel: [f32; FEELINGS.len()],
}

impl Preset {
    pub fn of(name: &str, e: &Equalizer) -> Preset {
        Preset {
            name: name.to_string(),
            mode: e.mode,
            bands: e.bands,
            parametric: e.parametric.clone(),
            feel: e.feel,
        }
    }

    pub fn apply(&self, e: &mut Equalizer) {
        (e.on, e.mode, e.feel) = (true, self.mode, self.feel);
        match self.mode {
            Mode::Graphic => e.bands = self.bands,
            Mode::Parametric => e.parametric = self.parametric.clone(),
        }
    }

    /// True while the equalizer is what this preset makes of it.
    pub fn is(&self, e: &Equalizer) -> bool {
        e.mode == self.mode
            && e.feel == self.feel
            && match self.mode {
                Mode::Graphic => e.bands == self.bands,
                Mode::Parametric => e.parametric == self.parametric,
            }
    }
}

/// What is really applied: always as many filters, some of them doing nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
    filters: [Filter; ALL],
    preamp: f32,
    balance: f32,
}

impl Shape {
    fn is_flat(&self) -> bool {
        let silent = self.filters.iter().all(|f| f.gain == 0.0);
        silent && self.preamp == 0.0 && self.balance == 0.0
    }

    fn feels(&self) -> bool {
        self.filters[COUNT..].iter().any(|f| f.gain != 0.0)
    }
}

/// A saved value inside its range, with nonsense from a damaged file replaced.
fn clean(v: f32, range: RangeInclusive<f32>, otherwise: f32) -> f32 {
    if v.is_finite() {
        v.clamp(*range.start(), *range.end())
    } else {
        otherwise
    }
}

impl Equalizer {
    fn effective(&self) -> Shape {
        let band = |hz| Filter {
            hz,
            q: SQRT_2 as f32,
            ..Filter::default()
        };
        let mut shape = Shape {
            filters: std::array::from_fn(|i| match i.checked_sub(COUNT) {
                Some(feel) => FEELINGS[feel].filter(0.0),
                None => band(BANDS[i]),
            }),
            preamp: 0.0,
            balance: clean(self.balance, -1.0..=1.0, 0.0),
        };
        if !self.on {
            return shape;
        }
        match self.mode {
            Mode::Graphic => {
                for (f, gain) in shape.filters.iter_mut().zip(self.bands) {
                    f.gain = clean(gain, -LIMIT..=LIMIT, 0.0);
                }
            }
            Mode::Parametric => {
                for (f, saved) in shape.filters.iter_mut().zip(&self.parametric.filters) {
                    *f = saved.cleaned();
                }
                shape.preamp = clean(self.parametric.preamp, PREAMP, 0.0);
            }
        }
        for (i, f) in shape.filters[COUNT..].iter_mut().enumerate() {
            *f = FEELINGS[i].filter(self.feel[i]);
        }
        shape
    }

    /// The change the feelings make at one frequency, in decibels.
    pub fn feeling_at(&self, hz: f64) -> f64 {
        let each = FEELINGS.iter().zip(self.feel);
        let power: f64 = each
            .map(|(f, part)| f.filter(part).power(hz, 48_000.0))
            .product();
        10.0 * power.log10()
    }

    /// True when neither the bands, the filters nor the balance change the sound.
    pub fn is_flat(&self) -> bool {
        self.effective().is_flat()
    }

    /// False when the sound passes untouched.
    pub fn is_active(&self) -> bool {
        !self.is_flat()
    }

    /// True when the bands, the filters, the balance or the crossfeed change the sound.
    pub fn changes_sound(&self) -> bool {
        !self.is_flat() || self.crossfeed.is_on()
    }
}

impl Parametric {
    /// The change the filters make at one frequency, in decibels, without the preamp.
    pub fn decibels_at(&self, hz: f64) -> f64 {
        let filters = self.filters.iter().take(COUNT);
        let power: f64 = filters.map(|f| f.cleaned().power(hz, 48_000.0)).product();
        10.0 * power.log10()
    }
}

impl Filter {
    fn cleaned(&self) -> Filter {
        let gain = if self.on { self.gain } else { 0.0 };
        Filter {
            on: true,
            kind: self.kind,
            hz: clean(self.hz, HERTZ, 1000.0),
            gain: clean(gain, -LIMIT..=LIMIT, 0.0),
            q: clean(self.q, Q, 0.71),
        }
    }

    /// The frequency and the "A" of the cookbook at this rate. Too close to the highest frequency
    /// the file can have, it does nothing.
    fn at(&self, rate: f64) -> (f64, f64) {
        let top = rate * 0.45;
        let gain = if self.hz as f64 > top { 0.0 } else { self.gain };
        ((self.hz as f64).min(top), 10f64.powf(gain as f64 / 40.0))
    }

    /// The biquad of the "Audio EQ Cookbook" by Robert Bristow-Johnson: above and below.
    fn biquad(&self, rate: f64) -> ([f64; 3], [f64; 3]) {
        let (hz, a) = self.at(rate);
        let turn = TAU * hz / rate;
        let (cos, alpha) = (turn.cos(), turn.sin() / (2.0 * self.q as f64));
        let s = 2.0 * a.sqrt() * alpha;
        let (up, down) = ((a + 1.0) + (a - 1.0) * cos, (a + 1.0) - (a - 1.0) * cos);
        match self.kind {
            Kind::Peak => (
                [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
                [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
            ),
            Kind::LowShelf => (
                [
                    a * (down + s),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * (down - s),
                ],
                [up + s, -2.0 * ((a - 1.0) + (a + 1.0) * cos), up - s],
            ),
            Kind::HighShelf => (
                [
                    a * (up + s),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * (up - s),
                ],
                [down + s, 2.0 * ((a - 1.0) - (a + 1.0) * cos), down - s],
            ),
        }
    }

    /// How much it changes the power at one frequency.
    fn power(&self, hz: f64, rate: f64) -> f64 {
        power(self.biquad(rate), TAU * hz / rate)
    }

    /// One small step towards another filter.
    fn approach(&mut self, to: Filter) {
        // At zero decibels every kind lets the sound through untouched, so the rest can jump there.
        if self.gain == 0.0 {
            *self = Filter { gain: 0.0, ..to };
        }
        if self.kind != to.kind {
            near(&mut self.gain, 0.0, 0.02);
            return;
        }
        near(&mut self.gain, to.gain, 0.02);
        near_ratio(&mut self.hz, to.hz);
        near_ratio(&mut self.q, to.q);
    }
}

/// The power of a biquad at one frequency, given as a turn per sample.
fn power((above, below): ([f64; 3], [f64; 3]), turn: f64) -> f64 {
    let (one, two) = (turn.cos(), (2.0 * turn).cos());
    let sum = |c: [f64; 3]| {
        c[0] * c[0]
            + c[1] * c[1]
            + c[2] * c[2]
            + 2.0 * (c[0] * c[1] + c[1] * c[2]) * one
            + 2.0 * c[0] * c[2] * two
    };
    sum(above) / sum(below)
}

fn near(now: &mut f32, target: f32, close: f32) {
    *now += (target - *now) * 0.12;
    if (target - *now).abs() < close {
        *now = target;
    }
}

/// The same for frequencies and widths, which are heard as ratios.
fn near_ratio(now: &mut f32, target: f32) {
    *now *= (target / *now).powf(0.12);
    if (target / *now - 1.0).abs() < 0.002 {
        *now = target;
    }
}

/// One filter as a state variable filter, after Andrew Simper: its memory holds the sound itself,
/// so the values can change while it runs without a click. Its curve is the cookbook's.
#[derive(Clone, Copy, Default)]
struct Svf {
    a: [f64; 3],
    /// How much of the input, the band and the low part make the output.
    mix: [f64; 3],
}

impl Svf {
    fn new(filter: Filter, rate: f64) -> Svf {
        let (hz, a) = filter.at(rate);
        let q = filter.q as f64;
        let t = (PI * hz / rate).tan();
        let (g, k, mix) = match filter.kind {
            Kind::Peak => (t, 1.0 / (q * a), [1.0, (a * a - 1.0) / (q * a), 0.0]),
            Kind::LowShelf => (t / a.sqrt(), 1.0 / q, [1.0, (a - 1.0) / q, a * a - 1.0]),
            Kind::HighShelf => (
                t * a.sqrt(),
                1.0 / q,
                [a * a, (1.0 - a) * a / q, 1.0 - a * a],
            ),
        };
        let first = 1.0 / (1.0 + g * (g + k));
        Svf {
            a: [first, g * first, g * g * first],
            mix,
        }
    }

    fn run(&self, x: f64, mix: [f64; 3], memory: &mut [f64; 2]) -> f64 {
        let rest = x - memory[1];
        let band = self.a[0] * memory[0] + self.a[1] * rest;
        let low = memory[1] + self.a[1] * memory[0] + self.a[2] * rest;
        *memory = [2.0 * band - memory[0], 2.0 * low - memory[1]];
        mix[0] * x + mix[1] * band + mix[2] * low
    }
}

/// What a low volume gains in bass and treble, in two shelves. See [`crate::shape::Loudness`].
struct Contour {
    rate: f64,
    target: [f32; 2],
    now: [f32; 2],
    shelves: [Svf; 2],
    memory: Vec<[[f64; 2]; 2]>,
}

impl Contour {
    /// The sound is turned down by this while it acts, so that the bass fits, and up again with the
    /// volume, which takes away more than the bass gained.
    const ROOM: f64 = 0.25;

    fn is_idle(&self) -> bool {
        self.target == [0.0; 2] && self.now == [0.0; 2]
    }

    fn prepare(&mut self, rate: f64, channels: usize) {
        if (self.rate, self.memory.len()) != (rate, channels) {
            (self.rate, self.now) = (rate, self.target);
            self.memory = vec![[[0.0; 2]; 2]; channels];
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        let shelf = |kind, hz, gain| Filter {
            kind,
            hz,
            gain,
            q: 0.5,
            on: true,
        };
        let [bass, treble] = self.now;
        self.shelves = [
            Svf::new(shelf(Kind::LowShelf, 120.0, bass), self.rate),
            Svf::new(shelf(Kind::HighShelf, 9000.0, treble), self.rate),
        ];
    }

    fn run(&mut self, sound: &mut [f64]) {
        let channels = self.memory.len();
        for part in sound.chunks_mut(STEP * channels) {
            if self.now != self.target {
                // Steps too small to hear.
                for (now, target) in self.now.iter_mut().zip(self.target) {
                    *now += (target - *now).clamp(-0.03, 0.03);
                }
                self.rebuild();
            }
            for frame in part.chunks_mut(channels) {
                for (x, memory) in frame.iter_mut().zip(&mut self.memory) {
                    for (shelf, m) in self.shelves.iter().zip(memory) {
                        *x = shelf.run(*x, shelf.mix, m);
                    }
                    *x *= Contour::ROOM;
                }
            }
        }
        for m in self.memory.iter_mut().flatten().flatten() {
            if m.abs() < 1e-9 {
                *m = 0.0;
            }
        }
    }
}

/// Applies an [`Equalizer`] to samples, moving to new values little by little so nothing clicks.
pub struct Processor {
    rate: f64,
    channels: usize,
    target: Shape,
    now: Shape,
    filters: [Svf; ALL],
    /// The preamp, and the rest turned down by what the filters turn up, so the loudest parts
    /// still fit.
    headroom: f64,
    /// The memory of each filter, for each channel.
    memory: Vec<[[f64; 2]; ALL]>,
    /// Comes after the bands, still in full precision. Only stereo has it.
    crossfeed: Crossfeeder,
    /// Comes before everything else.
    room: Room,
    /// Comes after the room.
    contour: Contour,
    /// What the volume has to give back of the last sound that came out.
    makeup: f64,
    /// What comes in, in full precision.
    sound: Vec<f64>,
    frame: Vec<f64>,
    out: Vec<i32>,
}

/// Frames between two small steps.
const STEP: usize = 64;

impl Default for Processor {
    fn default() -> Self {
        Processor::new()
    }
}

impl Processor {
    pub fn new() -> Processor {
        let flat = Equalizer::default().effective();
        let mut p = Processor {
            rate: 44_100.0,
            channels: 2,
            target: flat,
            now: flat,
            filters: [Svf::default(); ALL],
            headroom: 1.0,
            memory: Vec::new(),
            crossfeed: Crossfeeder::new(),
            room: Room::default(),
            contour: Contour {
                rate: 0.0,
                target: [0.0; 2],
                now: [0.0; 2],
                shelves: [Svf::default(); 2],
                memory: Vec::new(),
            },
            makeup: 1.0,
            sound: Vec::new(),
            frame: Vec::new(),
            out: Vec::new(),
        };
        p.rebuild();
        p
    }

    pub fn set(&mut self, equalizer: &Equalizer) {
        if self.is_idle() {
            // What it remembers is from long ago.
            self.memory.iter_mut().for_each(|m| *m = Default::default());
        }
        self.target = equalizer.effective();
        self.crossfeed.set(equalizer.crossfeed);
    }

    pub fn set_room(&mut self, impulse: Option<Arc<Impulse>>) {
        self.room.set(impulse);
    }

    /// What the bass and the treble gain at the volume of now, in decibels.
    pub fn set_loudness(&mut self, gains: [f32; 2]) {
        self.contour.target = gains;
    }

    /// The sound that came out last must be made louder by this, together with the volume.
    pub fn makeup(&self) -> f64 {
        self.makeup
    }

    /// What [`Processor::process`] gave last.
    pub fn last(&self) -> &[i32] {
        &self.out
    }

    /// Frames that still come out after the music ends.
    pub fn tail(&self) -> usize {
        self.room.tail()
    }

    /// The shape of the samples to come. A new one starts with the final values.
    pub fn prepare(&mut self, rate: u32, channels: u16) {
        let new = (rate as f64, channels.max(1) as usize);
        if new != (self.rate, self.channels) || self.memory.is_empty() {
            (self.rate, self.channels) = new;
            self.now = self.target;
            self.memory = vec![[[0.0; 2]; ALL]; self.channels];
            self.rebuild();
            self.crossfeed.reset();
        }
        self.crossfeed.prepare(rate);
        self.room.prepare(rate, self.channels);
        self.contour.prepare(self.rate, self.channels);
    }

    /// Forgets the sound before, when another track or place starts.
    pub fn forget(&mut self) {
        self.room.forget();
        self.crossfeed.reset();
    }

    /// True while there is nothing to do, and the samples should not come through here.
    pub fn is_idle(&self) -> bool {
        let crossfeed = self.channels == 2 && !self.crossfeed.is_idle();
        let flat = self.target.is_flat() && self.now.is_flat() && self.contour.is_idle();
        flat && !crossfeed && self.room.is_idle()
    }

    fn rebuild(&mut self) {
        let (rate, filters) = (self.rate, self.now.filters);
        for (svf, f) in self.filters.iter_mut().zip(filters) {
            *svf = Svf::new(f, rate);
        }
        // The loudest point of the whole curve, looked for at 80 places between 20 Hz and 20 kHz
        // and in the middle of each filter, where a narrow one is loudest.
        let quads = filters.map(|f| f.biquad(rate));
        let most = (0..80)
            .map(|i| 20.0 * 1000f64.powf(i as f64 / 79.0))
            .chain(filters.iter().map(|f| f.hz as f64))
            .filter(|hz| *hz < rate / 2.0)
            .map(|hz| {
                quads
                    .iter()
                    .map(|&q| power(q, TAU * hz / rate))
                    .product::<f64>()
            })
            .fold(0.0, f64::max);
        let preamp = 10f64.powf(self.now.preamp as f64 / 20.0);
        // A preamp like the one of a profile already makes room, and then nothing more is taken.
        self.headroom = preamp / (preamp * most.sqrt()).max(1.0);
    }

    fn step(&mut self) {
        for (now, target) in self.now.filters.iter_mut().zip(self.target.filters) {
            now.approach(target);
        }
        near(&mut self.now.preamp, self.target.preamp, 0.02);
        near(&mut self.now.balance, self.target.balance, 0.002);
        self.rebuild();
    }

    /// Takes whole frames and returns as many.
    pub fn process(&mut self, samples: &[i32]) -> &[i32] {
        let mut out = std::mem::take(&mut self.out);
        out.clear();
        let mut sound = std::mem::take(&mut self.sound);
        sound.clear();
        sound.extend(samples.iter().map(|&s| f64::from(s)));
        self.room.run(&mut sound);
        self.makeup = 1.0;
        if !self.contour.is_idle() {
            self.contour.run(&mut sound);
            self.makeup = 1.0 / Contour::ROOM;
        }
        for part in sound.chunks(STEP * self.channels) {
            let mut sides = self.sides();
            let mut mixes = self.filters.map(|f| f.mix);
            // Most listeners leave the feelings alone, and then they cost nothing.
            let feels = self.now.feels() || self.target.feels();
            let used = if feels { ALL } else { COUNT };
            if self.now != self.target {
                self.step();
            }
            // Every frame moves a little, so there is no edge between two steps.
            let frames = (part.len() / self.channels) as f64;
            let new = self.sides();
            let slide = [0, 1].map(|c| (new[c] - sides[c]) / frames);
            let mut grow = [[0.0; 3]; ALL];
            for ((grow, f), mix) in grow.iter_mut().zip(&self.filters).zip(&mixes) {
                *grow = [0, 1, 2].map(|j| (f.mix[j] - mix[j]) / frames);
            }
            for frame in part.chunks(self.channels) {
                for (side, slide) in sides.iter_mut().zip(slide) {
                    *side += slide;
                }
                for (mix, grow) in mixes.iter_mut().zip(&grow) {
                    for (m, g) in mix.iter_mut().zip(grow) {
                        *m += g;
                    }
                }
                self.frame.clear();
                for (c, &s) in frame.iter().enumerate() {
                    let mut x = s * sides[c.min(1)];
                    let memory = &mut self.memory[c];
                    for ((f, mix), m) in self.filters[..used].iter().zip(mixes).zip(memory) {
                        x = f.run(x, mix, m);
                    }
                    self.frame.push(x);
                }
                if self.channels == 2 {
                    self.crossfeed.run(&mut self.frame);
                }
                // Out of range becomes the loudest value, not noise.
                out.extend(self.frame.iter().map(|x| x.round() as i32));
            }
            // In silence the memory shrinks for ever, and such tiny numbers are slow.
            for m in self.memory.iter_mut().flatten().flatten() {
                if m.abs() < 1e-9 {
                    *m = 0.0;
                }
            }
            if !feels {
                for memory in &mut self.memory {
                    memory[COUNT..].fill([0.0; 2]);
                }
            }
            self.crossfeed.settle();
        }
        self.sound = sound;
        self.out = out;
        &self.out
    }

    /// The volume of the left and the right side. Only stereo has a balance.
    fn sides(&self) -> [f64; 2] {
        let balance = if self.channels == 2 {
            self.now.balance as f64
        } else {
            0.0
        };
        [1.0 - balance, 1.0 + balance].map(|side| side.min(1.0) * self.headroom)
    }
}

/// Reads the "ParametricEQ.txt" of AutoEQ, lines like `Preamp: -6.2 dB` and
/// `Filter 1: ON PK Fc 105 Hz Gain 2.4 dB Q 0.70`. Lines it does not know are left out, and
/// None means there was nothing to use. Only the first ten filters are kept.
pub fn read_autoeq(text: &str) -> Option<Parametric> {
    let mut found = None;
    for line in text.lines() {
        let Some((head, rest)) = line.trim_start_matches('\u{feff}').split_once(':') else {
            continue;
        };
        let head = head.trim().to_ascii_lowercase();
        if head == "preamp" {
            if let Some(db) = rest.split_whitespace().next().and_then(number) {
                found.get_or_insert_with(Parametric::default).preamp = db;
            }
        } else if head.starts_with("filter")
            && let Some(f) = autoeq_filter(rest)
        {
            let p = found.get_or_insert_with(Parametric::default);
            if p.filters.len() < COUNT {
                p.filters.push(f);
            }
        }
    }
    found
}

/// What follows "Filter 1:". Filters that are OFF are left out.
fn autoeq_filter(rest: &str) -> Option<Filter> {
    let words: Vec<&str> = rest.split_whitespace().collect();
    if !words.first()?.eq_ignore_ascii_case("on") {
        return None;
    }
    let kind = match words.get(1)?.to_ascii_uppercase().as_str() {
        "PK" | "PEQ" => Kind::Peak,
        "LSC" | "LS" => Kind::LowShelf,
        "HSC" | "HS" => Kind::HighShelf,
        _ => return None,
    };
    let value = |key: &str| {
        let at = words.iter().position(|w| w.eq_ignore_ascii_case(key))?;
        number(words.get(at + 1)?)
    };
    let (hz, gain) = (value("fc")?, value("gain")?);
    let q = if words.iter().any(|w| w.eq_ignore_ascii_case("q")) {
        value("q")?
    } else {
        Filter::default().q
    };
    (hz > 0.0 && q > 0.0).then_some(Filter {
        on: true,
        kind,
        hz,
        gain,
        q,
    })
}

fn number(word: &str) -> Option<f32> {
    word.replace(',', ".")
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
}

pub fn hertz(hz: f32) -> String {
    if hz >= 1000.0 {
        format!("{:.0}k", hz / 1000.0)
    } else {
        format!("{hz:.0}")
    }
}

pub fn decibels(value: f32) -> String {
    if value == 0.0 {
        "0".into()
    } else {
        format!("{value:+.1}")
            .replace(".0", "")
            .replace('.', ",")
            .replace('-', "−")
    }
}

pub fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Peak => "Pico",
        Kind::LowShelf => "Tudo abaixo",
        Kind::HighShelf => "Tudo acima",
    }
}

/// A number written the Brazilian way, with a comma.
pub fn decimal(value: f64, places: usize) -> String {
    format!("{value:.places$}")
        .replace('.', ",")
        .replace('-', "−")
}

pub fn parse_decimal(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".").replace('−', "-");
    text.trim_end_matches(|c: char| c.is_alphabetic() || c == ' ')
        .parse()
        .ok()
}

pub fn side(balance: f32) -> String {
    let percent = (balance.abs() * 100.0).round();
    match balance {
        b if b < 0.0 => format!("{percent}% à esquerda"),
        b if b > 0.0 => format!("{percent}% à direita"),
        _ => "No centro".into(),
    }
}

/// "Sennheiser HD 600 ParametricEQ.txt" is "Sennheiser HD 600".
pub fn profile_name(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let short = stem.trim_end_matches("ParametricEQ").trim();
    if short.is_empty() { &stem } else { short }.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn run(equalizer: &Equalizer, samples: &[i32]) -> Vec<i32> {
        let mut p = Processor::new();
        p.set(equalizer);
        p.prepare(RATE, 2);
        // In pieces of an odd size, as the device asks for them.
        (samples.chunks(2 * 441))
            .flat_map(|part| p.process(part).to_vec())
            .collect()
    }

    /// A tone on both sides.
    fn tone(hz: f32, level: f64) -> Vec<i32> {
        (0..RATE as usize)
            .flat_map(|i| {
                let turn = std::f64::consts::TAU * hz as f64 * i as f64 / RATE as f64;
                [(turn.sin() * level * i32::MAX as f64) as i32; 2]
            })
            .collect()
    }

    /// The level of one side in decibels, without the beginning.
    fn level(samples: &[i32], side: usize) -> f64 {
        let part = samples.iter().skip(side).step_by(2).skip(RATE as usize / 2);
        let (sum, n) = part.fold((0.0, 0.0), |(sum, n), &s| {
            (sum + (s as f64 / i32::MAX as f64).powi(2), n + 1.0)
        });
        10.0 * (sum / n + 1e-20).log10()
    }

    fn graphic(bands: [f32; COUNT], balance: f32) -> Equalizer {
        Equalizer {
            on: true,
            bands,
            balance,
            ..Default::default()
        }
    }

    fn parametric(preamp: f32, filters: &[Filter]) -> Equalizer {
        Equalizer {
            on: true,
            mode: Mode::Parametric,
            parametric: Parametric {
                name: "Teste".into(),
                preamp,
                filters: filters.to_vec(),
            },
            ..Default::default()
        }
    }

    fn filter(kind: Kind, hz: f32, gain: f32, q: f32) -> Filter {
        Filter {
            on: true,
            kind,
            hz,
            gain,
            q,
        }
    }

    fn decibels(power: f64) -> f64 {
        10.0 * power.log10()
    }

    #[test]
    fn each_band_moves_its_own_frequency() {
        for band in 0..COUNT {
            for decibels in [-9.0, 6.0] {
                let mut e = graphic([0.0; COUNT], 0.0);
                e.bands[band] = decibels;
                let change = |hz| {
                    let t = tone(hz, 0.2);
                    level(&run(&e, &t), 0) - level(&t, 0)
                };
                let far = BANDS[(band + 5) % COUNT];
                // The headroom moves everything by the same amount, so compare with another band.
                let got = change(BANDS[band]) - change(far);
                assert!(
                    (got - decibels as f64).abs() < 0.5,
                    "{} Hz, {decibels} dB: {got:.2}",
                    BANDS[band]
                );
            }
        }
    }

    #[test]
    fn full_volume_never_clips() {
        let profile = parametric(
            0.0,
            &[
                filter(Kind::LowShelf, 105.0, LIMIT, 0.7),
                filter(Kind::Peak, 3000.0, LIMIT, 4.0),
                filter(Kind::HighShelf, 10_000.0, LIMIT, 0.7),
            ],
        );
        let presets = PRESETS.into_iter().chain([("Tudo", [LIMIT; COUNT])]);
        let all = presets.map(|(name, bands)| (name, graphic(bands, 0.0)));
        for (name, e) in all.chain([("Filtros", profile)]) {
            for hz in [40.0, 62.0, 90.0, 1000.0, 3000.0, 5000.0, 15_000.0] {
                let out = run(&e, &tone(hz, 0.98));
                let peak = out[out.len() / 2..].iter().map(|s| s.unsigned_abs()).max();
                let top = peak.unwrap() as f64 / i32::MAX as f64;
                assert!(top < 0.995 && top > 0.03, "{name} at {hz} Hz: {top}");
            }
        }
    }

    #[test]
    fn the_balance_turns_one_side_down() {
        let t = tone(1000.0, 0.5);
        let sides = |balance| {
            let e = Equalizer {
                balance,
                ..Default::default()
            };
            let out = run(&e, &t);
            [0, 1].map(|side| level(&out, side) - level(&t, side))
        };
        let [left, right] = sides(0.5);
        assert!(
            (left + 6.02).abs() < 0.1 && right.abs() < 0.01,
            "{left} {right}"
        );
        let [left, right] = sides(-1.0);
        assert!(left.abs() < 0.01 && right < -100.0, "{left} {right}");
    }

    /// The largest jump between two samples of the left side.
    fn steps(v: &[i32]) -> i64 {
        let left: Vec<i64> = v.iter().step_by(2).map(|&s| s as i64).collect();
        left.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap()
    }

    #[test]
    fn a_change_is_gradual_and_flat_means_untouched() {
        let mut p = Processor::new();
        p.prepare(RATE, 2);
        assert!(p.is_idle());
        let t = tone(100.0, 0.5);
        let mut e = graphic(PRESETS[2].1, 0.3);
        p.process(&t[..9600]);
        p.set(&e);
        assert!(!p.is_idle());
        // No jump between samples that the tone itself would not make.
        let out = p.process(&t[9600..48_000]).to_vec();
        assert!(steps(&out) < 2 * steps(&t), "{} {}", steps(&out), steps(&t));
        // Off again: once it has faded out, the samples do not need to come through.
        e.on = false;
        e.balance = 0.0;
        assert!(!e.is_active());
        p.set(&e);
        p.process(&t);
        assert!(p.is_idle());
    }

    #[test]
    fn switching_modes_and_kinds_is_gradual_too() {
        let mut p = Processor::new();
        p.prepare(RATE, 2);
        let t = tone(100.0, 0.5);
        p.set(&graphic(PRESETS[1].1, 0.0));
        p.process(&t[..9600]);
        let low = filter(Kind::LowShelf, 200.0, 8.0, 0.7);
        let mut e = parametric(-4.0, &[low]);
        p.set(&e);
        let out = p.process(&t[9600..48_000]).to_vec();
        assert!(steps(&out) < 2 * steps(&t), "{} {}", steps(&out), steps(&t));
        assert!(p.now == p.target, "it has not arrived");
        // The same filter turned into a peak goes through zero decibels.
        e.parametric.filters[0].kind = Kind::Peak;
        p.set(&e);
        let out = p.process(&t[48_000..]).to_vec();
        assert!(steps(&out) < 2 * steps(&t), "{} {}", steps(&out), steps(&t));
        assert!(p.now == p.target, "it has not arrived");
    }

    #[test]
    fn the_crossfeed_works_alone_and_leaves_every_bit_when_off() {
        let mut p = Processor::new();
        p.prepare(RATE, 2);
        let mut e = Equalizer {
            crossfeed: Crossfeed::Normal,
            ..Default::default()
        };
        assert!(!e.is_active() && e.changes_sound());
        p.set(&e);
        assert!(!p.is_idle());
        // The left side only: some of it reaches the right.
        let left: Vec<i32> = tone(200.0, 0.5).chunks(2).flat_map(|f| [f[0], 0]).collect();
        let out = p.process(&left).to_vec();
        assert!(level(&out, 1) > level(&out, 0) - 8.0);
        e.crossfeed = Crossfeed::Off;
        p.set(&e);
        p.process(&left);
        assert!(p.is_idle());
        assert_eq!(p.process(&left), left);
        // A mono file has nothing to cross.
        e.crossfeed = Crossfeed::Strong;
        p.set(&e);
        p.prepare(RATE, 1);
        assert!(p.is_idle());
    }

    #[test]
    fn an_older_settings_file_has_no_crossfeed() {
        let old: Equalizer = serde_json::from_str(r#"{"on":true,"balance":0.5}"#).unwrap();
        assert_eq!(old.crossfeed, Crossfeed::Off);
        let e = Equalizer {
            crossfeed: Crossfeed::Strong,
            ..old
        };
        let text = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<Equalizer>(&text).unwrap(), e);
    }

    #[test]
    fn a_damaged_setting_does_no_harm() {
        let e = Equalizer {
            on: true,
            bands: [f32::NAN; COUNT],
            balance: f32::INFINITY,
            ..Default::default()
        };
        assert!(!e.is_active());
        let loud = graphic([900.0; COUNT], 7.0);
        let shape = loud.effective();
        assert!(shape.filters[..COUNT].iter().all(|f| f.gain == LIMIT));
        assert!(!shape.feels());
        assert_eq!(shape.balance, 1.0);
        let wild = filter(Kind::HighShelf, f32::NAN, 40.0, -3.0);
        let shape = parametric(f32::NEG_INFINITY, &[wild; 12]).effective();
        assert_eq!(
            shape.filters[0],
            filter(Kind::HighShelf, 1000.0, LIMIT, 0.1)
        );
        assert_eq!(shape.preamp, 0.0);
    }

    #[test]
    fn flat_counts_the_mode_the_preamp_and_the_switch() {
        let zero = filter(Kind::LowShelf, 100.0, 0.0, 0.7);
        assert!(parametric(0.0, &[zero; 3]).is_flat());
        assert!(!parametric(-3.0, &[]).is_flat());
        let boost = parametric(0.0, &[filter(Kind::Peak, 100.0, 2.0, 1.0)]);
        assert!(!boost.is_flat());
        // The bands do not count in the other mode, and nothing counts when it is off.
        let mut e = Equalizer {
            bands: [5.0; COUNT],
            ..boost
        };
        e.parametric.filters.clear();
        assert!(e.is_flat());
        e.mode = Mode::Graphic;
        assert!(!e.is_flat());
        e.on = false;
        assert!(e.is_flat());
    }

    #[test]
    fn the_feelings_add_to_the_mode_and_never_clip() {
        for (i, feeling) in FEELINGS.iter().enumerate() {
            let mut e = graphic([0.0; COUNT], 0.0);
            assert!(!e.is_active());
            e.feel[i] = 1.0;
            assert!(e.is_active());
            // What is heard is what the curve says, next to a place it leaves alone.
            let [here, away] = [feeling.hz, if i < 2 { 5000.0 } else { 60.0 }];
            let heard = |hz: f32| level(&run(&e, &tone(hz, 0.1)), 0) - level(&tone(hz, 0.1), 0);
            let said = |hz: f32| e.feeling_at(f64::from(hz));
            let (real, curve) = (heard(here) - heard(away), said(here) - said(away));
            assert!((real - curve).abs() < 0.3, "{i}: {real} {curve}");
            assert!(curve > 2.0, "{i}: {curve}");
            let loud = run(&e, &tone(here, 0.999));
            assert!(loud.iter().all(|s| s.abs() < i32::MAX), "{i} clips");
        }
        let mut e = parametric(0.0, &[]);
        e.feel = [f32::NAN, 9.0, 0.0, 0.0, 0.0];
        assert_eq!(e.effective().filters[COUNT].gain, 0.0);
        assert_eq!(e.effective().filters[COUNT + 1].gain, 5.0);
        let preset = Preset::of("Meu", &e);
        let mut other = Equalizer::default();
        preset.apply(&mut other);
        assert_eq!(other.feel[1], 9.0);
        e.on = false;
        assert!(!e.is_active(), "the switch counts for them too");
    }

    #[test]
    fn a_filter_turned_off_does_nothing_and_older_ones_are_on() {
        let off = Filter {
            on: false,
            ..filter(Kind::Peak, 1000.0, 9.0, 1.0)
        };
        let e = parametric(0.0, &[off]);
        assert!(e.is_flat());
        assert_eq!(e.parametric.decibels_at(1000.0), 0.0);
        let old = r#"{"kind":"Peak","hz":100.0,"gain":3.0,"q":1.0}"#;
        assert!(serde_json::from_str::<Filter>(old).unwrap().on);
    }

    #[test]
    fn peaks_and_shelves_have_the_cookbook_curves() {
        let rate = RATE as f64;
        let db = |f: Filter, hz: f64| decibels(f.power(hz, rate));
        for gain in [-9.0, 6.0] {
            let half = gain as f64 / 2.0;
            let peak = filter(Kind::Peak, 1000.0, gain, 1.4);
            let low = filter(Kind::LowShelf, 1000.0, gain, 0.71);
            let high = filter(Kind::HighShelf, 1000.0, gain, 0.71);
            // All of it at the middle of a peak, half of it at the corner of a shelf.
            let cases = [
                (db(peak, 1000.0), gain as f64),
                (db(peak, 20.0), 0.0),
                (db(peak, 20_000.0), 0.0),
                (db(low, 1000.0), half),
                (db(low, 20.0), gain as f64),
                (db(low, 20_000.0), 0.0),
                (db(high, 1000.0), half),
                (db(high, 20.0), 0.0),
                (db(high, rate / 2.0), gain as f64),
            ];
            for (i, (got, wanted)) in cases.into_iter().enumerate() {
                assert!((got - wanted).abs() < 0.05, "{gain} dB, {i}: {got:.3}");
            }
        }
    }

    #[test]
    fn the_running_filters_have_the_same_curves() {
        let rate = RATE as f64;
        let n = 1 << 14;
        for f in [
            filter(Kind::Peak, 105.0, 5.0, 0.7),
            filter(Kind::Peak, 3000.0, -8.0, 4.0),
            filter(Kind::LowShelf, 105.0, 6.5, 0.7),
            filter(Kind::HighShelf, 10_000.0, -4.0, 0.7),
            filter(Kind::HighShelf, 2000.0, 9.0, 1.5),
        ] {
            let svf = Svf::new(f, rate);
            let mut memory = [0.0; 2];
            let impulse: Vec<f64> = (0..n)
                .map(|i| svf.run(if i == 0 { 1.0 } else { 0.0 }, svf.mix, &mut memory))
                .collect();
            for hz in [30.0, 105.0, 1000.0, 2000.0, 3000.0, 10_000.0, 19_000.0] {
                let turn = TAU * hz / rate;
                let (re, im) = impulse
                    .iter()
                    .enumerate()
                    .fold((0.0, 0.0), |(re, im), (i, v)| {
                        let (s, c) = (turn * i as f64).sin_cos();
                        (re + v * c, im - v * s)
                    });
                let got = decibels(re * re + im * im);
                let wanted = decibels(f.power(hz, rate));
                assert!((got - wanted).abs() < 0.05, "{f:?} at {hz} Hz: {got:.3}");
            }
        }
    }

    #[test]
    fn the_headroom_counts_the_preamp_and_the_peaks() {
        let headroom = |e: &Equalizer| {
            let mut p = Processor::new();
            p.set(e);
            p.prepare(RATE, 2);
            20.0 * p.headroom.log10()
        };
        let peak = |gain| filter(Kind::Peak, 1000.0, gain, 2.0);
        let cases = [
            // The preamp already makes room: it is kept and nothing more is taken.
            (parametric(-6.0, &[peak(4.0)]), -6.0),
            // No preamp: the peak is taken off everything.
            (parametric(0.0, &[peak(4.0)]), -4.0),
            // Not enough: what is left over.
            (parametric(-2.0, &[peak(6.0)]), -6.0),
            // Two filters on the same place add up.
            (parametric(0.0, &[peak(4.0), peak(3.0)]), -7.0),
            (
                parametric(-1.0, &[filter(Kind::LowShelf, 200.0, 5.0, 0.71)]),
                -5.0,
            ),
            // Only cuts: the preamp alone.
            (parametric(-3.0, &[peak(-6.0)]), -3.0),
        ];
        for (i, (e, wanted)) in cases.into_iter().enumerate() {
            let got = headroom(&e);
            assert!((got - wanted).abs() < 0.05, "{i}: {got:.3}");
        }
    }

    #[test]
    fn a_profile_is_heard_as_its_curve() {
        let peak = filter(Kind::Peak, 1000.0, 6.0, 1.0);
        let e = parametric(-6.0, &[peak]);
        for hz in [1000.0, 100.0, 5000.0] {
            let t = tone(hz, 0.2);
            let got = level(&run(&e, &t), 0) - level(&t, 0);
            // The preamp makes all the room the peak needs, so nothing more is taken.
            let wanted = -6.0 + decibels(peak.power(hz as f64, RATE as f64));
            assert!((got - wanted).abs() < 0.1, "{hz} Hz: {got:.3}");
        }
    }

    #[test]
    fn an_autoeq_profile_is_read() {
        let text = "\u{feff}Preamp: -6.2 dB\r\n\
            Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70\r\n\
            Filter 2: ON PK Fc 180 Hz Gain -3.1 dB Q 0.53\r\n\
            Filter 3: ON PK Fc 1446 Hz Gain 2.4 dB Q 1.85\r\n\
            Filter 4: OFF PK Fc 3000 Hz Gain 4.0 dB Q 2.00\r\n\
            Filter 5: ON PK Fc abc Hz Gain 1.0 dB Q 1.00\r\n\
            Filter 6: ON XYZ Fc 2000 Hz Gain 1.0 dB Q 1.00\r\n\
            Filter 7: ON PK Fc 2000 Hz Gain 1.0 dB\r\n\
            Filter 8: ON PK Fc 5000 Hz Q 2\r\n\
            uma linha qualquer\r\n\
            Filter 9: ON HSC Fc 10000 Hz Gain -2.0 dB Q 0.70\r\n";
        let p = read_autoeq(text).unwrap();
        assert_eq!(p.preamp, -6.2);
        assert_eq!(
            p.filters,
            [
                filter(Kind::LowShelf, 105.0, 5.5, 0.7),
                filter(Kind::Peak, 180.0, -3.1, 0.53),
                filter(Kind::Peak, 1446.0, 2.4, 1.85),
                filter(Kind::Peak, 2000.0, 1.0, 0.71),
                filter(Kind::HighShelf, 10_000.0, -2.0, 0.7),
            ]
        );
        assert_eq!(p.name, "");
        assert_eq!(read_autoeq("{\"volume\": 1}\nnada aqui"), None);
        let many = "Filter 1: ON PK Fc 100 Hz Gain 1 dB Q 1\n".repeat(14);
        assert_eq!(read_autoeq(&many).unwrap().filters.len(), COUNT);
    }

    #[test]
    fn the_filters_survive_a_restart_and_old_settings_still_load() {
        use crate::store::{Settings, Store};
        let dir = crate::decode::tests::temp("parametric");
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = Store::at(dir.clone());
        let s = Settings {
            equalizer: parametric(-6.2, &[filter(Kind::HighShelf, 10_000.0, -2.0, 0.7)]),
            ..Default::default()
        };
        store.save_settings(&s).unwrap();
        assert_eq!(store.settings().equalizer, s.equalizer);

        let old = r#"{"volume": 0.5, "equalizer": {"on": true, "balance": 0.25,
            "bands": [7.0, 6.0, 3.0, 0.0, -1.0, 0.0, 1.0, 2.0, 3.0, 3.0]}}"#;
        std::fs::write(dir.join("settings.json"), old).unwrap();
        let back = store.settings();
        assert_eq!(store.take_notice(), None);
        assert_eq!(back.equalizer, graphic(PRESETS[2].1, 0.25));
    }
}
