//! Whether a lossless file is what it says: a 24-bit one may have only 16 bits inside, and a FLAC
//! may have been made from an MP3 or from a lower rate. The bits are counted, which is exact. The
//! rest is read from where the spectrum ends, which is only likely, and is told as that.

use crate::analysis::{Entry, Kept, News, ORIGIN, Work};
use crate::library::{Library, Track};
use crate::source::TrackId;
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;

/// Goes up when the findings change meaning, so old ones are looked for again.
const VERSION: u32 = 1;
pub const WINDOW: usize = 4096;
/// Only one window in this many is looked at: the shape of the spectrum shows as well.
const SKIP: usize = 4;
const BAND: f32 = 100.0;
/// How much the level must fall at once, in dB, to be a cut and not the music fading out.
const CLIFF: f32 = 20.0;

/// Power spectra of mono windows, where a sine at full scale has 0 dB.
pub struct Spectra {
    fft: Arc<dyn Fft<f32>>,
    shape: Vec<f32>,
    work: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
}

impl Default for Spectra {
    fn default() -> Spectra {
        Spectra::new()
    }
}

impl Spectra {
    pub fn new() -> Spectra {
        let fft = FftPlanner::new().plan_fft_forward(WINDOW);
        let turn = std::f32::consts::TAU / WINDOW as f32;
        // A Hann window, with a sum of 1 for the side of the spectrum that is kept.
        let shape = (0..WINDOW)
            .map(|i| (1.0 - (turn * i as f32).cos()) * 2.0 / WINDOW as f32)
            .collect();
        Spectra {
            scratch: vec![Complex::default(); fft.get_inplace_scratch_len()],
            work: vec![Complex::default(); WINDOW],
            fft,
            shape,
        }
    }

    /// `window` has [`WINDOW`] samples from -1 to 1. Gives the power of each bin.
    pub fn of(&mut self, window: &[f32]) -> impl Iterator<Item = f32> {
        for ((to, x), shape) in self.work.iter_mut().zip(window).zip(&self.shape) {
            *to = Complex::new(x * shape, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.work, &mut self.scratch);
        self.work[..WINDOW / 2].iter().map(|c| c.norm_sqr())
    }
}

pub fn db(power: f32) -> f32 {
    10.0 * power.max(1e-20).log10()
}

pub struct Meter {
    rate: u32,
    channels: usize,
    /// Every bit that some sample has set.
    bits: i32,
    window: Vec<f32>,
    skip: usize,
    spectra: Spectra,
    sum: Vec<f64>,
    windows: u32,
}

impl Meter {
    pub fn new(rate: u32, channels: u16) -> Meter {
        Meter {
            rate,
            channels: channels.max(1).into(),
            bits: 0,
            window: Vec::with_capacity(WINDOW),
            skip: 0,
            spectra: Spectra::new(),
            sum: vec![0.0; WINDOW / 2],
            windows: 0,
        }
    }

    /// Interleaved samples, full scale at 2^31.
    pub fn add(&mut self, samples: &[i32]) {
        for s in samples {
            self.bits |= s;
        }
        let scale = 1.0 / (2_147_483_648.0 * self.channels as f32);
        for frame in samples.chunks_exact(self.channels) {
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            let sum: f32 = frame.iter().map(|s| *s as f32).sum();
            self.window.push(sum * scale);
            if self.window.len() == WINDOW {
                self.take_window();
            }
        }
    }

    fn take_window(&mut self) {
        let power = self.window.iter().map(|x| x * x).sum::<f32>() / WINDOW as f32;
        // Silence and fades have no highs to tell anything by.
        if db(power) > -50.0 {
            let spectrum = self.spectra.of(&self.window);
            for (sum, p) in self.sum.iter_mut().zip(spectrum) {
                *sum += f64::from(p);
            }
            self.windows += 1;
        }
        self.window.clear();
        self.skip = WINDOW * (SKIP - 1);
    }

