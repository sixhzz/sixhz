//! Compares the album of a ripped CD with the rips of other people, in the AccurateRip database.
//! Only when the listener asks, and only the numbers that stand for the disc are sent.

use crate::decode::Source;
use crate::library::Track;
use crate::source::Sources;
use crate::theme::theme;
use crate::web;
use crate::widgets::bold;
use eframe::egui::{self, Context, Label, RichText, Ui};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};

const SECTOR: u64 = 588;
/// A rip may be moved by this many samples, when the CD is of another pressing or the drive reads
/// a little early or late. The database leaves as many out at both ends of the disc.
const SHIFT: i64 = 5 * 588 - 1;

/// Whether an album may be a rip of a CD.
pub fn is_cd(tracks: &[Arc<Track>]) -> bool {
    let lossless = |t: &Arc<Track>| matches!(&*t.codec, "FLAC" | "WAV" | "AIFF" | "ALAC");
    let cd = |t: &Arc<Track>| t.rate == 44_100 && t.bits == Some(16) && lossless(t);
    !tracks.is_empty() && tracks.iter().all(cd)
}

/// Where each track of a disc begins, in sectors, and where the last one ends.
struct Places {
    starts: Vec<u64>,
    end: u64,
}

impl Places {
    fn of(tracks: &[Arc<Track>]) -> Places {
        let mut at = (tracks[0].id.part()).map_or(0, |p| u64::from(p.start));
        let starts = tracks.iter().map(|t| {
            let start = at;
            at += (t.seconds * 75.0).round() as u64;
            start
        });
        let starts = starts.collect();
        Places { starts, end: at }
    }

    /// The three numbers the databases know a disc by.
    fn ids(&self) -> [u32; 3] {
        let list = || self.starts.iter().chain([&self.end]);
        let one: u64 = list().sum();
        let two: u64 = list().zip(1..).map(|(at, n)| at.max(&1) * n).sum();
        let digits = |n: u64| n.to_string().bytes().map(|b| u64::from(b - b'0')).sum();
        let seconds: u64 = (self.starts.iter())
            .map(|at| -> u64 { digits(at / 75 + 2) })
            .sum();
        let long = self.end / 75 - self.starts[0] / 75;
        let cddb = (seconds % 255) << 24 | long << 8 | self.starts.len() as u64;
        [one as u32, two as u32, cddb as u32]
    }

    fn address(&self) -> String {
        let [one, two, cddb] = self.ids();
        let part = |n: u32| one >> (4 * n) & 15;
        format!(
            "https://www.accuraterip.com/accuraterip/{:x}/{:x}/{:x}/dBAR-{:03}-{one:08x}-{two:08x}-{cddb:08x}.bin",
            part(0),
            part(1),
            part(2),
            self.starts.len()
        )
    }
}

/// How many rips gave each number, for each track.
type Known = Vec<HashMap<u32, u32>>;

fn read_known(mut bytes: &[u8], tracks: usize) -> Known {
    let mut known = vec![HashMap::new(); tracks];
    // Each pressing in turn: how many tracks, the numbers of the disc, then the tracks.
    while let Some((head, rest)) = bytes.split_at_checked(13) {
        let many = usize::from(head[0]);
        let Some((list, rest)) = rest.split_at_checked(many * 9) else {
            break;
        };
        bytes = rest;
        if many != tracks {
            continue;
        }
        for (entry, known) in list.as_chunks::<9>().0.iter().zip(&mut known) {
            let sum = u32::from_le_bytes([entry[1], entry[2], entry[3], entry[4]]);
            if sum != 0 {
                let rips = known.entry(sum).or_default();
                *rips = u32::max(*rips, entry[0].into());
            }
        }
    }
    known
}

/// What is needed of a track to know its sum at every shift: the sums of the disc up to each
/// sample around both of its ends.
struct Edges {
    /// The samples of the disc before it, and the first and last that count in it.
    before: i64,
    first: i64,
    last: i64,
    ends: [Vec<(u32, u32)>; 2],
    /// The newer kind of sum, which only counts without a shift.
    second: u32,
}

