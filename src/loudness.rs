//! The same volume from track to track. The gain comes from the ReplayGain tags, or from the
//! loudness measured once in the background (EBU R128), and the player applies it with the volume.

use crate::analysis::{Entry, Kept, LOUDNESS, News, Work};
use crate::library::{Library, Track};
use crate::source::TrackId;
use lofty::config::ParseOptions;
use lofty::prelude::*;

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

/// Goes up when the numbers change meaning, so old ones are measured again.
const VERSION: u32 = 1;
/// The loudness that ReplayGain 2.0 brings every track to.
const TARGET: f64 = -18.0;
/// R128 tags count from this loudness instead.
const R128_REFERENCE: f64 = -23.0;
/// The highest a peak may reach after the gain, in dB of full scale. There is no limiter.
const CEILING: f64 = -1.0;
const ABSOLUTE_GATE: f64 = -70.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Leveling {
    #[default]
    Off,
    Track,
    Album,
    /// By album while the queue plays an album in order, otherwise by track.
    Auto,
}

impl Leveling {
    pub const CHOICES: [(Leveling, &str); 4] = [
        (Leveling::Off, "Desligado"),
        (Leveling::Track, "Por faixa"),
        (Leveling::Album, "Por álbum"),
        (Leveling::Auto, "Automático"),
    ];
}

/// A gain in dB, with the true peak (1.0 is full scale) that it must keep under the ceiling.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Gain {
    pub db: f64,
    pub peak: Option<f64>,
}

impl Gain {
    /// Lowered as far as the peak needs: louder parts are never squashed.
    pub fn safe_db(self) -> f64 {
        match self.peak.filter(|p| *p > 0.0) {
            Some(peak) => self.db.min(CEILING - 20.0 * peak.log10()),
            None => self.db,
        }
    }
}

/// What the player needs to know about one track.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Gains {
    pub track: Option<Gain>,
    pub album: Option<Gain>,
}

pub type Table = Arc<HashMap<TrackId, Gains>>;

/// The gain in dB for a track that starts now. Unknown is 0 dB.
pub fn choose(mode: Leveling, gains: Option<&Gains>, album_in_order: bool) -> f64 {
    let gains = gains.copied().unwrap_or_default();
    let gain = match mode {
        Leveling::Off => None,
        Leveling::Track => gains.track,
        Leveling::Album => gains.album,
        Leveling::Auto if album_in_order => gains.album,
        Leveling::Auto => gains.track,
    };
    gain.map_or(0.0, Gain::safe_db)
}

/// True when the track at `at` follows or comes before the next track of its own album.
pub fn album_in_order(tracks: &[&Track], at: usize) -> bool {
    let in_order = |a: &Track, b: &Track| {
        (a.album == b.album && a.album_artist == b.album_artist)
            && (a.disc, a.number) < (b.disc, b.number)
    };
    let before = at.checked_sub(1).and_then(|i| tracks.get(i));
    let after = tracks.get(at + 1);
    let Some(this) = tracks.get(at) else {
        return false;
    };
    before.is_some_and(|b| in_order(b, this)) || after.is_some_and(|a| in_order(this, a))
}

/// ReplayGain as the tags give it: dB for the gains, 1.0 for a full scale peak.
#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tagged {
    track: Option<f64>,
    track_peak: Option<f64>,
    album: Option<f64>,
    album_peak: Option<f64>,
}

/// "-6.48 dB", "+1,2 dB" or "0.98".
fn number(text: String) -> Option<f64> {
    let text = text.trim();
    let digits = |c: char| c.is_ascii_digit() || "+-.,".contains(c);
    let end = text.find(|c: char| !digits(c)).unwrap_or(text.len());
    let value: f64 = text[..end].replace(',', ".").parse().ok()?;
    value.is_finite().then_some(value)
}

