//! Room correction: convolves the sound with an impulse file, as made by REW, Dirac or rePhase for
//! a room or headphones. In 64-bit floats, by blocks in the frequency domain, and without delay:
//! what goes in comes out in the same call.

use crate::decode::Source;
use crate::files::replace;
use crate::resample::Resampler;
use crate::source::Media;
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type Bin = Complex<f64>;

/// Frames in a block of the filter.
const BLOCK: usize = 2048;
/// Longer than any filter: such a file is a song.
const LONGEST: f64 = 20.0;
/// What is kept of it. Rooms are silent long before.
const KEPT: f64 = 4.0;
const FILE: &str = "impulse";
/// The largest file taken, in bytes.
pub const LARGEST: u64 = 64 << 20;

/// What the listener chose, as it is saved. The file itself is copied to the app's folder.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub on: bool,
    /// The name of the file that was chosen, empty for none.
    pub name: String,
}

impl Choice {
    /// Loads the impulse that was chosen before.
    pub fn load(&self, dir: &Path) -> Option<Arc<Impulse>> {
        if self.name.is_empty() {
            return None;
        }
        let bytes = std::fs::read(self.file(dir)).ok()?;
        Impulse::read(&self.name, bytes).ok().map(Arc::new)
    }

    fn file(&self, dir: &Path) -> PathBuf {
        let extension = Path::new(&self.name).extension().unwrap_or_default();
        dir.join(FILE).with_extension(extension)
    }

    /// Takes `bytes` as the new impulse and keeps a copy, so that the original may go.
    pub fn take(dir: &Path, name: &str, bytes: Vec<u8>) -> Result<(Choice, Arc<Impulse>), String> {
        let impulse = Impulse::read(name, bytes.clone())?;
        let choice = Choice {
            on: true,
            name: name.into(),
        };
        replace(&choice.file(dir), &bytes)
            .map_err(|e| format!("Não foi possível guardar o arquivo: {e}"))?;
        Ok((choice, Arc::new(impulse)))
    }

    pub fn remove(&mut self, dir: &Path) {
        if !self.name.is_empty() {
            let _ = std::fs::remove_file(self.file(dir));
        }
        *self = Choice::default();
    }
}

/// An impulse file, with its filters for the rates that were played.
pub struct Impulse {
    pub name: String,
    pub rate: u32,
    /// One for both sides, one for each, or the four of left to left, left to right, right to left
    /// and right to right.
    sides: Vec<Vec<f64>>,
    filters: Mutex<Vec<Arc<Spectra>>>,
}

/// The filter for one rate: for each side, the bins of each block.
struct Spectra {
    rate: u32,
    sides: Vec<Vec<Vec<Bin>>>,
    blocks: usize,
    /// Frames until the sound that went in has gone out.
    tail: usize,
}

impl Impulse {
    pub fn read(name: &str, bytes: Vec<u8>) -> Result<Impulse, String> {
        let odd = || format!("“{name}” não é um arquivo de impulso que o sixhz consiga ler.");
        let media = Media {
            stream: Box::new(std::io::Cursor::new(bytes)),
            extension: (Path::new(name).extension()).map(|e| e.to_string_lossy().into_owned()),
            part: None,
        };
        let mut all: Vec<f64> = Vec::new();
        let mut shape = None;
        crate::decode::guarded(|| {
            let mut source = Source::open(media, 0.0)?;
            let mut block = Vec::new();
            while let Some(format) = source.next_as::<f64>(&mut block)? {
                if *shape.get_or_insert((format.rate, format.channels))
                    != (format.rate, format.channels)
                {
                    anyhow::bail!("two formats");
                }
                all.extend_from_slice(&block);
                if all.len() as f64 > LONGEST * f64::from(format.rate) * f64::from(format.channels)
                {
                    anyhow::bail!("too long");
                }
            }
            Ok(())
        })
        .map_err(|e| match e.to_string().as_str() {
            "too long" => format!("“{name}” é longo demais para um impulso. Parece uma música."),
            _ => odd(),
        })?;
        let (rate, channels) = shape.ok_or_else(odd)?;
        if !matches!(channels, 1 | 2 | 4) {
            return Err(format!(
                "“{name}” tem {channels} canais. Um impulso tem 1, 2 ou 4."
            ));
        }
        let channels = usize::from(channels);
        let mut sides: Vec<Vec<f64>> = (0..channels)
            .map(|c| all.iter().skip(c).step_by(channels).copied().collect())
            .collect();
        let peak = all.iter().fold(0.0, |m: f64, s| m.max(s.abs()));
        if !peak.is_finite() || peak < 1e-9 {
            return Err(format!("“{name}” está vazio."));
        }
        // The silence around it only costs time, and at the start it would delay the sound.
        let heard = |s: &f64| s.abs() > peak * 1e-6;
        let begin = (sides.iter().filter_map(|s| s.iter().position(heard)))
            .min()
            .unwrap_or(0);
        let end = (sides.iter().filter_map(|s| s.iter().rposition(heard)))
            .max()
            .map_or(0, |e| e + 1)
            .min(begin + (KEPT * f64::from(rate)) as usize);
        for side in &mut sides {
            side.truncate(end);
            side.drain(..begin);
        }
        let mut impulse = Impulse {
            name: name.into(),
            rate,
            sides,
            filters: Mutex::default(),
        };
        impulse.make_room();
        Ok(impulse)
    }

