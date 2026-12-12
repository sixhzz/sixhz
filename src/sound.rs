//! Which tracks sound alike. A part of each track is measured once, in the background, and kept as
//! a short list of numbers: timbre, energy, bass and rhythm. Who works with whom counts too.

use crate::analysis::{Entry, Kept, News, Pace, SOUND, Work};
use crate::decode::{self, PcmFormat, Source};
use crate::library::{Library, Track, fold};
use crate::source::{Sources, TrackId};
use rustfft::{FftPlanner, num_complex::Complex};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

/// Goes up when the numbers change meaning, so old ones are measured again.
const VERSION: u32 = 1;

const RATE: f64 = 22_050.0;
const WINDOW: usize = 1024;
const HOP: usize = 512;
const BANDS: usize = 32;
const TIMBRE: usize = 12;
const RHYTHM: usize = 16;
/// Average timbre, how much it varies, energy and tone, rhythm: how many numbers and their weight.
const GROUPS: [(usize, f32); 4] = [(TIMBRE, 1.0), (TIMBRE, 0.5), (5, 1.0), (RHYTHM, 0.6)];

/// What was measured in one file.
#[derive(Clone, Serialize, Deserialize)]
pub struct Sound {
    id: TrackId,
    modified: u64,
    size: u64,
    /// Empty when the file could not be measured.
    features: Vec<f32>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    version: u32,
    sounds: Vec<Sound>,
    /// Before this was written, a drive that was away left empty numbers too. Those are tried again.
    rechecked: bool,
}

impl Entry for Sound {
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

/// What was saved before and can still be used. True when the file must be left alone.
pub fn read_saved(dir: &Path) -> (Vec<Sound>, bool) {
    let (saved, keep): (Saved, bool) = crate::store::load_at(dir, crate::store::SOUNDS_FILE);
    let numbers: usize = GROUPS.iter().map(|g| g.0).sum();
    let rechecked = saved.rechecked;
    let usable = |s: &Sound| (s.features.is_empty() && rechecked) || s.features.len() == numbers;
    let sounds = match saved.version {
        VERSION => saved.sounds.into_iter().filter(usable).collect(),
        _ => Vec::new(),
    };
    (sounds, keep)
}

/// Where the parts that are measured start, as a share of the track: 30 seconds in all, from two
/// places in a long track.
fn starts(track: &Track) -> &'static [f64] {
    if track.seconds > 50.0 {
        &[0.3, 0.65]
    } else {
        &[0.0]
    }
}

/// One part of a track, averaged down to about 22 kHz in mono.
struct Part {
    mono: Vec<f32>,
    sum: f32,
    summed: usize,
    rate: f64,
}

impl Part {
    fn new() -> Part {
        Part {
            mono: Vec::new(),
            sum: 0.0,
            summed: 0,
            rate: RATE,
        }
    }

    fn full(&self, parts: usize) -> bool {
        (self.mono.len() as f64) >= self.rate * 30.0 / parts as f64
    }

    fn add(&mut self, format: PcmFormat, block: &[i32]) {
        // Averaging neighbours brings every file near the same rate.
        let step = (format.rate as f64 / RATE).round().max(1.0) as usize;
        self.rate = format.rate as f64 / step as f64;
        let channels = format.channels.max(1) as usize;
        for frame in block.chunks_exact(channels) {
            self.sum += frame.iter().map(|&s| s as f32).sum::<f32>();
            self.summed += 1;
            if self.summed == step {
                (self.mono).push(self.sum / (step * channels) as f32 / 2_147_483_648.0);
                (self.sum, self.summed) = (0.0, 0);
            }
        }
    }
}

/// Turns the parts into numbers, going to each of them. `Ok(None)` when the file cannot be
/// measured; an error when it could not be reached now, but may be later.
fn measure(sources: &Sources, track: &Track, pace: &mut Pace) -> anyhow::Result<Option<Vec<f32>>> {
    let starts = starts(track);
    let mut parts = Vec::new();
    for at in starts {
        let media = sources.open(&track.id)?;
        let mut source = match Source::open(media, at * track.seconds) {
            Ok(source) => source,
            Err(e) if decode::is_unreachable(&e) => return Err(e),
            Err(_) => return Ok(None),
        };
        let (mut part, mut block) = (Part::new(), Vec::new());
        while !part.full(starts.len()) {
            match source.next(&mut block) {
                Ok(Some(format)) => part.add(format, &block),
                Err(e) if decode::is_unreachable(&e) => return Err(e),
                _ => break,
            }
            pace.packet();
        }
        parts.push((part.mono, part.rate));
    }
    Ok(describe(&parts))
}