    pub fn finish(self) -> Found {
        let bits = (self.bits != 0).then(|| 32 - self.bits.trailing_zeros());
        // A few seconds of sound, or there is nothing to say.
        let cut = (self.windows >= 20).then(|| {
            let mean = |p: &f64| (*p / f64::from(self.windows)) as f32;
            let powers: Vec<f32> = self.sum.iter().map(mean).collect();
            cut_of(&powers, self.rate)
        });
        Found {
            bits,
            cut: cut.flatten(),
        }
    }
}

/// Where the sound ends at once, in Hz, and how much it falls there.
fn cut_of(powers: &[f32], rate: u32) -> Option<f32> {
    let bin = rate as f32 / WINDOW as f32;
    let wide = ((BAND / bin).round() as usize).max(1);
    let step = wide as f32 * bin;
    let levels: Vec<f32> = (powers.chunks_exact(wide))
        .map(|c| db(c.iter().sum::<f32>() / wide as f32))
        .collect();
    let mean = |part: &[f32]| part.iter().sum::<f32>() / part.len() as f32;
    let around = (700.0 / step).ceil() as usize;
    let first = ((10_000.0 / step) as usize).max(around + 1);
    let mut best: Option<(f32, usize)> = None;
    for i in first..levels.len().saturating_sub(4) {
        let before = mean(&levels[i - around..i]);
        let after = &levels[i + 2..(i + 2 + around).min(levels.len())];
        let fall = before - mean(after);
        // Nothing may come back above it, as the noise of old DSD converters does.
        let quiet = levels[i + 2..].iter().all(|l| *l < before - 0.6 * CLIFF);
        if fall > CLIFF && quiet && best.is_none_or(|b| fall > b.0) {
            best = Some((fall, i));
        }
    }
    best.map(|(_, i)| (i as f32 + 0.5) * step)
}

#[derive(Clone, Copy, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Found {
    /// How many bits of the samples are ever used.
    bits: Option<u32>,
    cut: Option<f32>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Doubt {
    /// Fewer bits than the file says. Certain.
    Bits(u32, u32),
    /// Probably made from a lossy file.
    Lossy(f32),
    /// From a lossy file of a high rate, or the filter of the recording: nobody can tell.
    Maybe(f32),
    /// Probably from a file of a lower rate.
    Raised(f32),
}

impl Doubt {
    /// Enough to warn of.
    pub fn is_serious(self) -> bool {
        !matches!(self, Doubt::Maybe(_))
    }