    /// How long it lasts, in seconds.
    pub fn seconds(&self) -> f64 {
        self.sides[0].len() as f64 / f64::from(self.rate)
    }

    pub fn channels(&self) -> usize {
        self.sides.len()
    }

    /// One line about it for the settings.
    pub fn describe(&self) -> String {
        let sides = match self.channels() {
            1 => "o mesmo filtro nos dois lados",
            2 => "um filtro para cada lado",
            _ => "quatro filtros, com cruzamento entre os lados",
        };
        let long = crate::eq::decimal(self.seconds() * 1000.0, 0);
        format!("{long} ms, {} kHz, {sides}", crate::output::khz(self.rate))
    }

    /// Turned down by what it turns up at its loudest frequency, so that the music still fits.
    /// It never gets louder than it was.
    fn make_room(&mut self) {
        let size = self.sides[0].len().max(2).next_power_of_two();
        let fft = FftPlanner::new().plan_fft_forward(size);
        let power: Vec<Vec<f64>> = (self.sides.iter())
            .map(|side| {
                let mut bins: Vec<Bin> = side.iter().map(|&s| Bin::new(s, 0.0)).collect();
                bins.resize(size, Bin::default());
                fft.process(&mut bins);
                bins[..=size / 2].iter().map(|b| b.norm()).collect()
            })
            .collect();
        // With four, what both sides give to one adds up.
        let most = match &power[..] {
            [a, b, c, d] => (0..a.len())
                .map(|k| (a[k] + c[k]).max(b[k] + d[k]))
                .fold(0.0, f64::max),
            all => all.iter().flatten().copied().fold(0.0, f64::max),
        };
        if most > 1.0 {
            for s in self.sides.iter_mut().flatten() {
                *s /= most;
            }
        }
    }

    /// The filter for `rate`, worked out the first time.
    fn at(&self, rate: u32) -> Option<Arc<Spectra>> {
        let mut filters = self.filters.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(known) = filters.iter().find(|f| f.rate == rate) {
            return Some(known.clone());
        }
        let sides: Vec<Vec<f64>> = (self.sides.iter())
            .map(|side| resampled(side, self.rate, rate))
            .collect::<Option<_>>()?;
        let long = sides[0].len();
        let total: f64 = sides.iter().flatten().map(|s| s * s).sum();
        let mut left = total;
        let tail = (0..long).find(|&i| {
            left -= sides.iter().map(|s| s[i] * s[i]).sum::<f64>();
            left < total * 1e-6
        });
        let fft = FftPlanner::new().plan_fft_forward(2 * BLOCK);
        let blocks = long.div_ceil(BLOCK).max(1);
        let spectra = |side: &Vec<f64>| {
            let one = |i: usize| {
                let mut bins = vec![Bin::default(); 2 * BLOCK];
                let part = side.iter().skip(i * BLOCK).take(BLOCK);
                // The inverse transform multiplies by the size.
                let scale = 1.0 / (2 * BLOCK) as f64;
                bins.iter_mut()
                    .zip(part)
                    .for_each(|(b, s)| b.re = s * scale);
                fft.process(&mut bins);
                bins.truncate(BLOCK + 1);
                bins
            };
            (0..blocks).map(one).collect()
        };
        let made = Arc::new(Spectra {
            rate,
            sides: sides.iter().map(spectra).collect(),
            blocks,
            tail: tail.unwrap_or(long),
        });
        filters.push(made.clone());
        Some(made)
    }

