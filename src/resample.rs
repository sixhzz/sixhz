//! Changes the sample rate for a device that does not take the file's own: a windowed-sinc
//! polyphase filter in 64-bit floats, flat to 0.45 of the lower rate and 140 dB down from its half.

use rustfft::{FftPlanner, num_complex::Complex};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::f64::consts::PI;

/// Attenuation of the stopband, with room above the 120 dB the result must reach.
const STOPBAND_DB: f64 = 140.0;
/// Edges of the passband and of the stopband, as parts of the lower of the two rates.
const PASS: f64 = 0.45;
const STOP: f64 = 0.5;
/// The passband of [`Cut::Soft`].
const PASS_SOFT: f64 = 0.36;
/// A longer filter than this stays linear: turning it takes too much memory. No usual pair of
/// rates needs one.
const MAX_TURNED: usize = 200_000;
/// An odd pair of rates would need a table too large: such files go to the Windows mixer.
const MAX_PHASES: u64 = 4096;
/// Output kept back, so that the filter of a next track at another rate can overlap the end of
/// this one. Longer than the delay of any filter for rates from 22.05 kHz up.
const HOLD_SECONDS: f64 = 0.005;

/// How the filter cuts off what the lower rate cannot hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cut {
    /// Steep, and every frequency is as late as the others.
    #[default]
    Linear,
    /// As steep, without any ringing before a sound.
    Minimum,
    /// Not steep, with the least ringing. The highest treble gets a little softer.
    Soft,
}

impl Cut {
    pub const ALL: [(Cut, &str, &str); 3] = [
        (
            Cut::Linear,
            "Fase linear",
            "O mais exato: corte firme e todas as frequências juntas no tempo",
        ),
        (
            Cut::Minimum,
            "Fase mínima",
            "Corte firme sem eco antes das batidas, só depois delas",
        ),
        (
            Cut::Soft,
            "Corte suave",
            "Quase sem eco nas batidas, com o finzinho do agudo mais leve",
        ),
    ];

    pub fn name(self) -> &'static str {
        Cut::ALL[self as usize].1
    }
}

/// True when sound at `from` can be resampled to `to`.
pub fn supports(from: u32, to: u32) -> bool {
    from > 0 && to > 0 && u64::from(to / gcd(from, to)) <= MAX_PHASES
}