/// Takes the same parts from a file that is decoded whole, from its start, for other measures.
pub struct Listener {
    starts: Vec<f64>,
    parts: Vec<Part>,
}

impl Listener {
    pub fn new(track: &Track) -> Listener {
        let starts: Vec<f64> = starts(track).iter().map(|at| at * track.seconds).collect();
        let parts = starts.iter().map(|_| Part::new()).collect();
        Listener { starts, parts }
    }

    /// A block of the file that starts `at` frames from its beginning.
    pub fn add(&mut self, format: PcmFormat, block: &[i32], at: u64) {
        let (n, channels) = (self.parts.len(), format.channels.max(1) as u64);
        let end = at + block.len() as u64 / channels;
        for (part, start) in self.parts.iter_mut().zip(&self.starts) {
            let first = (start * format.rate as f64) as u64;
            if !part.full(n) && end > first {
                let skip = (first.saturating_sub(at) * channels) as usize;
                part.add(format, &block[skip..]);
            }
        }
    }

    pub fn finish(self) -> Option<Vec<f32>> {
        let parts: Vec<(Vec<f32>, f64)> =
            self.parts.into_iter().map(|p| (p.mono, p.rate)).collect();
        describe(&parts)
    }
}

/// What was found in a file: no numbers when it could not be measured.
pub fn found(track: &Track, features: Option<Vec<f32>>) -> Sound {
    Sound {
        id: track.id.clone(),
        modified: track.modified,
        size: track.size,
        features: features.unwrap_or_default(),
    }
}

/// Measures only the parts: `None` for a file to try again another time.
pub fn examine(sources: &Sources, track: &Track, pace: &mut Pace) -> Option<Sound> {
    let measured = catch_unwind(AssertUnwindSafe(|| measure(sources, track, pace)));
    let features = match measured {
        Ok(Err(_)) => return None,
        Ok(Ok(features)) => features,
        // A codec that panics on this file will do it again.
        Err(_) => None,
    };
    Some(found(track, features))
}