    /// Works out the filter for `rate` ahead, so that the music does not wait for it.
    pub fn prepare(&self, rate: u32) {
        let _ = self.at(rate);
    }
}

/// An impulse at another rate. It has more or fewer samples, each with less or more weight.
fn resampled(side: &[f64], from: u32, to: u32) -> Option<Vec<f64>> {
    if from == to {
        return Some(side.to_vec());
    }
    let peak = side.iter().fold(0.0, |m: f64, s| m.max(s.abs()));
    if peak == 0.0 {
        return Some(vec![0.0]);
    }
    // The resampler takes whole numbers: the largest use nearly all of their bits.
    let scale = 1e9 / peak;
    // A sudden start has a little sound before it at another rate, which needs a place.
    let before = [0; 96].into_iter();
    let whole = side.iter().map(|s| (s * scale).round() as i32);
    let whole: Vec<i32> = before.chain(whole).collect();
    let mut r = Resampler::new(from, to, 1)?;
    r.push(&whole);
    r.finish();
    let ready = r.ready();
    let weight = f64::from(from) / f64::from(to) / scale;
    Some(
        r.take(ready)
            .iter()
            .map(|&s| f64::from(s) * weight)
            .collect(),
    )
}

/// Runs sound through one filter, with the blocks that went in before.
struct Convolver {
    filter: Arc<Spectra>,
    channels: usize,
    /// From which channel, to which, through which side of the filter.
    routes: Vec<(usize, usize, usize)>,
    forward: Arc<dyn Fft<f64>>,
    back: Arc<dyn Fft<f64>>,
    /// The block being filled, for each channel, and how far.
    input: Vec<Vec<f64>>,
    fill: usize,
    /// The bins of the blocks before, for each channel, with the newest at `newest`.
    past: Vec<Vec<Vec<Bin>>>,
    newest: usize,
    /// What the older blocks give to each channel while this one is filled.
    older: Vec<Vec<Bin>>,
    /// What the last block left for this one.
    rest: Vec<Vec<f64>>,
    work: Vec<Bin>,
    scratch: Vec<Bin>,
}

impl Convolver {
    /// None when the filter has nothing for that many channels.
    fn new(filter: Arc<Spectra>, channels: usize) -> Option<Convolver> {
        let routes: Vec<(usize, usize, usize)> = match (filter.sides.len(), channels) {
            (4, 2) => vec![(0, 0, 0), (0, 1, 1), (1, 0, 2), (1, 1, 3)],
            (1, n) => (0..n).map(|c| (c, c, 0)).collect(),
            (2, 1 | 2) => (0..channels).map(|c| (c, c, c)).collect(),
            _ => return None,
        };
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(2 * BLOCK);
        let back = planner.plan_fft_inverse(2 * BLOCK);
        let room = (forward.get_inplace_scratch_len()).max(back.get_inplace_scratch_len());
        let bins = vec![Bin::default(); BLOCK + 1];
        Some(Convolver {
            routes,
            input: vec![vec![0.0; BLOCK]; channels],
            fill: 0,
            past: vec![vec![bins.clone(); filter.blocks]; channels],
            newest: 0,
            older: vec![bins; channels],
            rest: vec![vec![0.0; BLOCK]; channels],
            work: vec![Bin::default(); 2 * BLOCK],
            scratch: vec![Bin::default(); room],
            forward,
            back,
            channels,
            filter,
        })
    }

    /// Filters whole frames in place.
    fn run(&mut self, samples: &mut [f64]) {
        let mut samples = samples;
        while !samples.is_empty() {
            let frames = (samples.len() / self.channels).min(BLOCK - self.fill);
            let (now, next) = samples.split_at_mut(frames * self.channels);
            self.part(now, frames);
            samples = next;
        }
    }