/// The fewest frames of each rate that last equally long.
pub fn step(from: u32, to: u32) -> (u32, u32) {
    let g = gcd(from, to).max(1);
    (from / g, to / g)
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The filter for one pair of rates, `from * up == to * down`.
struct Filter {
    up: u64,
    down: u64,
    taps: usize,
    /// Outputs that come before the one lined up with the first input.
    delay: u64,
    /// `taps` coefficients for each of the `up` phases, in the order of the input, oldest first.
    coefs: Vec<f64>,
}

impl Filter {
    fn new(from: u32, to: u32, cut: Cut) -> Filter {
        let g = gcd(from, to);
        let (up, down) = (u64::from(to / g), u64::from(from / g));
        if up == down {
            return Filter {
                up: 1,
                down: 1,
                taps: 1,
                delay: 0,
                coefs: vec![1.0],
            };
        }
        // Frequencies in cycles per step of the rate both share, `from * up`.
        let fine = f64::from(from) * up as f64;
        let low = f64::from(from.min(to));
        let pass = if cut == Cut::Soft { PASS_SOFT } else { PASS };
        let cutoff = (pass + STOP) / 2.0 * low / fine;
        let width = 2.0 * PI * (STOP - pass) * low / fine;
        // Kaiser's estimate of the length that reaches the attenuation over that width.
        let half = ((STOPBAND_DB - 7.95) / (2.285 * width) / 2.0).ceil() as u64;
        let beta = 0.1102 * (STOPBAND_DB - 8.7);
        let window = 1.0 / bessel_i0(beta);
        let mut shape: Vec<f64> = (0..=2 * half)
            .map(|n| {
                let x = n as f64 - half as f64;
                let r = x / half as f64;
                let arg = 2.0 * PI * cutoff * x;
                let sinc = if x == 0.0 { 1.0 } else { arg.sin() / arg };
                2.0 * cutoff * sinc * bessel_i0(beta * (1.0 - r * r).sqrt()) * window
            })
            .collect();
        // How late the low frequencies come out.
        let mut middle = half;
        if cut == Cut::Minimum && shape.len() <= MAX_TURNED {
            shape = turned(&shape);
            let late: f64 = (shape.iter().zip(0u32..))
                .map(|(c, n)| c * f64::from(n))
                .sum();
            middle = (late / shape.iter().sum::<f64>()).round() as u64;
        }
        // A whole number of outputs late, so that the output keeps the input's time exactly.
        let delay = middle.div_ceil(down);
        let first = (delay * down - middle) as usize;
        let taps = (first + shape.len()).div_ceil(up as usize);
        let mut coefs = vec![0.0; up as usize * taps];
        for (n, value) in (first..).zip(shape) {
            let (phase, age) = (n % up as usize, n / up as usize);
            coefs[phase * taps + taps - 1 - age] = value;
        }
        // Each phase passes a constant at its own level: together they sum to `up`.
        let sum: f64 = coefs.iter().sum();
        coefs.iter_mut().for_each(|c| *c *= up as f64 / sum);
        Filter {
            up,
            down,
            taps,
            delay,
            coefs,
        }
    }
}

/// The filter with the same curve that comes as early as it can, by way of its cepstrum.
fn turned(shape: &[f64]) -> Vec<f64> {
    let size = (shape.len() * 8).next_power_of_two();
    let mut planner = FftPlanner::new();
    let (there, back) = (
        planner.plan_fft_forward(size),
        planner.plan_fft_inverse(size),
    );
    let mut all: Vec<Complex<f64>> = shape.iter().map(|&c| c.into()).collect();
    all.resize(size, Complex::default());
    there.process(&mut all);
    // Below this there is nothing to hear, and the logarithm of nothing has no end.
    let least = all.iter().map(|c| c.norm()).fold(0.0, f64::max) * 1e-9;
    (all.iter_mut()).for_each(|c| *c = c.norm().max(least).ln().into());
    back.process(&mut all);
    let part = 1.0 / size as f64;
    for (i, c) in all.iter_mut().enumerate() {
        *c *= match i {
            0 => part,
            i if i == size / 2 => part,
            i if i < size / 2 => 2.0 * part,
            _ => 0.0,
        };
    }
    there.process(&mut all);
    all.iter_mut().for_each(|c| *c = c.exp());
    back.process(&mut all);
    all[..shape.len()].iter().map(|c| c.re * part).collect()
}

fn bessel_i0(x: f64) -> f64 {
    let q = x * x / 4.0;
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-17 {
        term *= q / (k * k);
        sum += term;
        k += 1.0;
    }
    sum
}

/// Eight sums side by side, so that the processor can work on several at once.
fn dot(a: &[f64], b: &[f64]) -> f64 {
    let mut sums = [0.0; 8];
    let ((a8, a_rest), (b8, b_rest)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    let rest: f64 = a_rest.iter().zip(b_rest).map(|(x, y)| x * y).sum();
    for (x, y) in a8.iter().zip(b8) {
        for ((s, x), y) in sums.iter_mut().zip(x).zip(y) {
            *s += x * y;
        }
    }
    sums.iter().sum::<f64>() + rest
}

/// Interleaved samples in at one rate, out at another. The source rate can change between
/// tracks without a gap: the end of one and the start of the next overlap, as they would in one
/// band-limited signal.
pub struct Resampler {
    from: u32,
    to: u32,
    channels: usize,
    cut: Cut,
    filter: Filter,
    /// Input of each channel, starting with the oldest that the next output still needs.
    history: Vec<Vec<f64>>,
    /// Input index of `history[_][0]`, negative while it holds the silence before the start.
    first: i64,
    /// Input frames this filter got, and outputs it worked out. The first `skip` are dropped.
    fed: u64,
    made: u64,
    skip: u64,
    /// Interleaved output not taken yet. Frames from `write` on can still be added to.
    pending: VecDeque<f64>,
    write: usize,
    hold: usize,
    out: Vec<i32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Option<Resampler> {
        Resampler::with(Cut::Linear, from, to, channels)
    }

    pub fn with(cut: Cut, from: u32, to: u32, channels: usize) -> Option<Resampler> {
        if !supports(from, to) || channels == 0 {
            return None;
        }
        let mut r = Resampler {
            from,
            to,
            channels,
            cut,
            filter: Filter::new(from, to, cut),
            history: Vec::new(),
            first: 0,
            fed: 0,
            made: 0,
            skip: 0,
            pending: VecDeque::new(),
            write: 0,
            hold: 0,
            out: Vec::new(),
        };
        r.reset();
        Some(r)
    }

    /// True when the samples are changed, not only passed on.
    pub fn changes(&self) -> bool {
        self.from != self.to
    }

    /// Forgets everything, as after a seek.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.write = 0;
        self.hold = (HOLD_SECONDS * f64::from(self.to)).ceil() as usize;
        self.start(self.filter.delay);
    }

    fn start(&mut self, skip: u64) {
        let silence = self.filter.taps - 1;
        self.history = vec![vec![0.0; silence]; self.channels];
        self.first = -(silence as i64);
        self.fed = 0;
        self.made = 0;
        self.skip = skip;
    }

    /// Input frames to push for about `frames` more output frames.
    pub fn wants(&self, frames: usize) -> usize {
        let f = &self.filter;
        (frames as u64 * f.down).div_ceil(f.up).max(1) as usize
    }

    pub fn push(&mut self, input: &[i32]) {
        let channels = self.channels;
        for (c, history) in self.history.iter_mut().enumerate() {
            let samples = input.iter().skip(c).step_by(channels);
            history.extend(samples.map(|&s| f64::from(s)));
        }
        self.fed += (input.len() / channels) as u64;
        self.run();
    }

    /// Works out every output that the input received allows.
    fn run(&mut self) {
        let f = &self.filter;
        loop {
            let at = self.made * f.down;
            let (newest, phase) = (at / f.up, (at % f.up) as usize);
            if newest >= self.fed {
                break;
            }
            self.made += 1;
            if self.made <= self.skip {
                continue;
            }
            let start = (newest as i64 + 1 - f.taps as i64 - self.first) as usize;
            let coefs = &f.coefs[phase * f.taps..][..f.taps];
            let frame = self.write * self.channels;
            for (c, history) in self.history.iter().enumerate() {
                let y = dot(&history[start..start + f.taps], coefs);
                match self.pending.get_mut(frame + c) {
                    Some(p) => *p += y,
                    None => self.pending.push_back(y),
                }
            }
            self.write += 1;
        }
        // Input that no output needs any more goes, a block at a time.
        let next = (self.made * f.down / f.up) as i64;
        let unused = next + 1 - f.taps as i64 - self.first;
        if unused > 8192 {
            for history in &mut self.history {
                history.drain(..unused as usize);
            }
            self.first += unused;
        }
    }

    /// Frames that can be taken: those nothing will be added to, less the part kept back.
    pub fn ready(&self) -> usize {
        let frames = self.pending.len() / self.channels;
        self.write.min(frames.saturating_sub(self.hold))
    }

    /// Up to `frames` frames of output, rounded to whole samples.
    pub fn take(&mut self, frames: usize) -> &[i32] {
        let frames = frames.min(self.ready());
        self.out.clear();
        let samples = self.pending.drain(..frames * self.channels);
        // `as` saturates, so a peak between samples above full scale is clipped, not wrapped.
        self.out.extend(samples.map(|v| v.round() as i32));
        self.write -= frames;
        &self.out
    }

    /// The pending frame that output `index` of the present filter goes to.
    fn frame_of(&self, index: u64) -> i64 {
        index as i64 - self.made.max(self.skip) as i64 + self.write as i64
    }

    /// Output index, in the present filter, where its input ends.
    fn end(&self) -> u64 {
        let f = &self.filter;
        f.delay + (2 * self.fed * f.up + f.down) / (2 * f.down)
    }

    /// Lets the input fade out of the filter.
    fn flush(&mut self) {
        let silence = vec![0; self.filter.taps * self.channels];
        self.push(&silence);
    }

    /// Goes on with input at another rate. False when that rate cannot be resampled.
    pub fn switch(&mut self, from: u32) -> bool {
        if from == self.from {
            return true;
        }
        if !supports(from, self.to) {
            return false;
        }
        let end = self.end();
        self.flush();
        let filter = Filter::new(from, self.to, self.cut);
        let begin = self.frame_of(end) - filter.delay as i64;
        let frames = (self.pending.len() / self.channels) as i64;
        if begin > frames {
            self.pending.resize(begin as usize * self.channels, 0.0);
        }
        self.filter = filter;
        self.from = from;
        self.write = begin.max(0) as usize;
        self.start((-begin).max(0) as u64);
        true
    }

    /// The input ended: all of it can be taken, up to the point that matches its length.
    pub fn finish(&mut self) {
        let end = self.end();
        self.flush();
        let frames = self.frame_of(end).max(0) as usize;
        self.pending.truncate(frames * self.channels);
        self.write = self.pending.len() / self.channels;
        self.hold = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustfft::FftPlanner;
    use rustfft::num_complex::Complex;
    use std::time::Instant;

    const FULL: f64 = 2_147_483_648.0;

    fn tone(rate: u32, frames: usize, f: impl Fn(f64) -> f64) -> Vec<i32> {
        (0..frames)
            .map(|i| (f(i as f64 / f64::from(rate)) * FULL).round() as i32)
            .collect()
    }

    fn sine(rate: u32, hz: f64, level: f64, frames: usize) -> Vec<i32> {
        tone(rate, frames, |t| level * (2.0 * PI * hz * t).sin())
    }

    /// In pieces of uneven size, as the output thread sends them.
    fn resample(from: u32, to: u32, input: &[i32]) -> Vec<f64> {
        resample_with(Cut::Linear, from, to, input)
    }

    fn resample_with(cut: Cut, from: u32, to: u32, input: &[i32]) -> Vec<f64> {
        let mut r = Resampler::with(cut, from, to, 1).unwrap();
        let mut out = Vec::new();
        let mut take = |r: &mut Resampler| {
            let ready = r.ready();
            out.extend(r.take(ready).iter().map(|&s| f64::from(s)));
        };
        for (i, piece) in input.chunks(3000).enumerate() {
            let (a, b) = piece.split_at(piece.len().min(i * 37 % 1000));
            r.push(a);
            take(&mut r);
            r.push(b);
            take(&mut r);
        }
        r.finish();
        take(&mut r);
        out
    }

    /// Power in each bin, after a window if one is given.
    fn spectrum(samples: &[f64], window: Option<f64>) -> Vec<f64> {
        let n = samples.len();
        let shape = |i: usize| match window {
            Some(beta) => {
                let r = 2.0 * i as f64 / (n - 1) as f64 - 1.0;
                bessel_i0(beta * (1.0 - r * r).sqrt()) / bessel_i0(beta)
            }
            None => 1.0,
        };
        let mut bins: Vec<Complex<f64>> = samples
            .iter()
            .enumerate()
            .map(|(i, &s)| Complex::new(s * shape(i), 0.0))
            .collect();
        FftPlanner::new().plan_fft_forward(n).process(&mut bins);
        bins[..n / 2].iter().map(|c| c.norm_sqr()).collect()
    }

    fn db(ratio: f64) -> f64 {
        10.0 * ratio.log10()
    }

    #[test]
    fn a_1_khz_sine_comes_out_clean_and_at_its_level() {
        for (from, to) in [
            (44_100, 96_000),
            (96_000, 44_100),
            (44_100, 48_000),
            (48_000, 192_000),
        ] {
            let input = sine(from, 1000.0, 0.9, from as usize * 5 / 4);
            let out = resample(from, to, &input);
            // One second, so that the tone falls on a bin and needs no window.
            let power = spectrum(&out[to as usize / 8..][..to as usize], None);
            let n = to as f64;
            let level = (power[1000].sqrt() * 2.0 / n / FULL / 0.9).log10() * 20.0;
            let rest: f64 = power[1..].iter().sum::<f64>() - power[1000];
            let thd_n = db(rest / power[1000]);
            assert!(thd_n < -110.0, "{from} → {to}: THD+N {thd_n:.1} dB");
            assert!(level.abs() < 0.001, "{from} → {to}: {level:.5} dB");
        }
    }

    #[test]
    fn the_passband_is_flat_up_to_0_45_of_the_lower_rate() {
        for (from, to) in [(44_100, 96_000), (96_000, 44_100)] {
            for hz in [20, 5_000, 15_000, 19_800] {
                let input = sine(from, hz as f64, 0.5, from as usize * 5 / 4);
                let out = resample(from, to, &input);
                let power = spectrum(&out[to as usize / 8..][..to as usize], None);
                let level = 20.0 * (power[hz].sqrt() * 2.0 / f64::from(to) / FULL / 0.5).log10();
                assert!(level.abs() < 0.001, "{from} → {to}, {hz} Hz: {level:.5} dB");
            }
        }
    }

    #[test]
    fn a_sweep_leaves_its_images_more_than_110_db_down() {
        let (from, to) = (44_100, 96_000);
        // From 20 Hz to 20 kHz in 1.2 s: everything above 22.05 kHz in the output is an image.
        let rise = (1000f64).ln() / 1.2;
        let input = tone(from, from as usize * 6 / 5, |t| {
            0.9 * (2.0 * PI * 20.0 * ((rise * t).exp() - 1.0) / rise).sin()
        });
        let out = resample(from, to, &input);
        let power = spectrum(&out[out.len() - to as usize..], Some(20.0));
        let sweep: f64 = power[..20_000].iter().sum();
        let images: f64 = power[22_500..].iter().sum();
        let rejection = db(images / sweep);
        assert!(rejection < -110.0, "images at {rejection:.1} dB");
    }

    #[test]
    fn tones_above_the_new_half_rate_are_removed_not_folded_back() {
        let (from, to) = (96_000, 44_100);
        for hz in [22_500.0, 30_000.0, 47_000.0] {
            let input = sine(from, hz, 0.9, from as usize / 2);
            let out = resample(from, to, &input);
            let power = |s: &[f64]| s.iter().map(|v| v * v).sum::<f64>() / s.len() as f64;
            let input: Vec<f64> = input.iter().map(|&s| f64::from(s)).collect();
            let left = db(power(&out[2205..out.len() - 2205]) / power(&input));
            assert!(left < -120.0, "{hz} Hz: {left:.1} dB folded back");
        }
    }

    #[test]
    fn the_other_filters_are_clean_too_and_ring_as_they_should() {
        for (i, (cut, name, _)) in Cut::ALL.into_iter().enumerate() {
            assert_eq!((cut as usize, cut.name()), (i, name));
            // Clean, at its level, and nothing folded back.
            for (from, to) in [(44_100, 96_000), (96_000, 44_100)] {
                let input = sine(from, 1000.0, 0.9, from as usize * 5 / 4);
                let out = resample_with(cut, from, to, &input);
                let wanted = input.len() as f64 * f64::from(to) / f64::from(from);
                assert_eq!(out.len(), wanted.round() as usize, "{name}");
                let power = spectrum(&out[to as usize / 8..][..to as usize], None);
                let level = 20.0 * (power[1000].sqrt() * 2.0 / f64::from(to) / FULL / 0.9).log10();
                let rest: f64 = power[1..].iter().sum::<f64>() - power[1000];
                let thd_n = db(rest / power[1000]);
                assert!(thd_n < -110.0, "{name}: THD+N {thd_n:.1} dB");
                assert!(level.abs() < 0.001, "{name}: {level:.5} dB");
                // It comes out when it should, also from the filter that is not symmetrical.
                let ideal = sine(to, 1000.0, 0.9, out.len());
                let middle = out.len() / 2..out.len() / 2 + 500;
                let error =
                    (middle.map(|i| (out[i] - f64::from(ideal[i])).abs())).fold(0.0, f64::max);
                assert!(error / FULL < 2e-2, "{name}: {}", error / FULL);
            }
            let high = sine(96_000, 23_000.0, 0.9, 48_000);
            let out = resample_with(cut, 96_000, 44_100, &high);
            let power = |s: &[f64]| s.iter().map(|v| v * v).sum::<f64>() / s.len() as f64;
            let left = db(power(&out[2205..out.len() - 2205]) / (0.405 * FULL * FULL));
            assert!(left < -110.0, "{name}: {left:.1} dB folded back");
        }
        // What rings before the loudest part of a click, as a part of the whole.
        let mut click = vec![0; 8820];
        click[4410] = i32::MAX / 2;
        let before = |cut| {
            let out = resample_with(cut, 44_100, 88_200, &click);
            let all: f64 = out.iter().map(|v| v * v).sum();
            let peak = (0..out.len()).max_by(|&a, &b| out[a].abs().total_cmp(&out[b].abs()));
            let early = &out[..peak.unwrap() - 24];
            db(early.iter().map(|v| v * v).sum::<f64>() / all)
        };
        let [linear, minimum, soft] = Cut::ALL.map(|c| before(c.0));
        assert!(
            minimum < linear - 25.0,
            "{minimum:.1} against {linear:.1} dB"
        );
        assert!(soft < linear - 8.0, "{soft:.1} against {linear:.1} dB");
    }

    #[test]
    fn the_output_keeps_time_with_the_input_over_a_long_run() {
        let (from, to) = (44_100, 48_000);
        let seconds = 8;
        let input = sine(from, 1000.0, 0.9, from as usize * seconds);
        let out = resample(from, to, &input);
        assert_eq!(out.len(), to as usize * seconds, "frames gained or lost");
        // No delay and no drift: late samples sit where the tone says, not a sample off.
        let ideal = sine(to, 1000.0, 0.9, out.len());
        let late = out.len() - to as usize / 2..out.len() - to as usize / 10;
        let error = late
            .map(|i| (out[i] - f64::from(ideal[i])).abs())
            .fold(0.0, f64::max);
        assert!(
            error / FULL < 1e-6,
            "off by {:.1} dB",
            20.0 * (error / FULL).log10()
        );

        let mut whole = Resampler::new(from, to, 1).unwrap();
        whole.push(&input);
        whole.finish();
        let ready = whole.ready();
        let at_once: Vec<f64> = whole.take(ready).iter().map(|&s| f64::from(s)).collect();
        assert_eq!(at_once, out, "the size of the pieces changed the sound");
    }

    /// A 1 kHz tone cut mid-cycle after 0.503 s, and its continuation at `rate`.
    fn halves(rate: u32) -> (Vec<i32>, Vec<i32>) {
        let first = 147 * 151;
        let join = first as f64 / 44_100.0;
        let a = sine(44_100, 1000.0, 0.9, first);
        let b = tone(rate, rate as usize / 2, |t| {
            0.9 * (2.0 * PI * 1000.0 * (join + t)).sin()
        });
        (a, b)
    }

    fn joined(a: &[i32], rate: u32, b: &[i32]) -> Vec<f64> {
        let mut r = Resampler::new(44_100, 96_000, 1).unwrap();
        let mut out = Vec::new();
        r.push(a);
        out.extend(r.take(usize::MAX).iter().map(|&s| f64::from(s)));
        assert!(r.switch(rate));
        r.push(b);
        r.finish();
        out.extend(r.take(usize::MAX).iter().map(|&s| f64::from(s)));
        out
    }

    #[test]
    fn tracks_at_one_rate_join_without_a_click() {
        let (a, b) = halves(44_100);
        let out = joined(&a, 44_100, &b);
        let ideal = sine(96_000, 1000.0, 0.9, out.len());
        let error = (48_320 - 960..48_320 + 960)
            .map(|i| (out[i] - f64::from(ideal[i])).abs())
            .fold(0.0, f64::max);
        assert!(
            error / FULL < 1e-6,
            "{:.1} dB",
            20.0 * (error / FULL).log10()
        );
    }

    #[test]
    fn tracks_at_two_rates_join_as_one_signal() {
        let (a, b) = halves(48_000);
        let out = joined(&a, 48_000, &b);
        assert_eq!(
            out.len(),
            48_320 + 48_000,
            "a gap or an overlap at the join"
        );
        // Each track alone, with silence after the first and before the second to hold the
        // filters' ringing: the join must be their sum, nothing lost and nothing doubled.
        let tail: Vec<i32> = a.iter().copied().chain([0; 4410]).collect();
        let head: Vec<i32> = [0; 4800].into_iter().chain(b).collect();
        let (tail, head) = (
            resample(44_100, 96_000, &tail),
            resample(48_000, 96_000, &head),
        );
        let error = (0..out.len())
            .map(|i| {
                let a = tail.get(i).copied().unwrap_or(0.0);
                let b = (i + 9600).checked_sub(48_320).map_or(0.0, |j| head[j]);
                (out[i] - a - b).abs()
            })
            .fold(0.0, f64::max);
        assert!(error <= 2.0, "off by {error} at the join");
    }

    #[test]
    fn a_rate_the_device_takes_passes_bit_exact() {
        let input = sine(96_000, 1000.0, 0.9, 10_000);
        let mut r = Resampler::new(96_000, 96_000, 1).unwrap();
        assert!(!r.changes());
        r.push(&input);
        r.finish();
        assert_eq!(r.take(usize::MAX), &input[..]);
    }

    #[test]
    fn resampling_192_khz_stereo_takes_a_small_part_of_a_core() {
        let input = sine(192_000, 1000.0, 0.5, 2 * 192_000 / 4);
        for (from, to) in [(44_100, 192_000), (176_400, 192_000), (192_000, 44_100)] {
            let mut r = Resampler::new(from, to, 2).unwrap();
            let frames = from as usize / 4;
            let started = Instant::now();
            for piece in input[..2 * frames].chunks(2 * 1024) {
                r.push(piece);
                let ready = r.ready();
                r.take(ready);
            }
            let share = started.elapsed().as_secs_f64() / 0.25;
            eprintln!(
                "{from} → {to}, 2 channels: {:.1} ms per second",
                share * 1000.0
            );
            // Unoptimised test builds are many times slower than the app.
            let limit = if cfg!(debug_assertions) { 10.0 } else { 0.1 };
            assert!(share < limit, "{share:.3} s per second of sound");
        }
    }

    #[test]
    fn odd_pairs_of_rates_are_left_to_the_windows_mixer() {
        assert!(supports(44_100, 96_000) && supports(11_025, 192_000));
        assert!(!supports(44_056, 48_000));
        assert!(Resampler::new(44_056, 48_000, 2).is_none());
    }
}