fn describe(parts: &[(Vec<f32>, f64)]) -> Option<Vec<f32>> {
    let fft = FftPlanner::new().plan_fft_forward(WINDOW);
    let shape: Vec<f32> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
        .collect();
    let mut timbres: Vec<[f32; TIMBRE]> = Vec::new();
    let (mut loud, mut bright, mut low, mut change) = (vec![], vec![], vec![], vec![]);
    let mut rhythm = [0.0f32; RHYTHM];
    for (samples, rate) in parts {
        let bin = *rate as f32 / WINDOW as f32;
        // Bands get wider as they get higher, the way hearing works.
        let mel = |hz: f32| 2595.0 * (1.0 + hz / 700.0).log10();
        let hz = |mel: f32| 700.0 * (10f32.powf(mel / 2595.0) - 1.0);
        let (from, to) = (mel(40.0), mel(10_000.0));
        let edges: Vec<usize> = (0..=BANDS)
            .map(|i| (hz(from + (to - from) * i as f32 / BANDS as f32) / bin).round() as usize)
            .collect();
        let mut before: Option<[f32; BANDS]> = None;
        let mut onsets = Vec::new();
        let mut buffer = vec![Complex::default(); WINDOW];
        for frame in samples.windows(WINDOW).step_by(HOP) {
            for ((b, s), w) in buffer.iter_mut().zip(frame).zip(&shape) {
                *b = Complex::new(s * w, 0.0);
            }
            fft.process(&mut buffer);
            let power: Vec<f32> = buffer[..WINDOW / 2].iter().map(|c| c.norm_sqr()).collect();
            let total: f32 = power.iter().sum();
            if total < 1e-4 {
                // Silence says nothing about the sound, but it is part of the rhythm.
                onsets.push(0.0);
                continue;
            }
            let mut bands = [0.0f32; BANDS];
            for (i, b) in bands.iter_mut().enumerate() {
                let first = edges[i].min(power.len() - 1);
                let last = edges[i + 1].clamp(first + 1, power.len());
                let mean = power[first..last].iter().sum::<f32>() / (last - first) as f32;
                *b = (mean + 1e-6).ln();
            }
            timbres.push(std::array::from_fn(|k| {
                let turn = std::f32::consts::PI * (k + 1) as f32 / BANDS as f32;
                let wave = |(i, b): (usize, &f32)| b * (turn * (i as f32 + 0.5)).cos();
                bands.iter().enumerate().map(wave).sum::<f32>() / BANDS as f32
            }));
            loud.push(total.ln());
            let center = (power.iter().enumerate())
                .map(|(i, p)| i as f32 * bin * p.sqrt())
                .sum::<f32>()
                / power.iter().map(|p| p.sqrt()).sum::<f32>();
            bright.push(center.max(1.0).ln());
            let bass: f32 = power[..((150.0 / bin) as usize).max(1)].iter().sum();
            low.push(bass / total);
            let onset = before.map_or(0.0, |old| {
                let rise = |(new, old): (&f32, &f32)| (new - old).max(0.0);
                bands.iter().zip(&old).map(rise).sum::<f32>() / BANDS as f32
            });
            change.push(onset);
            onsets.push(onset);
            before = Some(bands);
        }
        // How much the beat repeats after each time, from a quarter of a second to one second.
        let mean = average(&onsets);
        onsets.iter_mut().for_each(|o| *o -= mean);
        let own: f32 = onsets.iter().map(|o| o * o).sum();
        if own > 0.0 {
            for (i, r) in rhythm.iter_mut().enumerate() {
                let seconds = 0.25 * 4f64.powf(i as f64 / (RHYTHM - 1) as f64);
                let lag = seconds * rate / HOP as f64;
                let repeats = |lag: usize| {
                    let later = onsets.iter().skip(lag);
                    onsets.iter().zip(later).map(|(a, b)| a * b).sum::<f32>() / own
                };
                let part = lag.fract() as f32;
                let (a, b) = (repeats(lag as usize), repeats(lag as usize + 1));
                *r += (a * (1.0 - part) + b * part) / parts.len() as f32;
            }
        }
    }
    if timbres.len() < 40 {
        return None;
    }
    let column = |k: usize| timbres.iter().map(|t| t[k]).collect::<Vec<f32>>();
    let mut all: Vec<f32> = (0..TIMBRE).map(|k| average(&column(k))).collect();
    all.extend((0..TIMBRE).map(|k| spread(&column(k))));
    all.extend([
        average(&loud),
        spread(&loud),
        average(&bright),
        average(&low),
        average(&change),
    ]);
    all.extend(rhythm);
    all.iter().all(|v| v.is_finite()).then(|| {
        // Enough digits, in a shorter file.
        let short = |v: f32| (v * 10_000.0).round() / 10_000.0;
        all.into_iter().map(short).collect()
    })
}

fn average(v: &[f32]) -> f32 {
    v.iter().sum::<f32>() / v.len().max(1) as f32
}

fn spread(v: &[f32]) -> f32 {
    let mean = average(v);
    average(&v.iter().map(|x| (x - mean).powi(2)).collect::<Vec<_>>()).sqrt()
}

/// Smaller is more alike. Both must be in the same scale.
fn distance(a: &[f32], b: &[f32]) -> f32 {
    let (mut sum, mut at) = (0.0, 0);
    for (size, weight) in GROUPS {
        let pairs = a[at..at + size].iter().zip(&b[at..at + size]);
        sum += weight * pairs.map(|(x, y)| (x - y).powi(2)).sum::<f32>() / size as f32;
        at += size;
    }
    sum
}

/// Puts every number in units of how much it varies in this library, with extremes cut.
fn same_scale(all: &mut HashMap<&TrackId, Vec<f32>>) {
    for k in 0..GROUPS.iter().map(|g| g.0).sum() {
        let column: Vec<f32> = all.values().map(|f| f[k]).collect();
        let (mean, spread) = (average(&column), spread(&column).max(1e-6));
        for f in all.values_mut() {
            f[k] = ((f[k] - mean) / spread).clamp(-3.0, 3.0);
        }
    }
}

