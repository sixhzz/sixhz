//! The dynamic range of each track, measured as the DR Meter does it: how far the peaks stand
//! above the loudest stretches of the music. Measured once per file, in the background.
use crate::analysis::{DR, Entry, Kept, News, Work};
use crate::library::{Album, Library, Track};
use crate::source::TrackId;
use crate::theme::theme;
use crate::widgets::bold;
use eframe::egui::Role;
use eframe::egui::{Color32, Response, Sense, Stroke, StrokeKind, Ui, WidgetInfo, vec2};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

/// Goes up when the numbers change meaning, so old ones are measured again.
const VERSION: u32 = 1;
const BLOCK_SECONDS: u32 = 3;
const FULL_SCALE: f64 = 2_147_483_648.0;

/// Splits the samples into blocks of three seconds and keeps, per channel and block, the RMS
/// (times √2, so that a sine's equals its peak) and the peak.
pub struct Meter {
    channels: usize,
    size: usize,
    filled: usize,
    squares: Vec<f64>,
    peaks: Vec<f64>,
    blocks: Vec<Vec<(f64, f64)>>,
}

impl Meter {
    pub fn new(rate: u32, channels: u16) -> Meter {
        let channels = channels.max(1) as usize;
        Meter {
            channels,
            size: (rate * BLOCK_SECONDS).max(1) as usize,
            filled: 0,
            squares: vec![0.0; channels],
            peaks: vec![0.0; channels],
            blocks: vec![Vec::new(); channels],
        }
    }

    /// Interleaved samples, full scale at 2^31.
    pub fn add(&mut self, samples: &[i32]) {
        for frame in samples.chunks_exact(self.channels) {
            for (c, &s) in frame.iter().enumerate() {
                let x = s as f64 / FULL_SCALE;
                self.squares[c] += x * x;
                self.peaks[c] = self.peaks[c].max(x.abs());
            }
            self.filled += 1;
            if self.filled == self.size {
                self.close_block();
            }
        }
    }

    fn close_block(&mut self) {
        if self.filled == 0 {
            return;
        }
        for c in 0..self.channels {
            let rms = (2.0 * self.squares[c] / self.filled as f64).sqrt();
            self.blocks[c].push((rms, self.peaks[c]));
        }
        self.squares.fill(0.0);
        self.peaks.fill(0.0);
        self.filled = 0;
    }

    /// The DR of everything added, not rounded: the mean of the channels that are not silent.
    pub fn finish(mut self) -> Option<f64> {
        // The last block counts even when it is shorter, as in the published meter.
        self.close_block();
        let each: Vec<f64> = self.blocks.iter().filter_map(|b| channel_dr(b)).collect();
        (!each.is_empty()).then(|| each.iter().sum::<f64>() / each.len() as f64)
    }
}

/// The second highest peak over the RMS of the loudest fifth of the blocks, in dB. The second
/// peak, so that one click does not decide it.
fn channel_dr(blocks: &[(f64, f64)]) -> Option<f64> {
    let mut rms: Vec<f64> = blocks.iter().map(|b| b.0).collect();
    let mut peaks: Vec<f64> = blocks.iter().map(|b| b.1).collect();
    rms.sort_by(|a, b| b.total_cmp(a));
    peaks.sort_by(|a, b| b.total_cmp(a));
    let top = (blocks.len() / 5).max(1);
    let loud = (rms.iter().take(top).map(|r| r * r).sum::<f64>() / top as f64).sqrt();
    let peak = *peaks.get(1).or(peaks.first())?;
    (loud > 0.0 && peak > 0.0).then(|| 20.0 * (peak / loud).log10())
}

/// The whole number that is shown.
pub fn rounded(dr: f64) -> i32 {
    dr.round() as i32
}

/// The album's value is the mean of its tracks' shown values, rounded: `None` while one is not
/// known.
pub fn album_dr(tracks: &[Option<f64>]) -> Option<i32> {
    let shown: Option<Vec<i32>> = tracks.iter().map(|d| d.map(rounded)).collect();
    let shown = shown.filter(|s| !s.is_empty())?;
    Some(rounded(
        shown.iter().sum::<i32>() as f64 / shown.len() as f64,
    ))
}

/// The colours of the DR database: red for squashed sound, yellow, green for sound with room.
pub fn ink(dr: i32) -> Color32 {
    ink_on(dr, theme().light)
}