    pub fn text(self) -> String {
        let khz = |hz: f32| format!("{:.1} kHz", hz / 1000.0).replace('.', ",");
        match self {
            Doubt::Bits(says, has) => {
                format!("Diz {says} bits, mas só {has} têm som: os outros estão vazios")
            }
            Doubt::Lossy(hz) => {
                let hz = khz(hz);
                format!("Provável MP3 ou AAC convertido: o som acaba de repente em {hz}")
            }
            Doubt::Maybe(hz) => {
                let hz = khz(hz);
                format!("Corte em {hz}: pode vir de um MP3 de 320 kbps ou do filtro da gravação")
            }
            Doubt::Raised(hz) => {
                let hz = khz(hz);
                format!("Provável conversão de uma taxa menor: não há som acima de {hz}")
            }
        }
    }
}

/// What does not fit what `track` says of itself.
pub fn doubts(track: &Track, found: &Found) -> Vec<Doubt> {
    // A lossy file is what it says, and DSD has a spectrum of its own kind.
    let Some(says) = track.bits.filter(|b| *b > 1) else {
        return Vec::new();
    };

    let mut all = Vec::new();
    if let Some(has) = found.bits
        && says > 16
        && has <= 16
    {
        all.push(Doubt::Bits(says, has));
    }
    let edge = track.rate as f32 / 2.0;
    if let Some(cut) = found.cut.filter(|c| *c < 0.95 * edge) {
        let high = track.rate > 50_000;
        // Some converters let a little through above the edge of the lower rate.
        all.extend(match cut {
            ..19_300.0 => Some(Doubt::Lossy(cut)),
            19_300.0..20_700.0 if !high => Some(Doubt::Maybe(cut)),
            19_300.0..27_000.0 if high => Some(Doubt::Raised(cut)),
            40_000.0..54_000.0 if track.rate > 100_000 => Some(Doubt::Raised(cut)),
            _ => None,
        });
    }
    all
}

/// "Nada suspeito" or what was found, in the words of the listener.
pub fn describe(track: &Track, found: &Found) -> String {
    if track.bits.is_none() {
        return "Formato com perda".into();
    }
    let all: Vec<String> = doubts(track, found).into_iter().map(Doubt::text).collect();
    match all.is_empty() {
        true => "Nada suspeito".into(),
        false => all.join(". "),
    }
}

/// What was found in one file.
#[derive(Clone, Serialize, Deserialize)]
pub struct Looked {
    id: TrackId,
    modified: u64,
    size: u64,
    #[serde(flatten)]
    found: Found,
}

impl Entry for Looked {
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

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    version: u32,
    tracks: Vec<Looked>,
}

/// What was saved before and can still be used. True when the file must be left alone.
pub fn read_saved(dir: &Path) -> (Vec<Looked>, bool) {
    let (saved, keep): (Saved, bool) = crate::files::load_at(dir, crate::files::ORIGIN_FILE);
    match saved.version {
        VERSION => (saved.tracks, keep),
        _ => (Vec::new(), keep),
    }
}

pub fn found(track: &Track, meter: Option<Meter>) -> Looked {
    Looked {
        id: track.id.clone(),
        modified: track.modified,
        size: track.size,
        found: meter.map(Meter::finish).unwrap_or_default(),
    }
}

/// The findings of the whole library, made in the background. Only on the PC: on the phone a file
/// is looked at when the listener asks.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub struct Origins {
    kept: Kept<Looked>,
    /// The version of the findings that the list below is of.
    listed: u64,
    /// The files to warn of, and why.
    pub doubtful: Vec<(PathBuf, String)>,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl Origins {
    pub fn new(analysis: (Arc<Work>, Receiver<News<Looked>>)) -> Origins {
        let lossless = |t: &Track| t.id.file().is_some() && t.bits.is_some_and(|b| b > 1);
        Origins {
            kept: Kept::new(ORIGIN, analysis, lossless, 50),
            listed: 0,
            doubtful: Vec::new(),
        }
    }

    pub fn follow(&mut self, lib: &Arc<Library>) {
        self.kept.follow(lib);
    }

    pub fn hurry(&self, id: &TrackId) {
        self.kept.hurry(id);
    }

    pub fn missing(&self) -> usize {
        self.kept.missing()
    }

    /// Collects what was found. True when it is time to save.
    pub fn update(&mut self, lib: &Library) -> bool {
        let due = self.kept.update();
        if self.kept.version != self.listed {
            self.listed = self.kept.version;
            let mut list: Vec<(PathBuf, String)> = (lib.tracks.iter())
                .filter_map(|t| {
                    let found = self.kept.get(t)?.found;
                    let first = doubts(t, &found).into_iter().find(|d| d.is_serious())?;
                    Some((t.id.file()?.to_path_buf(), first.text()))
                })
                .collect();
            list.sort();
            list.dedup();
            self.doubtful = list;
        }
        due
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

    pub fn relink(&mut self, moved: &HashMap<TrackId, TrackId>) {
        self.kept.relink(moved);
    }

    pub fn describe(&self, t: &Track) -> String {
        match self.kept.get(t) {
            _ if t.bits.is_none() => "Formato com perda".into(),
            Some(looked) => describe(t, &looked.found),
            None => "Ainda não analisada".into(),
        }
    }

    /// Something to warn of in this track.
    pub fn is_doubtful(&self, t: &Track) -> bool {
        let found = self.kept.get(t).map(|l| l.found);
        found.is_some_and(|f| doubts(t, &f).into_iter().any(Doubt::is_serious))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Source;
    use crate::decode::tests::{ffmpeg, noise, temp, write_wav};
    use crate::source::{LocalFiles, MusicSource};

    /// Noise that falls with the frequency, as music does.
    fn music(seconds: usize, rate: usize) -> Vec<i32> {
        let white = noise(seconds * rate * 2, 24);
        let mut last = [0.0f64; 2];
        (white.iter().enumerate())
            .map(|(i, s)| {
                let l = &mut last[i % 2];
                *l = 0.8 * *l + 0.2 * f64::from(*s);
                (*l as i32) & !0xff
            })
            .collect()
    }

    fn look(path: &Path) -> Found {
        let media = LocalFiles.open(&TrackId::local(path)).unwrap();
        let mut source = Source::open(media, 0.0).unwrap();
        let (mut block, mut meter) = (Vec::new(), None);
        while let Some(f) = source.next(&mut block).unwrap() {
            let meter = meter.get_or_insert_with(|| Meter::new(f.rate, f.channels));
            meter.add(&block);
        }
        meter.unwrap().finish()
    }

    fn says(bits: u32, rate: u32) -> Track {
        Track {
            bits: Some(bits),
            rate,
            ..Track::default()
        }
    }

    #[test]
    fn honest_files_have_nothing_odd() {
        for (bits, rate) in [(16, 44_100), (24, 96_000), (24, 44_100)] {
            let path = temp(&format!("honest-{bits}-{rate}.wav"));
            write_wav(&path, &music(10, rate as usize), rate, 2, bits);
            let found = look(&path);
            let all = doubts(&says(bits.into(), rate), &found);
            assert!(all.is_empty(), "{bits}/{rate}: {found:?}");
        }
    }

    #[test]
    fn padded_bits_are_counted() {
        let path = temp("padded.wav");
        let samples: Vec<i32> = music(3, 44_100).iter().map(|s| s & !0xffff).collect();
        write_wav(&path, &samples, 44_100, 2, 24);
        let all = doubts(&says(24, 44_100), &look(&path));
        assert_eq!(all, [Doubt::Bits(24, 16)]);
        assert!(all[0].text().starts_with("Diz 24 bits, mas só 16"));
    }

    #[test]
    fn mp3_and_lower_rates_show_where_the_sound_ends() {
        let wav = temp("source.wav");
        write_wav(&wav, &music(12, 44_100), 44_100, 2, 16);
        let wav = wav.to_str().unwrap().to_string();
        for (kbps, low, high) in [("128k", 15_500.0, 17_500.0), ("192k", 18_000.0, 19_300.0)] {
            let mp3 = temp(&format!("{kbps}.mp3"));
            let flac = temp(&format!("{kbps}.flac"));
            let (mp3, out) = (mp3.to_str().unwrap(), flac.to_str().unwrap());
            if !ffmpeg(&["-i", &wav, "-b:a", kbps, mp3]) || !ffmpeg(&["-i", mp3, out]) {
                return;
            }
            let all = doubts(&says(16, 44_100), &look(&flac));
            assert!(
                matches!(all[..], [Doubt::Lossy(hz)] if (low..high).contains(&hz)),
                "{kbps}: {all:?}"
            );
        }
        let high = temp("raised.flac");
        let out = high.to_str().unwrap();
        if ffmpeg(&["-i", &wav, "-ar", "96000", "-sample_fmt", "s32", out]) {
            let all = doubts(&says(24, 96_000), &look(&high));
            assert!(matches!(all[..], [Doubt::Raised(_)]), "{all:?}");
        }
    }
}
