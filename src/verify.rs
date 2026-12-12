//! Decodes every file of the library to the end, to find the damaged ones before they play.

use crate::library::{Library, Track};
use crate::source::TrackId;
use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

const VERSION: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Verdict {
    Intact,
    /// A FLAC whose encoder left the signature empty: only decoded.
    Unsigned,
    Mismatch,
    Short,
    /// Where the decoding failed, in seconds.
    Broken(f64),
    Unopened,
}

impl Verdict {
    /// What the listener reads, `None` when the file is fine.
    pub fn problem(self) -> Option<String> {
        match self {
            Verdict::Intact | Verdict::Unsigned => None,
            Verdict::Mismatch => Some("Áudio corrompido: a assinatura não confere".into()),
            Verdict::Short => Some("O arquivo termina antes do esperado".into()),
            Verdict::Broken(at) => {
                let at = at as u64;
                Some(format!(
                    "Erro ao decodificar aos {}:{:02}",
                    at / 60,
                    at % 60
                ))
            }
            Verdict::Unopened => Some("O arquivo não pôde ser aberto".into()),
        }
    }
}

/// What FLAC's STREAMINFO promises.
pub(crate) struct Promise {
    bits: u32,
    pub(crate) md5: [u8; 16],
}

/// STREAMINFO is the first block after "fLaC", which may follow an ID3 tag.
pub(crate) fn flac_promise(path: &Path) -> Option<Promise> {
    let mut head = [0; 10];
    let mut file = File::open(path).ok()?;
    file.read_exact(&mut head).ok()?;
    let mut skip = 0u64;
    if &head[..3] == b"ID3" {
        let size = head[6..]
            .iter()
            .fold(0u64, |n, b| n << 7 | (*b & 0x7f) as u64);
        skip = 10 + size;
    }
    let mut file = File::open(path).ok()?;
    std::io::copy(&mut (&mut file).take(skip), &mut std::io::sink()).ok()?;
    let mut start = [0; 8 + 34];
    file.read_exact(&mut start).ok()?;
    if &start[..4] != b"fLaC" || start[4] & 0x7f != 0 {
        return None;
    }
    let info = &start[8..];
    let bits = (((info[12] & 1) << 4) | (info[13] >> 4)) as u32 + 1;
    Some(Promise {
        bits,
        md5: info[18..34].try_into().ok()?,
    })
}

/// FLAC's signature covers the samples interleaved, little-endian, in as few bytes as hold them.
fn add_to_signature(md5: &mut md5::Context, samples: &[i32], bits: u32, bytes: &mut Vec<u8>) {
    let width = bits.div_ceil(8) as usize;
    bytes.clear();
    for s in samples {
        bytes.extend_from_slice(&(s >> (32 - bits)).to_le_bytes()[..width]);
    }
    md5.consume(&bytes[..]);
}

/// Decodes the whole file and says what is wrong with it.
pub fn check(path: &Path) -> Verdict {
    catch_unwind(AssertUnwindSafe(|| decode_all(path))).unwrap_or(Verdict::Broken(0.0))
}