/// Darker on a light theme, so that it can be read there too.
fn ink_on(dr: i32, light: bool) -> Color32 {
    let (red, yellow, green) = match light {
        true => (0x9E2F1C, 0x6B5000, 0x2A6129),
        false => (0xF0806A, 0xE3C35A, 0x7FCF7A),
    };
    let hex = match dr {
        ..=7 => red,
        8..=13 => yellow,
        _ => green,
    };
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const EXPLAINED: &str = "Faixa dinâmica: quanto maior, menos comprimido o som";

/// "DR 9" in a small frame, in the colour of its value.
pub fn chip(ui: &mut Ui, dr: i32) -> Response {
    let (ink, text) = (ink(dr), format!("DR {dr}"));
    let galley = (ui.painter()).layout_no_wrap(text.clone(), bold(12.0), ink);
    let size = galley.size() + vec2(14.0, 6.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let stroke = Stroke::new(1.0, ink);
    (ui.painter()).rect_stroke(rect, 4.0, stroke, StrokeKind::Inside);
    (ui.painter()).galley(rect.center() - galley.size() / 2.0, galley, ink);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &text));
    response.on_hover_text(EXPLAINED)
}

/// What was measured in one file.
#[derive(Clone, Serialize, Deserialize)]
pub struct Measured {
    id: TrackId,
    modified: u64,
    size: u64,
    /// `None` when the file is silent or could not be decoded.
    #[serde(default)]
    dr: Option<f64>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    version: u32,
    tracks: Vec<Measured>,
}