/// Everyone named on a track: singers, guests and producers.
fn people(lib: &Library, track: &Track) -> HashSet<String> {
    (lib.people_of(&track.artist).iter())
        .chain(&lib.people_of(&track.album_artist))
        .map(|name| fold(name))
        .filter(|name| !name.is_empty())
        .collect()
}

/// The album's first artist, as [`people`] names them.
fn main_artist(lib: &Library, track: &Track) -> String {
    let first = lib.people_of(&track.album_artist).into_iter().next();
    fold(first.as_deref().unwrap_or(&track.album_artist))
}

/// The same for one song on different albums.
pub fn song(track: &Track) -> (String, String) {
    (fold(&track.title), fold(&track.album_artist))
}

pub struct Sounds {
    kept: Kept<Sound>,
}

impl Sounds {
    pub fn new(analysis: (Arc<Work>, Receiver<News<Sound>>)) -> Sounds {
        Sounds {
            kept: Kept::new(SOUND, analysis, |_| true, 100),
        }
    }

    /// Measures what is new or has changed in the library, and forgets what is gone.
    pub fn follow(&mut self, lib: &Arc<Library>) {
        self.kept.follow(lib);
    }

    /// This one is wanted now.
    pub fn hurry(&self, id: &TrackId) {
        self.kept.hurry(id);
    }

    /// How many tracks are still to be measured.
    pub fn missing(&self) -> usize {
        self.kept.missing()
    }

    pub fn is_missing(&self, id: &TrackId) -> bool {
        self.kept.is_missing(id)
    }

    /// Goes up with every track that is measured.
    pub fn measured(&self) -> u64 {
        self.kept.measured
    }

    /// Collects what was measured. True when it is time to save.
    pub fn update(&mut self) -> bool {
        self.kept.update()
    }

    /// Everything to save, or nothing when it is saved already.
    pub fn save(&self) -> Option<Saved> {
        self.kept.save().map(|sounds| Saved {
            version: VERSION,
            sounds,
            rechecked: true,
        })
    }

    /// What [`Sounds::save`] gave is on disk.
    pub fn saved(&mut self) {
        self.kept.saved();
    }

    /// Follows files that were moved, so they are not measured again. Call before `follow`.
    pub fn relink(&mut self, moved: &HashMap<TrackId, TrackId>) {
        self.kept.relink(moved);
    }