/// R128 tags hold a whole number of 1/256 dB, counted from -23 LUFS.
fn r128(text: String) -> Option<f64> {
    let steps: i32 = text.trim().parse().ok()?;
    Some(steps as f64 / 256.0 + TARGET - R128_REFERENCE)
}

impl Tagged {
    fn read(get: impl Fn(ItemKey) -> Option<String>) -> Tagged {
        Tagged {
            track: (get(ItemKey::ReplayGainTrackGain).and_then(number))
                .or_else(|| get(ItemKey::R128TrackGain).and_then(r128)),
            track_peak: get(ItemKey::ReplayGainTrackPeak).and_then(number),
            album: (get(ItemKey::ReplayGainAlbumGain).and_then(number))
                .or_else(|| get(ItemKey::R128AlbumGain).and_then(r128)),
            album_peak: get(ItemKey::ReplayGainAlbumPeak).and_then(number),
        }
    }

    /// Then there is nothing to measure.
    pub fn has_track_gain(&self) -> bool {
        self.track.is_some()
    }

    fn from_file(path: &Path) -> Tagged {
        let options = ParseOptions::new().read_cover_art(false);
        let Ok(file) = crate::dsd::tags(path, options) else {
            return Tagged::default();
        };
        let get = |key: ItemKey| {
            let mut tags = file.tags().iter();
            tags.find_map(|t| t.get_string(key).map(str::to_string))
        };
        Tagged::read(get)
    }
}

/// The gains the tags give, without measuring anything.
pub fn tagged(get: impl Fn(ItemKey) -> Option<String>) -> Gains {
    let tags = Tagged::read(get);
    let gain = |db: Option<f64>, peak| db.map(|db| Gain { db, peak });
    Gains {
        track: gain(tags.track, tags.track_peak),
        album: gain(tags.album, tags.album_peak),
    }
}