    fn part(&mut self, samples: &mut [f64], frames: usize) {
        let (channels, fill, blocks) = (self.channels, self.fill, self.filter.blocks);
        if fill == 0 {
            self.older.iter_mut().for_each(|o| o.fill(Bin::default()));
            for &(from, to, side) in &self.routes {
                for i in 1..blocks {
                    let sound = &self.past[from][(self.newest + i) % blocks];
                    let filter = &self.filter.sides[side][i];
                    add_product(&mut self.older[to], sound, filter);
                }
            }
        }
        for (c, input) in self.input.iter_mut().enumerate() {
            let new = samples.iter().skip(c).step_by(channels);
            input[fill..].iter_mut().zip(new).for_each(|(i, s)| *i = *s);
        }
        // Two channels go through one transform, as the real and the imaginary part.
        for first in (0..channels).step_by(2) {
            let pair = first + 1 < channels;
            for (i, bin) in self.work.iter_mut().enumerate() {
                let at = |c: usize| self.input[c].get(i).copied().unwrap_or(0.0);
                *bin = Bin::new(at(first), if pair { at(first + 1) } else { 0.0 });
            }
            self.forward
                .process_with_scratch(&mut self.work, &mut self.scratch);
            for k in 0..=BLOCK {
                let (a, b) = (
                    self.work[k],
                    self.work[(2 * BLOCK - k) % (2 * BLOCK)].conj(),
                );
                self.past[first][self.newest][k] = (a + b) * 0.5;
                if pair {
                    let turned = (a - b) * 0.5;
                    self.past[first + 1][self.newest][k] = Bin::new(turned.im, -turned.re);
                }
            }
        }
        let mut sums = self.older.clone();
        for &(from, to, side) in &self.routes {
            let sound = &self.past[from][self.newest];
            add_product(&mut sums[to], sound, &self.filter.sides[side][0]);
        }
        let full = fill + frames == BLOCK;
        for first in (0..channels).step_by(2) {
            let pair = first + 1 < channels;
            let j = Bin::new(0.0, 1.0);
            for k in 0..=BLOCK {
                let a = sums[first][k];
                let b = if pair {
                    sums[first + 1][k]
                } else {
                    Bin::default()
                };
                self.work[k] = a + j * b;
                if k > 0 && k < BLOCK {
                    self.work[2 * BLOCK - k] = a.conj() + j * b.conj();
                }
            }
            self.back
                .process_with_scratch(&mut self.work, &mut self.scratch);
            for c in first..(first + 2).min(channels) {
                let of = |b: &Bin| if c == first { b.re } else { b.im };
                let heard = self.work[fill..].iter().zip(&self.rest[c][fill..]);
                let out = samples.iter_mut().skip(c).step_by(channels);
                for (out, (bin, rest)) in out.zip(heard) {
                    *out = of(bin) + rest;
                }
                if full {
                    let left = self.work[BLOCK..].iter().map(of);
                    self.rest[c].iter_mut().zip(left).for_each(|(r, s)| *r = s);
                }
            }
        }
        self.fill += frames;
        if full {
            self.fill = 0;
            self.input.iter_mut().for_each(|i| i.fill(0.0));
            self.newest = self.newest.checked_sub(1).unwrap_or(blocks - 1);
        }
    }

    fn forget(&mut self) {
        self.fill = 0;
        self.input.iter_mut().for_each(|i| i.fill(0.0));
        self.rest.iter_mut().for_each(|r| r.fill(0.0));
        for bins in self.past.iter_mut().flatten() {
            bins.fill(Bin::default());
        }
    }
}

fn add_product(sum: &mut [Bin], a: &[Bin], b: &[Bin]) {
    for ((s, a), b) in sum.iter_mut().zip(a).zip(b) {
        s.re += a.re * b.re - a.im * b.im;
        s.im += a.re * b.im + a.im * b.re;
    }
}

/// The correction in the path of the sound. It comes and goes over 50 ms, so that nothing clicks.
#[derive(Default)]
pub struct Room {
    wanted: Option<Arc<Impulse>>,
    used: Option<Arc<Impulse>>,
    run: Option<Convolver>,
    rate: u32,
    channels: usize,
    /// How much of the corrected sound is heard, 0 to 1.
    share: f64,
    dry: Vec<f64>,
}

impl Room {
    pub fn set(&mut self, impulse: Option<Arc<Impulse>>) {
        self.wanted = impulse;
    }

    /// The sound to come. The correction is there from its first sample.
    pub fn prepare(&mut self, rate: u32, channels: usize) {
        if (rate, channels) != (self.rate, self.channels) {
            (self.rate, self.channels) = (rate, channels);
            self.change();
            self.share = if self.run.is_some() { 1.0 } else { 0.0 };
        }
    }

    fn change(&mut self) {
        self.used = self.wanted.clone();
        let filter = self.used.as_ref().and_then(|i| i.at(self.rate));
        self.run = filter.and_then(|f| Convolver::new(f, self.channels));
    }