    /// The `most` tracks that sound like `base`, closest first. An artist comes three times at most
    /// and not in a row. With a `luck` other than zero, tracks that are about as close change places.
    pub fn similar(
        &self,
        lib: &Library,
        base: &Track,
        most: usize,
        mut luck: u64,
    ) -> Vec<Arc<Track>> {
        let mut features: HashMap<&TrackId, Vec<f32>> = (lib.tracks.iter())
            .filter_map(|t| Some((&t.id, self.kept.known.get(&t.id)?.features.clone())))
            .filter(|(_, f)| !f.is_empty())
            .collect();
        same_scale(&mut features);
        // Distances mean little by themselves; the place in line is easy to mix with the rest.
        let mut line: Vec<(&TrackId, f32)> = match features.get(&base.id) {
            Some(own) => (features.iter())
                .map(|(id, f)| (*id, distance(own, f)))
                .collect(),
            None => Vec::new(),
        };
        line.sort_by(|a, b| a.1.total_cmp(&b.1));
        let last = line.len().max(2) as f32 - 1.0;
        let places = line.iter().enumerate();
        let alike: HashMap<&TrackId, f32> = places
            .map(|(i, (id, _))| (*id, 1.0 - i as f32 / last))
            .collect();

        let named: Vec<HashSet<String>> = lib.tracks.iter().map(|t| people(lib, t)).collect();
        let mut uses: HashMap<&str, f32> = HashMap::new();
        for name in named.iter().flatten() {
            *uses.entry(name).or_default() += 1.0;
        }
        // Sharing a producer who is on five tracks says more than sharing one who is on a hundred.
        let rare = |name: &String| {
            let uses = uses.get(name.as_str()).copied().unwrap_or(1.0);
            (1.0 + lib.tracks.len() as f32 / uses).ln()
        };
        let (own, main) = (people(lib, base), main_artist(lib, base));
        let own_weight: f32 = own.iter().map(rare).sum::<f32>().max(1e-6);
        let partners: HashSet<&String> = named
            .iter()
            .filter(|names| names.contains(&main))
            .flatten()
            .collect();
        let mut scored: Vec<(f32, &Arc<Track>)> = (lib.tracks.iter().zip(&named))
            .map(|(t, names)| {
                let artist = main_artist(lib, t);
                let shared = names.intersection(&own).map(rare).sum::<f32>() / own_weight;
                let circle = if shared > 0.0 {
                    0.5 + 0.5 * shared
                } else if artist == main || partners.contains(&artist) {
                    0.4
                } else {
                    0.0
                };
                let years = match (t.year, base.year) {
                    (Some(a), Some(b)) => a.abs_diff(b) as f32,
                    _ => 3.0,
                };
                let sound = alike.get(&t.id).copied().unwrap_or(0.3);
                let time = 1.0 - (years / 6.0).min(1.0);
                luck ^= luck << 13;
                luck ^= luck >> 7;
                luck ^= luck << 17;
                let chance = 0.08 * (luck % 1000) as f32 / 1000.0;
                (0.82 * sound + 0.13 * circle + 0.05 * time + chance, t)
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));

        // The same song from another album is not a recommendation.
        let mut songs = HashSet::from([song(base)]);
        scored.retain(|(_, t)| t.id != base.id && songs.insert(song(t)));
        // Whoever sings on `base` is one voice, also as a guest.
        let voice = |t: &Track| {
            if people(lib, t).contains(&main) {
                main.clone()
            } else {
                main_artist(lib, t)
            }
        };
        let mut uses: HashMap<String, usize> = HashMap::new();
        let (mut left, mut rest): (Vec<_>, Vec<_>) = scored
            .into_iter()
            .map(|(_, t)| (voice(t), t.clone()))
            .partition(|(voice, _)| {
                let used = uses.entry(voice.clone()).or_default();
                *used += 1;
                *used <= 3
            });
        // In a library with few artists, the limit would leave the list short.
        left.truncate(most);
        rest.truncate(most - left.len());
        left.append(&mut rest);
        let mut mix: Vec<(String, Arc<Track>)> = Vec::new();
        while !left.is_empty() {
            let last = &mix[mix.len().saturating_sub(2)..];
            // Nobody twice in a row, as long as someone else is about as close.
            let fresh = |t: &(String, Arc<Track>)| last.iter().all(|l| l.0 != t.0);
            let next = left.iter().take(8).position(fresh).unwrap_or(0);
            mix.push(left.remove(next));
        }
        mix.into_iter().map(|(_, t)| t).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::LocalFiles;

    /// A made-up beat: a low thump every `beat` seconds and bright noise every half of it.
    fn beat(beat: f32, thump: f32, hiss: f32, gain: f32) -> Vec<f32> {
        let mut x = 7u32;
        (0..(12.0 * RATE as f32) as usize)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let noise = x as f32 / u32::MAX as f32 - 0.5;
                let t = i as f32 / RATE as f32;
                let (a, b) = (t % beat, t % (beat / 2.0));
                let low = (std::f32::consts::TAU * 55.0 * a).sin() * (-a * 8.0).exp();
                gain * (thump * low + hiss * noise * (-b * 40.0).exp() + 0.002 * noise)
            })
            .collect()
    }

    #[test]
    fn alike_sounds_are_close() {
        let sound = |s: Vec<f32>| describe(&[(s, RATE)]).unwrap();
        let mut all = vec![
            sound(beat(0.43, 0.8, 0.1, 1.0)),
            sound(beat(0.43, 0.75, 0.12, 0.9)),
            sound(beat(0.66, 0.1, 0.8, 1.0)),
            sound(beat(0.6, 0.15, 0.7, 0.8)),
        ];
        let ids: Vec<TrackId> = (0..4).map(|i| TrackId::new(i.to_string())).collect();
        let mut map: HashMap<&TrackId, Vec<f32>> = ids.iter().zip(all.drain(..)).collect();
        same_scale(&mut map);
        let d = |a: usize, b: usize| distance(&map[&ids[a]], &map[&ids[b]]);
        assert!(d(0, 1) < 0.5 * d(0, 2), "{} {}", d(0, 1), d(0, 2));
        assert!(d(2, 3) < 0.5 * d(1, 3), "{} {}", d(2, 3), d(1, 3));
        assert_eq!(describe(&[(vec![0.0; 100_000], RATE)]), None);
    }

    fn sounds_from(sources: Sources) -> Sounds {
        let mut sounds = Sounds::new(crate::analysis::tests::one(sources, |c| c.sounds));
        sounds.kept.take(Vec::new());
        sounds
    }

    fn sounds() -> Sounds {
        sounds_from(Sources::new(vec![Box::new(LocalFiles)]))
    }

    #[test]
    fn the_sound_decides_and_nobody_fills_the_list() {
        let mut tracks = Vec::new();
        let mut add = |title: &str, artist: &str, main: &str, tone: f32| {
            tracks.push((
                Track {
                    id: TrackId::new(format!("C:/m/{}.flac", tracks.len())),
                    title: title.into(),
                    artist: artist.into(),
                    album_artist: main.into(),
                    album: title.into(),
                    ..Default::default()
                },
                tone,
            ));
        };
        add("Base", "Ana, Produtor", "Ana", 1.0);
        add("Base", "Ana, Produtor", "Ana", 1.0);
        for i in 0..9 {
            add(&format!("Outra {i}"), "Ana", "Ana", 0.9);
        }
        add("Outro som", "Ana", "Ana", -40.0);
        add("Com Ana", "Leo, Ana", "Leo", 0.9);
        for i in 0..5 {
            add(&format!("Perto {i}"), "Bia, Produtor", "Bia", 0.9);
        }
        add("Igual", "Gil", "Gil", 0.95);
        for i in 0..30 {
            add(
                &format!("Longe {i}"),
                &format!("X{i}"),
                &format!("X{i}"),
                -(i as f32),
            );
        }
        let mut sounds = sounds();
        for (t, tone) in &tracks {
            let features = vec![*tone; GROUPS.iter().map(|g| g.0).sum()];
            let (id, modified, size) = (t.id.clone(), 0, 0);
            let sound = Sound {
                id: id.clone(),
                modified,
                size,
                features,
            };
            sounds.kept.known.insert(id, sound);
        }
        // Different albums, so that both copies of the song are listed.
        tracks[1].0.album = "Coletânea".into();
        let lib = Library::new(tracks.iter().map(|t| t.0.clone()).collect());
        let best = sounds.similar(&lib, &tracks[0].0, 10, 0);
        let titles: Vec<&str> = best.iter().map(|t| &*t.title).collect();
        let hers = |t: &&str| t.starts_with("Outra") || *t == "Com Ana";
        let close = |t: &&str| t.starts_with("Perto");
        assert_eq!(titles.len(), 10);
        assert!(!titles.contains(&"Base") && !titles.contains(&"Outro som"));
        assert!(titles[..3].contains(&"Igual"), "{titles:?}");
        // No more than three by one artist, and not in a row.
        assert_eq!(titles.iter().filter(|t| hers(t)).count(), 3, "{titles:?}");
        assert_eq!(titles.iter().filter(|t| close(t)).count(), 3, "{titles:?}");
        for pair in titles[..6].windows(2) {
            assert!(!(hers(&pair[0]) && hers(&pair[1])), "{titles:?}");
            assert!(!(close(&pair[0]) && close(&pair[1])), "{titles:?}");
        }

        // Luck changes the order, but not what is close.
        let lucky = sounds.similar(&lib, &tracks[0].0, 10, 12345);
        assert!(lucky != best);
        assert!(lucky[..9].iter().any(|t| t.title == "Igual"));

        // Without any measure there is still a list, from the people.
        sounds.kept.known.clear();
        let best = sounds.similar(&lib, &tracks[0].0, 10, 0);
        let known = |t: &Arc<Track>| {
            let people = people(&lib, t);
            people.contains("ana") || people.contains("produtor")
        };
        assert_eq!(best.iter().filter(|t| known(t)).count(), 6);
    }

    #[test]
    fn a_moved_file_is_not_measured_again() {
        let (mut sounds, id) = (sounds(), TrackId::new("C:/m/antes.flac"));
        let sound = Sound {
            id: id.clone(),
            modified: 3,
            size: 9,
            features: vec![1.0],
        };
        sounds.kept.known.insert(id.clone(), sound);
        let moved = Track {
            id: TrackId::new("C:/m/depois.flac"),
            modified: 3,
            size: 9,
            ..Default::default()
        };
        sounds.relink(&HashMap::from([(id, moved.id.clone())]));
        sounds.follow(&Arc::new(Library::new(vec![moved.clone()])));
        assert_eq!(sounds.missing(), 0);
        // It stays to be saved until that worked.
        assert!(sounds.save().is_some_and(|s| s.sounds[0].id == moved.id));
        assert!(sounds.save().is_some());
        sounds.saved();
        assert!(sounds.save().is_none());
    }

    fn measure_all(sounds: &mut Sounds, lib: &Arc<Library>) {
        sounds.follow(lib);
        let start = std::time::Instant::now();
        while sounds.missing() > 0 {
            assert!(start.elapsed().as_secs() < 20, "the measures did not end");
            sounds.update();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn a_drive_that_is_away_is_tried_again_and_a_bad_file_is_not() {
        use crate::decode::tests::{Explodes, temp};
        let broken = temp("not-audio.flac");
        std::fs::write(&broken, b"not audio").unwrap();
        let away = temp("away").join("song.flac");
        let named = |id: TrackId| Track {
            id,
            seconds: 100.0,
            ..Default::default()
        };
        let lib = Arc::new(Library::new(vec![
            named(TrackId::local(&broken)),
            named(TrackId::local(&away)),
            named(TrackId::new("bomb:1")),
        ]));
        let sources = Sources::new(vec![Box::new(LocalFiles), Box::new(Explodes)]);
        let mut sounds = sounds_from(sources);
        measure_all(&mut sounds, &lib);
        let empty = |id: TrackId| sounds.kept.known.get(&id).map(|s| s.features.is_empty());
        assert_eq!(empty(TrackId::local(&broken)), Some(true));
        assert_eq!(
            empty(TrackId::new("bomb:1")),
            Some(true),
            "a panic was not kept"
        );
        assert_eq!(empty(TrackId::local(&away)), None);
        sounds.follow(&lib);
        assert_eq!(sounds.missing(), 1);
        assert!(sounds.is_missing(&TrackId::local(&away)));
    }

    #[test]
    fn empty_measures_from_before_get_one_more_chance() {
        let old =
            r#"{"version":1,"sounds":[{"id":"C:/m/a.flac","modified":5,"size":9,"features":[]}]}"#;
        let dir = crate::decode::tests::temp("old sounds");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(crate::store::SOUNDS_FILE);
        std::fs::write(&file, old).unwrap();
        let (saved, keep) = read_saved(&dir);
        assert!(saved.is_empty() && !keep);
        // Measured again and moved, so that there is something to save.
        let (before, id) = (TrackId::new("C:/m/a.flac"), TrackId::new("C:/m/b.flac"));
        let mut sounds = sounds();
        let track = Track {
            id: before.clone(),
            ..Default::default()
        };
        sounds
            .kept
            .known
            .insert(before.clone(), found(&track, None));
        sounds.relink(&HashMap::from([(before, id.clone())]));
        std::fs::write(&file, serde_json::to_vec(&sounds.save().unwrap()).unwrap()).unwrap();
        let (again, keep) = read_saved(&dir);
        assert!(!keep);
        assert!(
            again.iter().any(|s| s.id == id),
            "the second answer was forgotten"
        );
    }

    #[test]
    fn the_parts_of_a_whole_file_are_the_ones_measured_alone() {
        use crate::decode::tests::{noise, temp, write_wav};
        let path = temp("whole.wav");
        let rate = 44_100;
        write_wav(&path, &noise(rate as usize * 2 * 60, 16), rate, 2, 16);
        let track = Track {
            id: TrackId::local(&path),
            seconds: 60.0,
            ..Default::default()
        };
        let sources = Sources::new(vec![Box::new(LocalFiles)]);
        let alone = measure(&sources, &track, &mut Pace::new(true)).unwrap();
        let mut listener = Listener::new(&track);
        let mut source = Source::open(sources.open(&track.id).unwrap(), 0.0).unwrap();
        let (mut block, mut at) = (Vec::new(), 0);
        while let Ok(Some(format)) = source.next(&mut block) {
            listener.add(format, &block, at);
            at += block.len() as u64 / 2;
        }
        let (alone, whole) = (alone.unwrap(), listener.finish().unwrap());
        let off = alone.iter().zip(&whole).map(|(a, b)| (a - b).abs());
        assert!(off.fold(0.0, f32::max) < 0.05, "{alone:?}\n{whole:?}");
    }

    /// Measures a real library and reports how good the neighbours are. Only reads the music.
    /// `SIXHZ_LIBRARY=<library.json> SIXHZ_SOUNDS=<file to keep the numbers in>`
    #[test]
    #[ignore = "needs SIXHZ_LIBRARY"]
    fn neighbours_in_a_real_library() {
        let Ok(text) = std::fs::read(std::env::var("SIXHZ_LIBRARY").unwrap_or_default()) else {
            eprintln!("SIXHZ_LIBRARY not set, skipping");
            return;
        };
        let lib = Arc::new(Library::new(serde_json::from_slice(&text).unwrap()));
        let kept = std::env::var("SIXHZ_SOUNDS").unwrap_or_default();
        let saved = std::fs::read(&kept).ok();
        let saved: Option<Saved> = saved.and_then(|b| serde_json::from_slice(&b).ok());
        let mut sounds = sounds();
        sounds
            .kept
            .take(saved.map(|s| s.sounds).unwrap_or_default());
        let start = std::time::Instant::now();
        sounds.follow(&lib);
        let todo = sounds.missing();
        while sounds.missing() > 0 {
            sounds.update();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!("measured {todo} tracks in {:?}", start.elapsed());
        if let Some(saved) = sounds.save()
            && !kept.is_empty()
        {
            std::fs::write(kept, serde_json::to_vec(&saved).unwrap()).unwrap();
        }
        let failed = sounds.kept.known.values().filter(|s| s.features.is_empty());
        println!("could not measure {}", failed.count());

        // By sound alone: how many of the ten nearest are by the same artist, against chance.
        let mut features: HashMap<&TrackId, Vec<f32>> = (lib.tracks.iter())
            .map(|t| (&t.id, sounds.kept.known[&t.id].features.clone()))
            .filter(|(_, f)| !f.is_empty())
            .collect();
        same_scale(&mut features);
        let (mut hits, mut chance, mut album, mut n) = (0.0, 0.0, 0.0, 0.0);
        for t in &lib.tracks {
            let Some(own) = features.get(&t.id) else {
                continue;
            };
            let others: Vec<&Arc<Track>> = (lib.tracks.iter())
                .filter(|o| song(o) != song(t) && features.contains_key(&o.id))
                .collect();
            let same = |o: &&&Arc<Track>| o.album_artist == t.album_artist;
            let total = others.iter().filter(same).count() as f32;
            if total < 10.0 {
                continue;
            }
            let mut near = others.clone();
            near.sort_by(|a, b| {
                distance(own, &features[&a.id]).total_cmp(&distance(own, &features[&b.id]))
            });
            hits += near[..10].iter().filter(same).count() as f32 / 10.0;
            let same_album = |o: &&&Arc<Track>| same(o) && o.album == t.album;
            album += near[..10].iter().filter(same_album).count() as f32 / 10.0;
            chance += total / others.len() as f32;
            n += 1.0;
        }
        println!(
            "same artist among the 10 nearest: {:.1}% (album {:.1}%), by chance {:.1}%",
            100.0 * hits / n,
            100.0 * album / n,
            100.0 * chance / n
        );
        for wanted in std::env::var("SIXHZ_LIKE").unwrap_or_default().split('|') {
            let found = lib.search_tracks(wanted);
            let Some(base) = found.first().filter(|_| !wanted.is_empty()) else {
                continue;
            };
            println!("\n== {} - {} ({:?})", base.title, base.artist, base.year);
            for t in sounds.similar(&lib, base, 16, 0) {
                println!("   {} - {} ({:?})", t.title, t.artist, t.year);
            }
        }
    }
}