/// One filter of the K weighting.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two filters of ITU-R BS.1770, worked out for any rate.
fn k_weighting(rate: u32) -> [Biquad; 2] {
    let rate = rate as f64;
    let k = (std::f64::consts::PI * 1681.974450955533 / rate).tan();
    let (q, vh) = (0.7071752369554196, 10f64.powf(3.999843853973347 / 20.0));
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad {
        b: [
            (vh + vb * k / q + k * k) / a0,
            2.0 * (k * k - vh) / a0,
            (vh - vb * k / q + k * k) / a0,
        ],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    let k = (std::f64::consts::PI * 38.13547087602444 / rate).tan();
    let q = 0.5003270373238773;
    let a0 = 1.0 + k / q + k * k;
    let high_pass = Biquad {
        b: [1.0, -2.0, 1.0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    [shelf, high_pass]
}

const TAPS: usize = 12;

/// Finds peaks between the samples by upsampling, four times below 96 kHz.
struct Upsampler {
    factor: usize,
    /// For each phase, `TAPS` weights.
    phases: Vec<[f64; TAPS]>,
    history: Vec<[f64; TAPS]>,
}

impl Upsampler {
    fn new(rate: u32, channels: usize) -> Upsampler {
        let factor = match rate {
            0..96_000 => 4,
            96_000..192_000 => 2,
            _ => 1,
        };
        let length = TAPS * factor;
        let center = (length - 1) as f64 / 2.0;
        let tap = |i: usize| {
            let x = (i as f64 - center) / factor as f64;
            let sinc = if x == 0.0 {
                1.0
            } else {
                (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
            };
            let window =
                0.5 - 0.5 * (std::f64::consts::TAU * (i as f64 + 0.5) / length as f64).cos();
            sinc * window
        };
        let phases = (0..factor)
            .map(|p| {
                let mut taps: [f64; TAPS] = std::array::from_fn(|k| tap(k * factor + p));
                let sum: f64 = taps.iter().sum();
                taps.iter_mut().for_each(|t| *t /= sum);
                taps
            })
            .collect();
        Upsampler {
            factor,
            phases,
            history: vec![[0.0; TAPS]; channels],
        }
    }

    fn peak(&mut self, channel: usize, x: f64) -> f64 {
        if self.factor == 1 {
            return x.abs();
        }
        let history = &mut self.history[channel];
        history.copy_within(..TAPS - 1, 1);
        history[0] = x;
        let at = |taps: &[f64; TAPS]| taps.iter().zip(&*history).map(|(t, h)| t * h).sum::<f64>();
        self.phases
            .iter()
            .map(|p| at(p).abs())
            .fold(x.abs(), f64::max)
    }
}

fn lufs(energy: f64) -> f64 {
    -0.691 + 10.0 * energy.log10()
}

/// Integrated loudness of blocks given as (loudness, how many, sum of their energies), with the
/// absolute and the relative gate.
fn gated(groups: &[(f64, f64, f64)]) -> Option<f64> {
    let mean = |gate: f64| {
        let over = groups.iter().filter(|g| g.0 > gate);
        let (n, sum) = over.fold((0.0, 0.0), |(n, s), g| (n + g.1, s + g.2));
        (n > 0.0).then(|| lufs(sum / n))
    };
    let relative = mean(ABSOLUTE_GATE)? - 10.0;
    mean(relative.max(ABSOLUTE_GATE))
}

/// Blocks by whole dB over the absolute gate: (dB, how many, sum of their energies).
type Histogram = Vec<(u8, u32, f32)>;

fn from_histogram(histogram: &Histogram) -> Vec<(f64, f64, f64)> {
    let group = |&(_, n, sum): &(u8, u32, f32)| (lufs(sum as f64 / n as f64), n as f64, sum as f64);
    histogram.iter().map(group).collect()
}

/// Measures loudness and true peak as EBU R128 says: 400 ms blocks, every 100 ms.
pub struct Meter {
    channels: usize,
    weights: Vec<f64>,
    filters: Vec<[Biquad; 2]>,
    segment: usize,
    filled: usize,
    sum: f64,
    recent: VecDeque<f64>,
    blocks: Vec<f64>,
    upsampler: Upsampler,
    peak: f64,
}

impl Meter {
    pub fn new(rate: u32, channels: u16) -> Meter {
        let channels = channels.max(1) as usize;
        // In 5.1 the bass channel does not count and the surround ones count more.
        let weights = (0..channels)
            .map(|c| match (channels, c) {
                (6, 3) => 0.0,
                (6, 4 | 5) => 1.41,
                _ => 1.0,
            })
            .collect();
        Meter {
            channels,
            weights,
            filters: vec![k_weighting(rate); channels],
            segment: (rate as usize / 10).max(1),
            filled: 0,
            sum: 0.0,
            recent: VecDeque::new(),
            blocks: Vec::new(),
            upsampler: Upsampler::new(rate, channels),
            peak: 0.0,
        }
    }

    /// Interleaved samples, full scale at 2^31.
    pub fn add(&mut self, samples: &[i32]) {
        for frame in samples.chunks_exact(self.channels) {
            for (c, &s) in frame.iter().enumerate() {
                let x = s as f64 / 2_147_483_648.0;
                self.peak = self.peak.max(self.upsampler.peak(c, x));
                let [shelf, high_pass] = &mut self.filters[c];
                let y = high_pass.run(shelf.run(x));
                self.sum += self.weights[c] * y * y;
            }
            self.filled += 1;
            if self.filled == self.segment {
                self.recent.push_back(self.sum / self.segment as f64);
                (self.filled, self.sum) = (0, 0.0);
                if self.recent.len() == 4 {
                    self.blocks.push(self.recent.iter().sum::<f64>() / 4.0);
                    self.recent.pop_front();
                }
            }
        }
    }

    /// Integrated loudness in LUFS, `None` for silence.
    pub fn loudness(&self) -> Option<f64> {
        let groups: Vec<_> = self.blocks.iter().map(|&z| (lufs(z), 1.0, z)).collect();
        gated(&groups)
    }

    fn histogram(&self) -> Histogram {
        let mut bins: HashMap<u8, (u32, f64)> = HashMap::new();
        for &z in &self.blocks {
            let level = lufs(z);
            if level > ABSOLUTE_GATE {
                let bin = bins
                    .entry((level - ABSOLUTE_GATE).min(255.0) as u8)
                    .or_default();
                *bin = (bin.0 + 1, bin.1 + z);
            }
        }
        let mut list: Histogram = bins
            .into_iter()
            .map(|(b, (n, s))| (b, n, s as f32))
            .collect();
        list.sort_by_key(|b| b.0);
        list
    }
}

/// What is known of one file.
#[derive(Clone, Serialize, Deserialize)]
pub struct Loudness {
    id: TrackId,
    modified: u64,
    size: u64,
    #[serde(default)]
    tags: Tagged,
    /// Measured, when the tags have no track gain. Both `None` when the file could not be measured.
    #[serde(default)]
    lufs: Option<f64>,
    #[serde(default)]
    peak: Option<f64>,
    /// So that the albums can be measured as a whole.
    #[serde(default)]
    blocks: Histogram,
}

impl Loudness {
    fn track(&self) -> Option<Gain> {
        match (self.tags.track, self.lufs) {
            (Some(db), _) => Some(Gain {
                db,
                peak: self.tags.track_peak,
            }),
            (None, Some(lufs)) => Some(Gain {
                db: TARGET - lufs,
                peak: self.peak,
            }),
            _ => None,
        }
    }
}

/// The album's gain from its tags, else from all its tracks' blocks together, else from their
/// loudness weighted by length. `None` while one of them is not known.
fn album_gain(members: &[(&Loudness, f64)]) -> Option<Gain> {
    let peaks: Option<Vec<f64>> = members.iter().map(|(l, _)| l.track()?.peak).collect();
    let peak = peaks.map(|p| p.into_iter().fold(0.0, f64::max));
    if let Some(tagged) = members.iter().find(|(l, _)| l.tags.album.is_some()) {
        let tags = tagged.0.tags;
        return tags.album.map(|db| Gain {
            db,
            peak: tags.album_peak.or(peak),
        });
    }
    let measured = members
        .iter()
        .all(|(l, _)| l.tags.track.is_none() && !l.blocks.is_empty());
    let lufs = if measured {
        let all: Vec<_> = members
            .iter()
            .flat_map(|(l, _)| from_histogram(&l.blocks))
            .collect();
        gated(&all)?
    } else {
        let mut sum = (0.0, 0.0);
        for (l, seconds) in members {
            let lufs = TARGET - l.track()?.db;
            sum = (sum.0 + seconds * 10f64.powf(lufs / 10.0), sum.1 + seconds);
        }
        10.0 * (sum.0 / sum.1.max(1e-9)).log10()
    };
    Some(Gain {
        db: TARGET - lufs,
        peak,
    })
}

impl Entry for Loudness {
    fn id(&self) -> &TrackId {
        &self.id
    }

    fn set_id(&mut self, id: TrackId) {
        self.id = id;
    }

    fn stamp(&self) -> (u64, u64) {
        (self.modified, self.size)
    }
}

/// What the file's tags say. `None` for a streamed track: it would have to be fetched whole, so it
/// stays at 0 dB.
pub fn read_tags(track: &Track) -> Option<Tagged> {
    // The tags of a file with a whole album say nothing of each track: they are measured.
    if track.id.file().is_some() && track.id.part().is_some() {
        return Some(Tagged::default());
    }
    let path = track.id.path()?;
    let read = catch_unwind(AssertUnwindSafe(|| Tagged::from_file(path)));
    Some(read.unwrap_or_default())
}

/// What is known of a file: its tags, and what `meter` measured when they have no track gain.
pub fn found(track: &Track, tags: Tagged, meter: Option<&Meter>) -> Loudness {
    let lufs = meter.and_then(Meter::loudness);
    Loudness {
        id: track.id.clone(),
        modified: track.modified,
        size: track.size,
        tags,
        lufs,
        peak: meter.filter(|_| lufs.is_some()).map(|m| m.peak),
        blocks: meter.map(Meter::histogram).unwrap_or_default(),
    }
}

/// What was saved before and can still be used. True when the file must be left alone.
pub fn read_saved(dir: &Path) -> (Vec<Loudness>, bool) {
    let (saved, keep): (Saved, bool) = crate::store::load_at(dir, crate::store::LOUDNESS_FILE);
    match saved.version {
        VERSION => (saved.tracks, keep),
        _ => (Vec::new(), keep),
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    version: u32,
    tracks: Vec<Loudness>,
}

pub struct Levels {
    kept: Kept<Loudness>,
}

impl Levels {
    /// Nothing is read or measured until leveling is wanted.
    pub fn new(analysis: (Arc<Work>, Receiver<News<Loudness>>)) -> Levels {
        Levels {
            kept: Kept::new(LOUDNESS, analysis, |_| true, 50),
        }
    }

    /// Goes up whenever the gains may have changed.
    pub fn version(&self) -> u64 {
        self.kept.version
    }

    /// Measures what is new or has changed in the library, and forgets what is gone.
    pub fn follow(&mut self, lib: &Arc<Library>) {
        self.kept.follow(lib);
    }

    pub fn missing(&self) -> usize {
        self.kept.missing()
    }

    /// Collects what was measured. True when it is time to save.
    pub fn update(&mut self) -> bool {
        self.kept.update()
    }

    pub fn save(&self) -> Option<Saved> {
        self.kept.save().map(|tracks| Saved {
            version: VERSION,
            tracks,
        })
    }

    pub fn saved(&mut self) {
        self.kept.saved();
    }

    /// Follows files that were moved, so they are not measured again. Call before `follow`.
    pub fn relink(&mut self, moved: &HashMap<TrackId, TrackId>) {
        self.kept.relink(moved);
    }

    /// The gains of every track that has one.
    pub fn table(&self, lib: &Library) -> HashMap<TrackId, Gains> {
        let known = &self.kept.known;
        let mut table = HashMap::new();
        for album in &lib.albums {
            let members: Option<Vec<(&Loudness, f64)>> = (album.tracks.iter())
                .map(|t| Some((known.get(&t.id)?, t.seconds)))
                .collect();
            let album_gain = members.and_then(|m| album_gain(&m));
            for t in &album.tracks {
                let track = known.get(&t.id).and_then(Loudness::track);
                if track.is_some() || album_gain.is_some() {
                    let gains = Gains {
                        track,
                        album: album_gain,
                    };
                    table.insert(t.id.clone(), gains);
                }
            }
        }
        table
    }

    /// The gains of one track, its album's from that album alone.
    pub fn gains(&self, lib: &Library, track: &Track) -> Gains {
        let album = lib.album_of(&track.id).map(|i| &lib.albums[i]);
        let members: Option<Vec<(&Loudness, f64)>> = album.and_then(|a| {
            (a.tracks.iter())
                .map(|t| Some((self.kept.known.get(&t.id)?, t.seconds)))
                .collect()
        });
        Gains {
            track: self.kept.known.get(&track.id).and_then(Loudness::track),
            album: members.and_then(|m| album_gain(&m)),
        }
    }
}

/// "ReplayGain -4,2 dB", as the listener reads it.
pub fn describe(db: f64) -> String {
    format!("ReplayGain {db:+.1} dB").replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{LocalFiles, Sources};
    use std::f64::consts::TAU;

    /// Like a 24-bit file: `f(seconds, channel)` rounded to 24 bits.
    fn tone(rate: u32, channels: u16, seconds: f64, f: impl Fn(f64, usize) -> f64) -> Vec<i32> {
        let frames = (rate as f64 * seconds) as usize;
        let f = &f;
        let sample = |i: usize| {
            let t = i as f64 / rate as f64;
            (0..channels as usize).map(move |c| ((f(t, c) * 8_388_607.0).round() as i32) << 8)
        };
        (0..frames).flat_map(sample).collect()
    }

    fn loudness(rate: u32, channels: u16, samples: &[i32]) -> Meter {
        let mut meter = Meter::new(rate, channels);
        for part in samples.chunks(4410 * channels as usize) {
            meter.add(part);
        }
        meter
    }

    /// The numbers are what `ffmpeg -af ebur128=peak=true` says of the same samples as WAV.
    #[test]
    fn loudness_matches_the_reference_measure() {
        let a = tone(48_000, 2, 10.0, |t, _| 0.1 * (TAU * 997.0 * t).sin());
        let b = tone(44_100, 2, 8.0, |t, c| match c {
            0 => 0.5 * (TAU * 60.0 * t).sin(),
            _ => 0.25 * (TAU * 5000.0 * t).sin(),
        });
        // Quiet in the middle, which the gates leave out.
        let c = tone(96_000, 1, 12.0, |t, _| {
            let level = if t < 4.0 {
                0.5
            } else if t < 8.0 {
                0.005
            } else {
                0.2
            };
            level * (TAU * 1000.0 * t).sin()
        });
        for (rate, channels, samples, wanted) in [
            (48_000, 2, a, -20.0),
            (44_100, 2, b, -9.1),
            (96_000, 1, c, -11.6),
        ] {
            let got = loudness(rate, channels, &samples).loudness().unwrap();
            assert!(
                (got - wanted).abs() <= 0.2,
                "{rate}: {got} against {wanted}"
            );
        }
        let silent = loudness(44_100, 2, &vec![0; 88_200]);
        assert_eq!(silent.loudness(), None);
    }

    #[test]
    fn the_true_peak_is_found_between_samples() {
        // A quarter of the rate, sampled away from its tops: every sample is at 0.707 of the peak.
        let samples = tone(44_100, 1, 1.0, |t, _| {
            0.9 * (TAU * 11_025.0 * t + std::f64::consts::FRAC_PI_4).sin()
        });
        let sample_peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap() as f64;
        assert!(sample_peak / 2_147_483_648.0 < 0.65);
        let peak = loudness(44_100, 1, &samples).peak;
        assert!((20.0 * (peak / 0.9).log10()).abs() < 0.3, "{peak}");
    }

    #[test]
    fn tags_are_read_and_r128_counts_from_its_own_reference() {
        let tags = |pairs: &[(ItemKey, &str)]| {
            let map: HashMap<ItemKey, String> =
                pairs.iter().map(|(k, v)| (*k, v.to_string())).collect();
            Tagged::read(|key| map.get(&key).cloned())
        };
        let rg = tags(&[
            (ItemKey::ReplayGainTrackGain, "-6.48 dB"),
            (ItemKey::ReplayGainTrackPeak, "0.988525"),
            (ItemKey::ReplayGainAlbumGain, "+1,25 dB"),
            (ItemKey::ReplayGainAlbumPeak, " 1.000000 "),
        ]);
        assert_eq!(rg.track, Some(-6.48));
        assert_eq!(rg.track_peak, Some(0.988525));
        assert_eq!(rg.album, Some(1.25));
        assert_eq!(rg.album_peak, Some(1.0));
        // -1792/256 = -7 dB from -23 LUFS is -2 dB from -18.
        let opus = tags(&[
            (ItemKey::R128TrackGain, "-1792"),
            (ItemKey::R128AlbumGain, "256"),
        ]);
        assert_eq!(opus.track, Some(-2.0));
        assert_eq!(opus.album, Some(6.0));
        assert_eq!(opus.track_peak, None);
        // ReplayGain wins when a file has both, and nonsense is no gain.
        let both = tags(&[
            (ItemKey::ReplayGainTrackGain, "-3 dB"),
            (ItemKey::R128TrackGain, "-1792"),
            (ItemKey::ReplayGainAlbumGain, "loud"),
        ]);
        assert_eq!((both.track, both.album), (Some(-3.0), None));
    }

    #[test]
    fn tags_come_from_a_real_file() {
        use crate::decode::tests::{temp, write_wav};
        use lofty::tag::{Tag, TagType};
        let path = temp("tagged.wav");
        write_wav(&path, &[0; 2000], 44_100, 2, 16);
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::ReplayGainTrackGain, "-4.20 dB".into());
        tag.insert_text(ItemKey::ReplayGainTrackPeak, "0.5".into());
        tag.save_to_path(&path, Default::default()).unwrap();
        let tags = Tagged::from_file(&path);
        assert_eq!((tags.track, tags.track_peak), (Some(-4.2), Some(0.5)));
    }

    #[test]
    fn the_peak_lowers_the_gain_and_nothing_else_does() {
        let loud = Gain {
            db: 6.0,
            peak: Some(0.5),
        };
        // 0.5 is -6 dBTP: +5 dB brings it to -1.
        assert!((loud.safe_db() - (-1.0 + 6.0206)).abs() < 1e-3);
        let quiet = Gain {
            db: -4.0,
            peak: Some(1.0),
        };
        assert_eq!(quiet.safe_db(), -4.0);
        let unknown = Gain {
            db: 3.0,
            peak: None,
        };
        assert_eq!(unknown.safe_db(), 3.0);
    }

    fn known(name: &str, tags: Tagged, meter: Option<&Meter>) -> Loudness {
        Loudness {
            id: TrackId::new(name),
            modified: 0,
            size: 0,
            tags,
            lufs: meter.and_then(Meter::loudness),
            peak: meter.map(|m| m.peak),
            blocks: meter.map(Meter::histogram).unwrap_or_default(),
        }
    }

    #[test]
    fn an_album_is_measured_as_one() {
        let loud = |t: f64, _| 0.5 * (TAU * 440.0 * t).sin();
        let soft = |t: f64, _| 0.05 * (TAU * 440.0 * t).sin();
        let (a, b) = (tone(44_100, 1, 6.0, loud), tone(44_100, 1, 3.0, soft));
        let (a, b) = (loudness(44_100, 1, &a), loudness(44_100, 1, &b));
        let (la, lb) = (
            known("a", Tagged::default(), Some(&a)),
            known("b", Tagged::default(), Some(&b)),
        );
        let album = album_gain(&[(&la, 6.0), (&lb, 3.0)]).unwrap();
        // Both tracks' blocks together, as if they were one file.
        let both: Vec<_> = (a.blocks.iter().chain(&b.blocks))
            .map(|&z| (lufs(z), 1.0, z))
            .collect();
        let wanted = TARGET - gated(&both).unwrap();
        assert!((album.db - wanted).abs() < 0.05, "{} {wanted}", album.db);
        assert_eq!(album.peak, Some(a.peak.max(b.peak)));
        // The soft track gets more than the album, the loud one less.
        assert!(lb.track().unwrap().db > album.db && la.track().unwrap().db < album.db);

        // Tags of the album win; with only track tags, their loudness is weighed by length.
        let tagged = |track, album| Tagged {
            track: Some(track),
            album,
            ..Default::default()
        };
        let (x, y) = (
            known("x", tagged(-6.0, None), None),
            known("y", tagged(-6.0, None), None),
        );
        assert!((album_gain(&[(&x, 100.0), (&y, 50.0)]).unwrap().db + 6.0).abs() < 1e-9);
        let z = known("z", tagged(-6.0, Some(-7.5)), None);
        assert_eq!(album_gain(&[(&x, 1.0), (&z, 1.0)]).unwrap().db, -7.5);
        let nothing = known("n", Tagged::default(), None);
        assert_eq!(album_gain(&[(&x, 1.0), (&nothing, 1.0)]), None);
    }

    fn track(album: &str, number: u32) -> Track {
        Track {
            id: TrackId::new(format!("C:/m/{album}{number}.flac")),
            album: album.into(),
            album_artist: "Ana".into(),
            number,
            ..Default::default()
        }
    }

    #[test]
    fn each_mode_picks_its_gain() {
        let gains = Gains {
            track: Some(Gain {
                db: -3.0,
                peak: None,
            }),
            album: Some(Gain {
                db: -5.0,
                peak: None,
            }),
        };
        let g = Some(&gains);
        assert_eq!(choose(Leveling::Off, g, true), 0.0);
        assert_eq!(choose(Leveling::Track, g, true), -3.0);
        assert_eq!(choose(Leveling::Album, g, false), -5.0);
        assert_eq!(choose(Leveling::Auto, g, true), -5.0);
        assert_eq!(choose(Leveling::Auto, g, false), -3.0);
        // Not measured yet: no change at all.
        assert_eq!(choose(Leveling::Track, None, false), 0.0);
        let only_track = Gains {
            album: None,
            ..gains
        };
        assert_eq!(choose(Leveling::Album, Some(&only_track), true), 0.0);

        let (a1, a2, a3, b1) = (track("A", 1), track("A", 2), track("A", 3), track("B", 1));
        assert!(album_in_order(&[&a1, &a2, &a3], 0));
        assert!(album_in_order(&[&a1, &a2, &b1], 1));
        assert!(!album_in_order(&[&a3, &b1, &a1], 1));
        assert!(!album_in_order(&[&a3, &a1], 0), "backwards is not in order");
        assert!(!album_in_order(&[&b1], 0));
    }

    #[test]
    fn files_are_measured_in_the_background_and_kept() {
        use crate::decode::tests::{temp, write_wav};
        let path = temp("measured.wav");
        let samples = tone(44_100, 2, 3.0, |t, _| 0.25 * (TAU * 1000.0 * t).sin());
        write_wav(&path, &samples, 44_100, 2, 24);
        let song = Track {
            id: TrackId::local(&path),
            album: "A".into(),
            seconds: 3.0,
            ..Default::default()
        };
        let lib = Arc::new(Library::new(vec![song.clone()]));
        let levels = || {
            let sources = Sources::new(vec![Box::new(LocalFiles)]);
            Levels::new(crate::analysis::tests::one(sources, |c| c.loudness))
        };
        // Nothing was saved: the thread reads that first, then measures.
        let mut first = levels();
        first.follow(&lib);
        let start = std::time::Instant::now();
        while first.missing() > 0 {
            assert!(start.elapsed().as_secs() < 20, "the measure did not end");
            first.update();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let gains = first.table(&lib)[&song.id];
        let track = gains.track.unwrap();
        // A sine at -12 dBFS is about -12 LUFS: about -6 dB to reach -18.
        assert!((track.db + 6.0).abs() < 0.5, "{track:?}");
        assert!((track.db - gains.album.unwrap().db).abs() < 0.1);

        let dir = temp("kept loudness");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(crate::store::LOUDNESS_FILE);
        std::fs::write(&file, serde_json::to_vec(&first.save().unwrap()).unwrap()).unwrap();
        let mut again = levels();
        again.kept.take(read_saved(&dir).0);
        again.follow(&lib);
        assert_eq!(again.missing(), 0, "it was measured again");
        std::fs::write(&file, r#"{"version":0,"tracks":[]}"#).unwrap();
        let mut stale = levels();
        stale.kept.take(read_saved(&dir).0);
        stale.follow(&lib);
        assert_eq!(stale.missing(), 1);
    }

    #[test]
    fn the_gain_reads_as_the_listener_writes() {
        assert_eq!(describe(-4.2), "ReplayGain -4,2 dB");
        assert_eq!(describe(1.0), "ReplayGain +1,0 dB");
    }
}