impl Entry for Measured {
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
pub fn read_saved(dir: &Path) -> (Vec<Measured>, bool) {
    let (saved, keep): (Saved, bool) = crate::store::load_at(dir, crate::store::DYNAMICS_FILE);
    match saved.version {
        VERSION => (saved.tracks, keep),
        _ => (Vec::new(), keep),
    }
}

/// What was found in a file: `None` when it is silent or could not be decoded.
pub fn found(track: &Track, dr: Option<f64>) -> Measured {
    Measured {
        id: track.id.clone(),
        modified: track.modified,
        size: track.size,
        dr,
    }
}

pub struct Dynamics {
    kept: Kept<Measured>,
}

impl Dynamics {
    /// Streamed tracks would have to be fetched whole: they are left out.
    pub fn new(analysis: (Arc<Work>, Receiver<News<Measured>>)) -> Dynamics {
        let local = |t: &Track| t.id.path().is_some();
        Dynamics {
            kept: Kept::new(DR, analysis, local, 50),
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

    /// How many files are still to be measured, one of them maybe open.
    #[cfg(test)]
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

    /// What was measured in this file as it is now.
    fn get(&self, t: &Track) -> Option<&Measured> {
        self.kept.get(t)
    }

    /// The track's DR, not rounded.
    pub fn track(&self, t: &Track) -> Option<f64> {
        self.get(t)?.dr
    }

    pub fn album(&self, album: &Album) -> Option<i32> {
        let each: Vec<Option<f64>> = album.tracks.iter().map(|t| self.track(t)).collect();
        album_dr(&each)
    }

    /// "DR 9", or why there is none, as the listener reads it.
    pub fn describe(&self, t: &Track) -> String {
        match self.get(t) {
            Some(Measured { dr: Some(dr), .. }) => format!("DR {}", rounded(*dr)),
            Some(_) => "Não pôde ser medida".into(),
            None => "Ainda não medida".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::temp;
    use crate::source::{LocalFiles, Sources};
    use std::f64::consts::TAU;

    const RATE: u32 = 44_100;

    /// `f(frame, channel)` from -1 to 1, as 32-bit samples.
    fn signal(seconds: f64, channels: u16, f: impl Fn(usize, usize) -> f64) -> Vec<i32> {
        let frames = (RATE as f64 * seconds) as usize;
        let mut samples = Vec::with_capacity(frames * channels as usize);
        for i in 0..frames {
            for c in 0..channels as usize {
                samples.push((f(i, c) * 2_147_483_647.0) as i32);
            }
        }
        samples
    }

    fn dr(channels: u16, samples: &[i32]) -> f64 {
        let mut meter = Meter::new(RATE, channels);
        // In uneven pieces, as a decoder gives them.
        for part in samples.chunks(4410 * channels as usize + channels as usize) {
            meter.add(part);
        }
        meter.finish().unwrap()
    }

    fn sine(i: usize, amplitude: f64) -> f64 {
        amplitude * (TAU * 1000.0 * i as f64 / RATE as f64).sin()
    }

    /// One sample at full scale at the middle of each block named, over a sine at a quarter.
    fn clicks(blocks: &'static [usize]) -> impl Fn(usize, usize) -> f64 {
        let block = (RATE * BLOCK_SECONDS) as usize;
        move |i, _| match blocks.contains(&(i / block)) && i % block == block / 2 {
            true => 1.0,
            false => sine(i, 0.25),
        }
    }

    #[test]
    fn a_sine_has_no_range_and_a_square_wave_less_than_none() {
        // RMS × √2 of a sine is its peak: 20·log10(1) = 0.
        let a = dr(1, &signal(30.0, 1, |i, _| sine(i, 0.5)));
        assert!(a.abs() < 0.01, "{a}");
        // A square wave's RMS is its peak: 20·log10(1/√2) = -3.01.
        let square = |i: usize, _| if i % 44 < 22 { 0.5 } else { -0.5 };
        let b = dr(1, &signal(30.0, 1, square));
        assert!((b + 3.0103).abs() < 0.001, "{b}");
        assert_eq!(rounded(b), -3);
    }

    #[test]
    fn peaks_above_the_music_make_the_range() {
        // Peaks at full scale over a sine at 0.25: 20·log10(1 / 0.25) = 12.04.
        let open = dr(1, &signal(30.0, 1, clicks(&[3, 7])));
        assert!((open - 12.04).abs() < 0.01, "{open}");
        // The same music squashed, so that its peaks reach only 0.3: 20·log10(0.3 / 0.25) = 1.58.
        let squashed = |i, c| clicks(&[3, 7])(i, c).min(0.3);
        let squashed = dr(1, &signal(30.0, 1, squashed));
        assert!((squashed - 1.584).abs() < 0.01, "{squashed}");
        // A single click is not the second highest peak: the sine's is.
        let one = dr(1, &signal(30.0, 1, clicks(&[3])));
        assert!(one.abs() < 0.01, "{one}");
    }

    #[test]
    fn only_the_loudest_fifth_counts_and_channels_are_averaged() {
        // Eight quiet blocks do not lower the RMS of the two loudest, which hold the peaks.
        let quiet = |i: usize, c| match i / (RATE * BLOCK_SECONDS) as usize {
            3 | 7 => clicks(&[3, 7])(i, c),
            _ => sine(i, 0.02),
        };
        let with_quiet = dr(1, &signal(30.0, 1, quiet));
        assert!((with_quiet - 12.04).abs() < 0.01, "{with_quiet}");
        // 12.04 on the left and 0 on the right.
        let stereo = |i, c| match c {
            0 => clicks(&[3, 7])(i, c),
            _ => sine(i, 0.25),
        };
        let both = dr(2, &signal(30.0, 2, stereo));
        assert!((both - 6.02).abs() < 0.01, "{both}");
        assert_eq!(rounded(both), 6);
        assert_eq!(Meter::new(RATE, 2).finish(), None, "nothing was added");
        assert_eq!(dr_of_silence(), None);
    }

    fn dr_of_silence() -> Option<f64> {
        let mut meter = Meter::new(RATE, 2);
        meter.add(&[0; 2000]);
        meter.finish()
    }

    #[test]
    fn the_album_rounds_the_mean_of_what_its_tracks_show() {
        assert_eq!(album_dr(&[Some(8.0), Some(9.0), Some(9.0)]), Some(9));
        // 8 and 9 make 8.5, which goes up.
        assert_eq!(album_dr(&[Some(8.4), Some(9.4)]), Some(9));
        // The tracks show 8, 8 and 9: 8.33. Their unrounded mean, 8.78, would give 9.
        assert_eq!(album_dr(&[Some(8.45), Some(8.45), Some(9.45)]), Some(8));
        assert_eq!(album_dr(&[Some(8.0), None]), None);
        assert_eq!(album_dr(&[]), None);
    }

    #[test]
    fn the_colours_follow_the_database_and_can_be_read() {
        // The contrast ratio of WCAG.
        let contrast = |a: Color32, b: Color32| {
            let part = |v: u8| ((v as f32 / 255.0 + 0.055) / 1.055).powf(2.4);
            let light = |c: Color32| {
                0.2126 * part(c.r()) + 0.7152 * part(c.g()) + 0.0722 * part(c.b()) + 0.05
            };
            let (a, b) = (light(a), light(b));
            a.max(b) / a.min(b)
        };
        for t in &crate::theme::THEMES {
            let ink = |dr| ink_on(dr, t.light);
            assert_eq!([ink(7), ink(8), ink(13)], [ink(-3), ink(10), ink(8)]);
            assert!(ink(7) != ink(8) && ink(13) != ink(14) && ink(14) == ink(20));
            for dr in [7, 10, 14] {
                for on in [t.bg, t.surface] {
                    let ratio = contrast(ink(dr), on);
                    assert!(ratio >= 4.5, "DR {dr} in {}: {ratio}", t.name);
                }
            }
        }
    }

    #[test]
    fn files_are_measured_in_the_background_and_kept() {
        use crate::decode::tests::write_wav;
        let path = temp("dynamic.wav");
        let samples = signal(9.0, 2, |i, _| sine(i, 0.5));
        let shifted: Vec<i32> = samples.iter().map(|s| s >> 8 << 8).collect();
        write_wav(&path, &shifted, RATE, 2, 24);
        let song = Track {
            id: TrackId::local(&path),
            album: "A".into(),
            seconds: 9.0,
            modified: 5,
            ..Default::default()
        };
        let lib = Arc::new(Library::new(vec![song.clone()]));
        let mut dynamics = with_saved(Vec::new());
        assert_eq!(dynamics.describe(&song), "Ainda não medida");
        dynamics.follow(&lib);
        let start = std::time::Instant::now();
        while dynamics.missing() > 0 {
            assert!(start.elapsed().as_secs() < 20, "the measure did not end");
            dynamics.update();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(dynamics.track(&song).unwrap().abs() < 0.05);
        assert_eq!(dynamics.describe(&song), "DR 0");
        assert_eq!(dynamics.album(&lib.albums[0]), Some(0));

        let dir = temp("kept dr");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(crate::store::DYNAMICS_FILE);
        std::fs::write(
            &file,
            serde_json::to_vec(&dynamics.save().unwrap()).unwrap(),
        )
        .unwrap();
        let mut again = with_saved(read_saved(&dir).0);
        again.follow(&lib);
        assert_eq!(again.missing(), 0, "it was measured again");
        assert_eq!(again.describe(&song), "DR 0");
        // A changed file is measured again, and so is everything from an older version.
        let changed = Track {
            modified: 6,
            ..song.clone()
        };
        assert_eq!(again.track(&changed), None);
        std::fs::write(&file, r#"{"version":0,"tracks":[]}"#).unwrap();
        let mut stale = with_saved(read_saved(&dir).0);
        stale.follow(&lib);
        assert_eq!(stale.missing(), 1);
    }

    fn with_saved(saved: Vec<Measured>) -> Dynamics {
        let sources = Sources::new(vec![Box::new(LocalFiles)]);
        let mut dynamics = Dynamics::new(crate::analysis::tests::one(sources, |c| c.dr));
        dynamics.kept.take(saved);
        dynamics
    }

    #[test]
    fn saved_measures_load_with_fields_missing_or_added() {
        let text = r#"{"version":1,"tracks":[
            {"id":"C:/m/a.flac","modified":1,"size":2,"dr":11.6},
            {"id":"C:/m/b.flac","modified":1,"size":2},
            {"id":"C:/m/c.flac","modified":1,"size":2,"dr":null,"later":true}],"more":3}"#;
        let saved: Saved = serde_json::from_str(text).unwrap();
        let dynamics = with_saved(saved.tracks);
        let track = |name: &str| Track {
            id: TrackId::new(format!("C:/m/{name}.flac")),
            modified: 1,
            size: 2,
            ..Default::default()
        };
        assert_eq!(dynamics.describe(&track("a")), "DR 12");
        assert_eq!(dynamics.describe(&track("b")), "Não pôde ser medida");
        assert_eq!(dynamics.describe(&track("c")), "Não pôde ser medida");
        let nothing: Saved = serde_json::from_str("{}").unwrap();
        assert_eq!((nothing.version, nothing.tracks.len()), (0, 0));
    }
}