impl Edges {
    /// The first sample of the disc kept around an end.
    fn from(&self, end: usize) -> i64 {
        [self.before + self.first - 1, self.before + self.last][end] - SHIFT
    }

    fn sum(&self, shift: i64) -> u32 {
        let at = (shift + SHIFT) as usize;
        let (low, high) = (self.ends[0][at], self.ends[1][at]);
        let place = (self.before + shift) as u32;
        (high.1.wrapping_sub(low.1)).wrapping_sub(place.wrapping_mul(high.0.wrapping_sub(low.0)))
    }
}

/// The sums of a disc, fed with its samples in order.
struct Sums {
    tracks: Vec<Edges>,
    at: i64,
    plain: u32,
    by_place: u32,
}

impl Sums {
    fn new(places: &Places) -> Sums {
        let count = places.starts.len();
        let begin = places.starts[0];
        let ends = places.starts[1..].iter().chain([&places.end]);
        let tracks = (places.starts.iter().zip(ends).enumerate()).map(|(i, (start, end))| {
            let long = ((end - start) * SECTOR) as i64;
            Edges {
                before: ((start - begin) * SECTOR) as i64,
                first: if i == 0 { SHIFT + 1 } else { 1 },
                last: if i + 1 == count {
                    long - SHIFT - 1
                } else {
                    long
                },
                ends: [Vec::new(), Vec::new()],
                second: 0,
            }
        });
        let mut sums = Sums {
            tracks: tracks.collect(),
            at: 0,
            plain: 0,
            by_place: 0,
        };
        // Before the disc there is silence.
        for t in &mut sums.tracks {
            for end in 0..2 {
                let silent = (0.max(1 - t.from(end)) as usize).min(2 * SHIFT as usize + 1);
                t.ends[end].resize(silent, (0, 0));
            }
        }
        sums
    }

    /// Samples of the track `which`, left and right in one number.
    fn add(&mut self, which: usize, samples: &[u32]) {
        let (from, to) = (self.at + 1, self.at + samples.len() as i64);
        let near = |t: &Edges, end: usize| {
            let first = t.from(end);
            first <= to && first + 2 * SHIFT >= from
        };
        let mut watch: Vec<&mut Vec<(u32, u32)>> = Vec::new();
        let mut starts = Vec::new();
        let (before, first, last) = {
            let t = &self.tracks[which];
            (t.before, t.first, t.last)
        };
        let mut second = 0u32;
        for t in &mut self.tracks {
            let is_near = [near(t, 0), near(t, 1)];
            let from = [t.from(0), t.from(1)];
            for ((end, near), from) in t.ends.iter_mut().zip(is_near).zip(from) {
                if near {
                    watch.push(end);
                    starts.push(from);
                }
            }
        }
        for s in samples {
            self.at += 1;
            self.plain = self.plain.wrapping_add(*s);
            self.by_place = (self.by_place).wrapping_add(s.wrapping_mul(self.at as u32));
            let place = self.at - before;
            if (first..=last).contains(&place) {
                let product = u64::from(*s) * place as u64;
                second = second
                    .wrapping_add(product as u32)
                    .wrapping_add((product >> 32) as u32);
            }
            for (end, from) in watch.iter_mut().zip(&starts) {
                if (*from..=from + 2 * SHIFT).contains(&self.at) {
                    end.push((self.plain, self.by_place));
                }
            }
        }
        let t = &mut self.tracks[which];
        t.second = t.second.wrapping_add(second);
    }