    fn is_settled(&self) -> bool {
        match (&self.used, &self.wanted) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    pub fn is_idle(&self) -> bool {
        self.is_settled() && self.run.is_none()
    }

    /// Frames that still come out after the music ends.
    pub fn tail(&self) -> usize {
        self.run.as_ref().map_or(0, |r| r.filter.tail)
    }

    pub fn forget(&mut self) {
        if let Some(run) = &mut self.run {
            run.forget();
        }
    }

    pub fn run(&mut self, samples: &mut [f64]) {
        if !self.is_settled() && (self.run.is_none() || self.share <= 0.0) {
            self.change();
            self.share = 0.0;
        }
        let aim = if self.is_settled() { 1.0 } else { 0.0 };
        let Some(run) = &mut self.run else {
            return;
        };
        if self.share == aim {
            return run.run(samples);
        }
        self.dry.clear();
        self.dry.extend_from_slice(samples);
        run.run(samples);
        let step = 20.0 / f64::from(self.rate.max(1));
        let dry = self.dry.chunks(self.channels);
        for (frame, dry) in samples.chunks_mut(self.channels).zip(dry) {
            self.share = if aim > self.share {
                (self.share + step).min(aim)
            } else {
                (self.share - step).max(aim)
            };
            for (s, d) in frame.iter_mut().zip(dry) {
                *s = d + (*s - d) * self.share;
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::decode::tests::{noise, temp, write_wav};

    /// An impulse file with these samples, interleaved, as parts of full scale.
    pub fn file(name: &str, samples: &[f64], rate: u32, channels: u16) -> Vec<u8> {
        let path = temp(name);
        let whole: Vec<i32> = samples
            .iter()
            .map(|s| (s * 2_147_483_647.0) as i32)
            .collect();
        write_wav(&path, &whole, rate, channels, 32);
        std::fs::read(path).unwrap()
    }

    fn sound(frames: usize, channels: usize) -> Vec<f64> {
        noise(frames * channels, 24)
            .iter()
            .map(|&s| f64::from(s))
            .collect()
    }

    /// What a convolver must give, worked out the slow way.
    fn slow(input: &[f64], filter: &[f64]) -> Vec<f64> {
        (0..input.len())
            .map(|n| {
                (0..filter.len().min(n + 1))
                    .map(|k| filter[k] * input[n - k])
                    .sum()
            })
            .collect()
    }

    /// The filter was rounded to the 32 bits of its file, and the sound is as loud as it can be.
    fn same(a: &[f64], b: &[f64]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 4.0)
    }

    #[test]
    fn it_gives_what_the_slow_way_gives_in_pieces_of_any_size() {
        let long = BLOCK * 2 + 500;
        let mut filter = vec![0.0; long * 2];
        (filter[0], filter[2 * 700], filter[2 * (long - 1)]) = (0.5, -0.25, 0.125);
        (filter[1], filter[2 * 3000 + 1]) = (0.25, 0.5);
        let impulse = Impulse::read("a.wav", file("a.wav", &filter, 48_000, 2)).unwrap();
        let mut room = Room::default();
        room.set(Some(Arc::new(impulse)));
        room.prepare(48_000, 2);
        let input = sound(9000, 2);
        let mut out = input.clone();
        let mut left = &mut out[..];
        for size in [1, 480, 3000, 77, 2048, 2971, 423].into_iter().cycle() {
            let n = (size * 2).min(left.len());
            let (now, next) = left.split_at_mut(n);
            room.run(now);
            left = next;
            if left.is_empty() {
                break;
            }
        }
        for c in 0..2 {
            let of = |v: &[f64]| v.iter().skip(c).step_by(2).copied().collect::<Vec<_>>();
            let want = slow(&of(&input), &of(&filter));
            assert!(same(&of(&out), &want), "side {c}");
        }
        assert!(room.tail() >= long - 1);
    }

    #[test]
    fn four_channels_cross_the_sides_and_mono_goes_to_both() {
        // Left to right only, and right to left at half.
        let cross = [0.0, 0.5, 0.25, 0.0];
        let impulse = Impulse::read("x.wav", file("x.wav", &cross, 44_100, 4)).unwrap();
        let mut room = Room::default();
        room.set(Some(Arc::new(impulse)));
        room.prepare(44_100, 2);
        let mut out = vec![1000.0, 400.0];
        room.run(&mut out);
        assert!(same(&out, &[100.0, 500.0]), "{out:?}");

        let impulse = Impulse::read("m.wav", file("m.wav", &[0.5], 44_100, 1)).unwrap();
        for channels in [1, 2, 6] {
            let mut room = Room::default();
            room.set(Some(Arc::new(
                Impulse::read("m.wav", file("m.wav", &[0.5], 44_100, 1)).unwrap(),
            )));
            room.prepare(44_100, channels);
            let mut out = vec![1000.0; channels];
            room.run(&mut out);
            assert!(same(&out, &vec![500.0; channels]), "{channels}");
        }
        assert_eq!((impulse.channels(), impulse.rate), (1, 44_100));
    }

    #[test]
    fn a_filter_that_turns_up_is_turned_down() {
        let loud = [0.9, 0.9, 0.9, 0.9];
        let impulse = Impulse::read("l.wav", file("l.wav", &loud, 44_100, 1)).unwrap();
        assert!((impulse.sides[0].iter().sum::<f64>() - 1.0).abs() < 1e-6);
        let soft = Impulse::read("s.wav", file("s.wav", &[0.25], 44_100, 1)).unwrap();
        assert!((soft.sides[0][0] - 0.25).abs() < 1e-6, "left as it is");
    }

    #[test]
    fn at_another_rate_it_does_the_same() {
        // A one-pole low pass: what it does at 1 kHz does not depend on the rate.
        let filter: Vec<f64> = (0..400).map(|i| 0.1 * 0.9f64.powi(i)).collect();
        let impulse = Impulse::read("r.wav", file("r.wav", &filter, 44_100, 1)).unwrap();
        let impulse = Arc::new(impulse);
        let level = |rate: u32| {
            let mut room = Room::default();
            room.set(Some(impulse.clone()));
            room.prepare(rate, 1);
            let turn = std::f64::consts::TAU * 1000.0 / f64::from(rate);
            let mut tone: Vec<f64> = (0..rate)
                .map(|i| 1e6 * (turn * f64::from(i)).sin())
                .collect();
            room.run(&mut tone);
            tone[rate as usize / 2..]
                .iter()
                .fold(0.0, |m: f64, s| m.max(s.abs()))
                / 1e6
        };
        let (a, b) = (level(44_100), level(96_000));
        assert!((a - b).abs() < 0.005 && a > 0.3, "{a} {b}");
    }

    #[test]
    fn it_comes_and_goes_without_a_click() {
        let impulse = Impulse::read("c.wav", file("c.wav", &[0.25], 44_100, 1)).unwrap();
        let mut room = Room::default();
        room.prepare(44_100, 1);
        assert!(room.is_idle());
        let mut all = Vec::new();
        for on in [true, false] {
            room.set(on.then(|| {
                Arc::new(Impulse {
                    name: impulse.name.clone(),
                    rate: impulse.rate,
                    sides: impulse.sides.clone(),
                    filters: Mutex::default(),
                })
            }));
            assert!(!room.is_idle());
            for _ in 0..20 {
                let mut part = vec![1e6; 441];
                room.run(&mut part);
                all.extend(part);
            }
        }
        assert!(room.is_idle(), "gone again");
        let most = all
            .windows(2)
            .map(|w| (w[0] - w[1]).abs())
            .fold(0.0, f64::max);
        assert!(most < 1000.0, "{most}");
        let least = all.iter().copied().fold(f64::MAX, f64::min);
        assert!((least - 250_000.0).abs() < 100.0, "{least}");
    }

    #[test]
    fn what_is_no_impulse_is_refused_and_a_copy_is_kept() {
        let dir = temp("room");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Choice::take(&dir, "nada.wav", b"nada".to_vec()).is_err());
        assert!(Impulse::read("v.wav", file("v.wav", &[0.0; 64], 44_100, 1)).is_err());
        assert!(Impulse::read("t.wav", file("t.wav", &[0.5; 30], 44_100, 3)).is_err());
        let song = vec![0.1; 8000 * 21];
        let error = Impulse::read("m.wav", file("m2.wav", &song, 8000, 1))
            .err()
            .unwrap();
        assert!(error.contains("música"), "{error}");

        let bytes = file("sala.wav", &[0.5, 0.1], 44_100, 1);
        let (mut choice, _) = Choice::take(&dir, "sala.wav", bytes).unwrap();
        assert!(choice.on);
        assert_eq!(choice.load(&dir).unwrap().name, "sala.wav");
        choice.remove(&dir);
        assert!(choice.load(&dir).is_none() && std::fs::read_dir(&dir).unwrap().count() == 0);
    }
}