fn decode_all(path: &Path) -> Verdict {
    let Ok(file) = File::open(path) else {
        return Verdict::Unopened;
    };
    let mut hint = Hint::new();
    if let Some(ext) = path.extension() {
        hint.with_extension(&ext.to_string_lossy());
    }
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let probed = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    );
    let Ok(mut reader) = probed else {
        return Verdict::Broken(0.0);
    };
    let Some(track) = reader.default_track(TrackType::Audio) else {
        return Verdict::Broken(0.0);
    };
    let (track_id, expected) = (track.id, track.num_frames);
    let params = track.codec_params.as_ref().and_then(|p| p.audio());
    let decoder = params.and_then(|p| {
        let options = AudioDecoderOptions::default();
        symphonia::default::get_codecs()
            .make_audio_decoder(p, &options)
            .ok()
    });
    let Some(mut decoder) = decoder else {
        return Verdict::Broken(0.0);
    };
    let promise = flac_promise(path);
    let signed = promise.as_ref().filter(|p| p.md5 != [0; 16]);
    let mut md5 = md5::Context::new();
    let (mut samples, mut bytes) = (Vec::new(), Vec::new());
    let (mut frames, mut rate) = (0u64, 44_100u32);
    loop {
        let packet = match reader.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(Error::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(_) => return Verdict::Broken(frames as f64 / rate as f64),
        };
        if packet.track_id != track_id {
            continue;
        }
        // FLAC counts in frames, and its reader skips a damaged frame: a jump is where it was.
        if promise.is_some() && packet.pts.get() > frames as i64 {
            return Verdict::Broken(frames as f64 / rate as f64);
        }
        let buf = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(_) => return Verdict::Broken(frames as f64 / rate as f64),
        };
        rate = buf.spec().rate().max(1);
        frames += buf.frames() as u64;
        if let Some(p) = signed {
            buf.copy_to_vec_interleaved::<i32>(&mut samples);
            add_to_signature(&mut md5, &samples, p.bits, &mut bytes);
        }
        // The music playing now comes first.
        std::thread::yield_now();
    }
    // Lossy formats count their frames loosely: only a real gap is a short file.
    let slack = if promise.is_some() {
        0
    } else {
        rate as u64 / 10
    };
    if expected.is_some_and(|n| frames + slack < n) {
        return Verdict::Short;
    }
    match (&promise, signed) {
        (Some(_), None) => Verdict::Unsigned,
        (_, Some(p)) if md5.finalize().0 != p.md5 => Verdict::Mismatch,
        _ => Verdict::Intact,
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Checked {
    id: TrackId,
    modified: u64,
    size: u64,
    verdict: Verdict,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    version: u32,
    files: Vec<Checked>,
}

/// A check that is running.
struct Run {
    results: Receiver<Checked>,
    stop: Arc<AtomicBool>,
    done: usize,
    total: usize,
}

pub struct Verifier {
    known: HashMap<TrackId, Checked>,
    run: Option<Run>,
    unsaved: usize,
    /// The damaged files of the library, and why.
    pub problems: Vec<(PathBuf, String)>,
}

/// The files that are new or changed since they were checked.
fn to_check(known: &HashMap<TrackId, Checked>, lib: &Library) -> Vec<Arc<Track>> {
    let local = lib.tracks.iter().filter(|t| t.id.path().is_some());
    let same = |t: &Track, c: &Checked| (c.modified, c.size) == (t.modified, t.size);
    local
        .filter(|t| !known.get(&t.id).is_some_and(|c| same(t, c)))
        .cloned()
        .collect()
}

impl Verifier {
    pub fn new(saved: Saved) -> Verifier {
        let files = match saved.version {
            VERSION => saved.files,
            _ => Vec::new(),
        };
        Verifier {
            known: files.into_iter().map(|c| (c.id.clone(), c)).collect(),
            run: None,
            unsaved: 0,
            problems: Vec::new(),
        }
    }

    /// What the last check found, while the file is as it was then.
    pub fn verdict(&self, track: &Track) -> Option<Verdict> {
        let c = self.known.get(&track.id)?;
        ((c.modified, c.size) == (track.modified, track.size)).then_some(c.verdict)
    }

    /// "Verificando 312 de 970" while it runs.
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.run.as_ref().map(|r| (r.done, r.total))
    }

    pub fn start(&mut self, ctx: &Context, lib: &Library) {
        self.cancel();
        self.known.retain(|id, _| lib.track(id).is_some());
        let todo = to_check(&self.known, lib);
        let left = todo.len();
        let total = lib.tracks.iter().filter(|t| t.id.path().is_some()).count();
        let (tx, results) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (ctx, halt) = (ctx.clone(), stop.clone());
        std::thread::Builder::new()
            .name("verify".into())
            .spawn(move || {
                crate::analysis::give_way();
                for t in todo {
                    let Some(path) = t.id.path().filter(|_| !halt.load(Relaxed)) else {
                        return;
                    };
                    let checked = Checked {
                        id: t.id.clone(),
                        modified: t.modified,
                        size: t.size,
                        verdict: check(path),
                    };
                    if tx.send(checked).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            })
            .expect("start the verify thread");
        self.run = Some(Run {
            results,
            stop,
            done: total - left,
            total,
        });
        self.list_problems(lib);
    }

    pub fn cancel(&mut self) {
        if let Some(run) = self.run.take() {
            run.stop.store(true, Relaxed);
            // What was already checked is kept, so the next time starts after it.
            for checked in run.results.try_iter() {
                self.unsaved += 1;
                self.known.insert(checked.id.clone(), checked);
            }
        }
    }

    /// Collects the results. When the check ends, what the toast says.
    pub fn update(&mut self, lib: &Library) -> Option<String> {
        let run = self.run.as_mut()?;
        let mut changed = false;
        let ended = loop {
            match run.results.try_recv() {
                Ok(checked) => {
                    run.done += 1;
                    self.unsaved += 1;
                    self.known.insert(checked.id.clone(), checked);
                    changed = true;
                }
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        if changed {
            self.list_problems(lib);
        }
        if !ended {
            return None;
        }
        let total = self.run.take().map_or(0, |r| r.total);
        Some(match self.problems.len() {
            0 if total == 1 => "O arquivo está íntegro".into(),
            0 => format!("Todos os {total} arquivos estão íntegros"),
            1 => "1 arquivo com problema".into(),
            n => format!("{n} arquivos com problema"),
        })
    }

    pub fn list_problems(&mut self, lib: &Library) {
        let mut list: Vec<(PathBuf, String)> = (lib.tracks.iter())
            .filter_map(|t| {
                let problem = self.known.get(&t.id)?.verdict.problem()?;
                Some((t.id.path()?.to_path_buf(), problem))
            })
            .collect();
        list.sort();
        self.problems = list;
    }

    /// Every 50 files and at the end.
    pub fn save(&self) -> Option<Saved> {
        let due = self.unsaved >= 50 || (self.unsaved > 0 && self.run.is_none());
        due.then(|| Saved {
            version: VERSION,
            files: self.known.values().cloned().collect(),
        })
    }

    pub fn saved(&mut self) {
        self.unsaved = 0;
    }
}

impl Drop for Verifier {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::decode::tests::{ffmpeg, noise, temp, write_wav};
    use std::time::Instant;

    /// A FLAC made by ffmpeg, which signs it. `None` without ffmpeg.
    pub(crate) fn flac(name: &str, bits: u32) -> Option<PathBuf> {
        let (wav, flac) = (temp(&format!("{name}.wav")), temp(&format!("{name}.flac")));
        write_wav(&wav, &noise(2 * 44_100 * 4, bits), 44_100, 2, bits as u16);
        let fmt = if bits == 16 { "s16" } else { "s32" };
        let args = ["-i", wav.to_str()?, "-sample_fmt", fmt, flac.to_str()?];
        ffmpeg(&args).then_some(flac)
    }

    /// The signature sits after "fLaC", the block header and 18 bytes of STREAMINFO.
    fn sign(path: &Path, md5: [u8; 16]) {
        let mut bytes = std::fs::read(path).unwrap();
        bytes[26..42].copy_from_slice(&md5);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_flac_as_it_was_encoded_is_intact() {
        for bits in [16, 24] {
            let Some(path) = flac(&format!("intact{bits}"), bits) else {
                return;
            };
            assert_eq!(check(&path), Verdict::Intact, "{bits}-bit");
        }
    }

    #[test]
    fn flipped_bytes_in_the_audio_are_found() {
        let Some(path) = flac("flipped", 16) else {
            return;
        };
        let mut bytes = std::fs::read(&path).unwrap();
        let middle = bytes.len() / 2;
        for b in &mut bytes[middle..middle + 4] {
            *b ^= 0x5a;
        }
        std::fs::write(&path, bytes).unwrap();
        let verdict = check(&path);
        assert!(
            matches!(verdict, Verdict::Mismatch | Verdict::Broken(_)),
            "{verdict:?}"
        );
    }

    #[test]
    fn audio_that_differs_from_its_signature_is_corrupt() {
        let Some(path) = flac("other", 24) else {
            return;
        };
        sign(&path, [7; 16]);
        assert_eq!(check(&path), Verdict::Mismatch);
    }

    #[test]
    fn a_cut_file_ends_before_it_should() {
        let Some(path) = flac("cut", 16) else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() * 6 / 10]).unwrap();
        assert_eq!(check(&path), Verdict::Short);
    }

    #[test]
    fn a_flac_without_signature_is_only_decoded() {
        let Some(path) = flac("unsigned", 16) else {
            return;
        };
        sign(&path, [0; 16]);
        assert_eq!(check(&path), Verdict::Unsigned);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(check(&path), Verdict::Short);
    }

    #[test]
    fn the_reasons_read_plainly() {
        let at = Verdict::Broken(151.4).problem();
        assert_eq!(at.as_deref(), Some("Erro ao decodificar aos 2:31"));
        assert_eq!(Verdict::Unsigned.problem(), None);
    }

    fn track(path: &Path, size: u64) -> Track {
        Track {
            id: TrackId::local(path),
            modified: 5,
            size,
            ..Default::default()
        }
    }

    #[test]
    fn saved_results_spare_the_files_that_did_not_change() {
        let (a, b) = (Path::new("C:\\a.flac"), Path::new("C:\\b.flac"));
        let checked = |path, size| Checked {
            id: TrackId::local(path),
            modified: 5,
            size,
            verdict: Verdict::Mismatch,
        };
        let saved = Saved {
            version: VERSION,
            files: vec![checked(a, 10), checked(b, 10)],
        };
        let saved: Saved = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        let verifier = Verifier::new(saved);
        let lib = Library::new(vec![track(a, 10), track(b, 11)]);
        let todo: Vec<_> = to_check(&verifier.known, &lib)
            .iter()
            .map(|t| t.id.clone())
            .collect();
        assert_eq!(todo, [TrackId::local(b)]);
        let old = Saved {
            version: 0,
            files: vec![checked(a, 10)],
        };
        assert_eq!(to_check(&Verifier::new(old).known, &lib).len(), 2);
    }

    /// Times the check over SIXHZ_DEMO.
    #[test]
    #[ignore]
    fn verify_the_demo_library() {
        let Some(dir) = std::env::var_os("SIXHZ_DEMO") else {
            return;
        };
        let (started, mut files, mut bytes, mut bad) = (Instant::now(), 0, 0u64, Vec::new());
        for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
            let path = entry.path();
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase());
            let audio = ["flac", "wav", "mp3", "m4a", "ogg", "aiff", "aif"];
            if !ext.is_some_and(|e| audio.contains(&e.as_str())) {
                continue;
            }
            files += 1;
            bytes += entry.metadata().map_or(0, |m| m.len());
            let verdict = check(path);
            if verdict.problem().is_some() {
                bad.push((path.to_path_buf(), verdict));
            }
        }
        let secs = started.elapsed().as_secs_f64();
        let mb = bytes as f64 / 1e6;
        println!(
            "{files} files, {mb:.0} MB in {secs:.1} s: {:.0} MB/s, problems {bad:?}",
            mb / secs
        );
    }
}