    /// After the disc there is silence.
    fn end(&mut self) {
        for t in &mut self.tracks {
            for end in &mut t.ends {
                end.resize(2 * SHIFT as usize + 1, (self.plain, self.by_place));
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Outcome {
    /// The same as so many other rips, moved by so many samples.
    Same(u32, i64),
    Different,
    /// Nobody sent this track.
    Unknown,
}

fn compare(track: &Edges, known: &HashMap<u32, u32>) -> Outcome {
    if known.is_empty() {
        return Outcome::Unknown;
    }
    let straight = [known.get(&track.second), known.get(&track.sum(0))];
    if let Some(rips) = straight.into_iter().flatten().max() {
        return Outcome::Same(*rips, 0);
    }
    let shifted = (-SHIFT..=SHIFT).filter_map(|s| Some((*known.get(&track.sum(s))?, s)));
    (shifted.max()).map_or(Outcome::Different, |(rips, s)| Outcome::Same(rips, s))
}

/// Asks an address: the status and the answer, if there is one.
type Ask<'a> = dyn Fn(&str) -> Option<(u16, Vec<u8>)> + 'a;

/// Checks the tracks of one disc, in order.
fn check_disc(
    sources: &Sources,
    tracks: &[Arc<Track>],
    ask: &Ask<'_>,
    stop: &AtomicBool,
    done: &AtomicUsize,
) -> Result<Vec<Outcome>, String> {
    let missing = tracks.iter().zip(1..).any(|(t, n)| t.number != n);
    if missing || tracks.len() > 99 {
        return Err("O CD precisa estar completo: faltam faixas, ou o número delas".into());
    }
    let places = Places::of(tracks);
    if places.end - places.starts[0] < 20 * 75 {
        return Err("Curto demais para ser um CD".into());
    }
    let known = match ask(&places.address()) {
        Some((200, bytes)) => read_known(&bytes, tracks.len()),
        Some((404, _)) => {
            return Err(
                "O AccurateRip não tem este CD. Pode ser uma edição rara, ou as faixas não são \
                 as de um CD inteiro"
                    .into(),
            );
        }
        _ => return Err("O AccurateRip não respondeu. Veja a internet e tente de novo".into()),
    };
    let ends = places.starts[1..].iter().chain([&places.end]);
    let lengths: Vec<u64> = (places.starts.iter().zip(ends))
        .map(|(a, b)| (b - a) * SECTOR)
        .collect();
    let mut sums = Sums::new(&places);
    let (mut block, mut samples) = (Vec::new(), Vec::new());
    for (i, (track, length)) in tracks.iter().zip(lengths).enumerate() {
        let unread = |_| format!("“{}” não pôde ser lida", track.title);
        let media = sources.open(&track.id).map_err(unread)?;
        let mut source = Source::open(media, 0.0).map_err(unread)?;
        let mut count = 0;
        while let Some(format) = source.next(&mut block).map_err(unread)? {
            if stop.load(Relaxed) {
                return Err(String::new());
            }
            if format.channels != 2 {
                return Err("Um CD tem dois canais, e estas faixas não".into());
            }
            samples.clear();
            samples.extend((block.as_chunks::<2>().0.iter()).map(|[l, r]| {
                let (l, r) = ((*l >> 16) as u16, (*r >> 16) as u16);
                u32::from(r) << 16 | u32::from(l)
            }));
            count += samples.len() as u64;
            if count > length {
                break;
            }
            sums.add(i, &samples);
        }
        if count != length {
            return Err("As faixas não têm o tamanho exato das de um CD".into());
        }
        done.fetch_add(1, Relaxed);
    }
    sums.end();
    let all = sums.tracks.iter().zip(&known);
    Ok(all.map(|(t, k)| compare(t, k)).collect())
}

type Found = Result<Vec<Outcome>, String>;

/// The check of an album that is open.
pub struct Check {
    pub title: String,
    tracks: Vec<Arc<Track>>,
    /// Those of each disc, in order.
    coming: Receiver<Found>,
    found: Vec<Found>,
    discs: Vec<std::ops::Range<usize>>,
    done: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Drop for Check {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Check {
    pub fn start(ctx: &Context, sources: Sources, title: &str, tracks: &[Arc<Track>]) -> Check {
        let ask = |address: &str| web::request("GET", address, &[], None, 20);
        Check::start_with(ctx, sources, title, tracks, ask)
    }

    fn start_with(
        ctx: &Context,
        sources: Sources,
        title: &str,
        tracks: &[Arc<Track>],
        ask: impl Fn(&str) -> Option<(u16, Vec<u8>)> + Send + 'static,
    ) -> Check {
        let (tx, coming) = mpsc::channel();
        let (done, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let mut discs = Vec::new();
        let mut at = 0;
        for disc in tracks.chunk_by(|a, b| a.disc == b.disc) {
            discs.push(at..at + disc.len());
            at += disc.len();
        }
        let check = Check {
            title: title.into(),
            tracks: tracks.to_vec(),
            coming,
            found: Vec::new(),
            discs: discs.clone(),
            done: done.clone(),
            stop: stop.clone(),
        };
        let (ctx, tracks) = (ctx.clone(), tracks.to_vec());
        std::thread::spawn(move || {
            for disc in discs {
                let check = || check_disc(&sources, &tracks[disc.clone()], &ask, &stop, &done);
                let found = catch_unwind(AssertUnwindSafe(check));
                let found = found.unwrap_or_else(|_| Err("Uma faixa está danificada".into()));
                if stop.load(Relaxed) || tx.send(found).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        check
    }

    pub fn is_ready(&self) -> bool {
        self.found.len() == self.discs.len()
    }

    /// What was found so far, for a window or a sheet.
    pub fn show(&mut self, ui: &mut Ui) {
        self.found.extend(self.coming.try_iter());
        let many = self.discs.len();
        for (i, (disc, found)) in self.discs.iter().zip(&self.found).enumerate() {
            if many > 1 {
                ui.add_space(6.0);
                ui.label(RichText::new(format!("Disco {}", i + 1)).font(bold(14.0)));
            }
            match found {
                Err(why) => {
                    ui.add(Label::new(why).wrap());
                }
                Ok(all) => {
                    ui.add(Label::new(RichText::new(summary(all)).font(bold(14.0))).wrap());
                    ui.add_space(4.0);
                    for (track, outcome) in self.tracks[disc.clone()].iter().zip(all) {
                        let name = format!("{}. {}", track.number, track.title);
                        ui.add(Label::new(name).truncate());
                        let ink = match outcome {
                            Outcome::Different => theme().accent,
                            _ => theme().muted,
                        };
                        ui.add(Label::new(RichText::new(said(*outcome)).color(ink)).wrap());
                        ui.add_space(2.0);
                    }
                }
            }
        }
        if !self.is_ready() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0).color(theme().accent));
                let done = self.done.load(Relaxed).min(self.tracks.len());
                ui.label(format!("Lendo as faixas: {done} de {}", self.tracks.len()));
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(300));
        }
    }
}

fn summary(all: &[Outcome]) -> String {
    let same = (all.iter())
        .filter(|o| matches!(o, Outcome::Same(..)))
        .count();
    match same {
        n if n == all.len() => "Ripagem perfeita: todas as faixas conferem".into(),
        0 => "Nenhuma faixa confere com as ripagens conhecidas".into(),
        n => format!("{n} de {} faixas conferem", all.len()),
    }
}

fn said(outcome: Outcome) -> String {
    let others = |n: u32| match n {
        1 => "igual a 1 outra ripagem".to_string(),
        n => format!("igual a {n} outras ripagens"),
    };
    match outcome {
        Outcome::Same(n, 0) => format!("Confere, {}", others(n)),
        Outcome::Same(n, shift) => format!(
            "Confere, {}, com {} amostras de deslocamento",
            others(n),
            shift.abs()
        ),
        Outcome::Different => {
            "Diferente das ripagens conhecidas: pode ter erro, ou ser de outra prensagem".into()
        }
        Outcome::Unknown => "Ninguém enviou esta faixa ainda".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::{noise, temp, write_wav};
    use crate::source::{LocalFiles, TrackId};

    /// The sum as the database defines it, sample by sample.
    fn plain_sums(samples: &[u32], first: bool, last: bool) -> [u32; 2] {
        let (mut one, mut two) = (0u32, 0u32);
        for (s, i) in samples.iter().zip(1u64..) {
            let early = first && i < 2940;
            let late = last && i > samples.len() as u64 - 2940;
            if !early && !late {
                let p = u64::from(*s) * i;
                one = one.wrapping_add(p as u32);
                two = (two.wrapping_add(p as u32)).wrapping_add((p >> 32) as u32);
            }
        }
        [one, two]
    }

    #[test]
    fn a_rip_is_compared_with_the_others_also_when_it_is_shifted() {
        let sectors = [600usize, 500, 450];
        let total = sectors.iter().sum::<usize>() * 588;
        let music = noise(total * 2, 16);
        let one: Vec<u32> = (music.as_chunks::<2>().0.iter())
            .map(|[l, r]| ((*r >> 16) as u16 as u32) << 16 | (*l >> 16) as u16 as u32)
            .collect();
        let (mut tracks, mut known, mut at) = (Vec::new(), Vec::new(), 0);
        for (i, n) in sectors.iter().enumerate() {
            let path = temp(&format!("rip{i}.wav"));
            let part = at * 588..(at + n) * 588;
            write_wav(&path, &music[part.start * 2..part.end * 2], 44_100, 2, 16);
            let mut track = crate::library::read(&path).unwrap();
            track.number = i as u32 + 1;
            tracks.push(Arc::new(track));
            // The other people have the second one 100 samples later.
            let moved = if i == 1 { 100 } else { 0 };
            let there = &one[part.start + moved..part.end + moved];
            known.push(plain_sums(there, i == 0, i == 2));
            at += n;
        }
        assert!(is_cd(&tracks));
        let places = Places::of(&tracks);
        assert_eq!(
            (&places.starts[..], places.end),
            (&[0, 600, 1100][..], 1550)
        );
        let entry = |rips: u8, sum: u32| [&[rips][..], &sum.to_le_bytes(), &[0; 4]].concat();
        let mut answer = vec![3];
        answer.extend([0; 12]);
        // The newer sum, the older one moved, and one that is not this.
        answer.extend(entry(57, known[0][1]));
        answer.extend(entry(8, known[1][0]));
        answer.extend(entry(3, known[2][0] ^ 1));
        let sources = Sources::new(vec![Box::new(LocalFiles)]);
        let ask = |address: &str| {
            assert!(address.contains("/dBAR-003-"), "{address}");
            Some((200, answer.clone()))
        };
        let quiet = AtomicBool::new(false);
        let done = AtomicUsize::new(0);
        let found = check_disc(&sources, &tracks, &ask, &quiet, &done);
        let wanted = [
            Outcome::Same(57, 0),
            Outcome::Same(8, 100),
            Outcome::Different,
        ];
        assert_eq!(found.unwrap(), wanted);
        assert_eq!(summary(&wanted), "2 de 3 faixas conferem");

        // An unknown disc, and an album without one of its tracks.
        let none = check_disc(&sources, &tracks, &|_| Some((404, vec![])), &quiet, &done);
        assert!(none.unwrap_err().contains("não tem este CD"));
        let part = check_disc(&sources, &tracks[1..], &|_| None, &quiet, &done);
        assert!(part.unwrap_err().contains("completo"));
        let hi_res = Track {
            bits: Some(24),
            ..Track::clone(&tracks[0])
        };
        assert!(!is_cd(&[Arc::new(hi_res)]));
        assert!(
            TrackId::local(std::path::Path::new("C:/a.wav"))
                .part()
                .is_none()
        );
    }
}
