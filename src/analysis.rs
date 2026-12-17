//! The measures of the library: how each track sounds, its dynamic range, whether it is what it
//! says and, for leveling, its loudness. One thread at the lowest priority makes all of them, decoding each file once for
//! everything it still needs. It also reads what was measured before, so that opening the app
//! waits for none of it.

use crate::decode::{self, PcmFormat, Source};
use crate::library::{Library, Track};
use crate::source::{Sources, TrackId};
use crate::{dr, loudness, origin, sound};
use eframe::egui::Context;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What a track needs, one bit for each measure.
pub const SOUND: u8 = 1;
pub const DR: u8 = 2;
pub const LOUDNESS: u8 = 4;
pub const ORIGIN: u8 = 8;
/// How many of them each app keeps: the phone only levels the volume.
const USERS: usize = if cfg!(target_os = "android") { 1 } else { 4 };

/// The longest the window waits to show what was measured meanwhile.
const SHOW_AFTER: Duration = Duration::from_secs(2);

/// What the thread tells one measure.
pub enum News<T> {
    /// What was saved before, and whether its file must be left alone because it could not be read.
    Loaded(Vec<T>, bool),
    /// `None` for a file to try again another time.
    Measured(TrackId, Option<T>),
}

#[derive(Default)]
struct Queue {
    order: VecDeque<Arc<Track>>,
    /// Exactly the tracks in `order`, with what each needs.
    needs: HashMap<TrackId, u8>,
    /// Saved measures to read before anything else.
    load: u8,
    /// Asked for by the listener, who is waiting.
    urgent: HashSet<TrackId>,
    users: usize,
}

enum Job {
    Load(u8),
    Measure(Arc<Track>, u8, Pace),
}

/// The tracks waiting to be measured, shared with the thread.
#[derive(Default)]
pub struct Work {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl Work {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(&self, f: impl FnOnce(&mut Queue)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// What `kind` must measure, in this order, instead of what it asked before.
    fn ask(&self, kind: u8, tracks: Vec<Arc<Track>>) {
        self.change(|q| {
            q.needs.values_mut().for_each(|n| *n &= !kind);
            for t in tracks {
                match q.needs.get_mut(&t.id) {
                    Some(n) => *n |= kind,
                    None => {
                        q.needs.insert(t.id.clone(), kind);
                        q.order.push_back(t);
                    }
                }
            }
            let Queue { order, needs, .. } = q;
            order.retain(|t| needs.get(&t.id).is_some_and(|n| *n != 0));
            needs.retain(|_, n| *n != 0);
        });
    }

    /// This one is wanted now.
    fn hurry(&self, id: &TrackId) {
        self.change(|q| {
            if let Some(i) = q.order.iter().position(|t| t.id == *id)
                && let Some(track) = q.order.remove(i)
            {
                q.order.push_front(track);
                q.urgent.insert(id.clone());
            }
        });
    }

    fn next(&self) -> Option<Job> {
        let mut q = self.lock();
        loop {
            if q.users == 0 {
                return None;
            }
            if q.load != 0 {
                return Some(Job::Load(std::mem::take(&mut q.load)));
            }
            if let Some(track) = q.order.pop_front() {
                let needs = q.needs.remove(&track.id).unwrap_or(0);
                let urgent = q.urgent.remove(&track.id);
                return Some(Job::Measure(track, needs, Pace::new(urgent)));
            }
            q.urgent.clear();
            q = self.changed.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Keeps the measures to about half of one core, unless the listener is waiting for them.
pub struct Pace {
    since: Instant,
    urgent: bool,
}

impl Pace {
    pub fn new(urgent: bool) -> Pace {
        Pace {
            since: Instant::now(),
            urgent,
        }
    }

    /// Call after each packet: rests as long as it worked, now and then.
    pub fn packet(&mut self) {
        let worked = self.since.elapsed();
        if self.urgent || worked < Duration::from_millis(20) {
            std::thread::yield_now();
            return;
        }
        std::thread::sleep(worked);
        self.since = Instant::now();
    }
}

/// Where the thread sends what it found.
struct Senders {
    sounds: Sender<News<sound::Sound>>,
    dr: Sender<News<dr::Measured>>,
    loudness: Sender<News<loudness::Loudness>>,
    origin: Sender<News<origin::Looked>>,
}

pub struct Channels {
    pub sounds: Receiver<News<sound::Sound>>,
    pub dr: Receiver<News<dr::Measured>>,
    pub loudness: Receiver<News<loudness::Loudness>>,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub origin: Receiver<News<origin::Looked>>,
}

/// Starts the thread. `dir` holds the saved measures.
pub fn start(ctx: &Context, sources: Sources, dir: PathBuf) -> (Arc<Work>, Channels) {
    let work = Arc::new(Work::default());
    let (sounds, sounds_rx) = mpsc::channel();
    let (dr, dr_rx) = mpsc::channel();
    let (loudness, loudness_rx) = mpsc::channel();
    let (origin, origin_rx) = mpsc::channel();
    let out = Senders {
        sounds,
        dr,
        loudness,
        origin,
    };
    let (ctx, worker) = (ctx.clone(), work.clone());
    // Counted before the thread looks, so that it does not end before the measures are made.
    work.lock().users = USERS;
    std::thread::Builder::new()
        .name("measures".into())
        .spawn(move || {
            give_way();
            while let Some(job) = worker.next() {
                let urgent = match job {
                    Job::Load(kinds) => {
                        load(&dir, kinds, &out);
                        true
                    }
                    Job::Measure(track, needs, mut pace) => {
                        let urgent = pace.urgent;
                        measure(&sources, &track, needs, &out, &mut pace);
                        urgent
                    }
                };
                // Each new measure is no reason to draw the window again at once.
                let done = worker.lock().order.is_empty();
                match urgent || done {
                    true => ctx.request_repaint(),
                    false => ctx.request_repaint_after(SHOW_AFTER),
                }
            }
        })
        .expect("start the measures thread");
    let channels = Channels {
        sounds: sounds_rx,
        dr: dr_rx,
        loudness: loudness_rx,
        origin: origin_rx,
    };
    (work, channels)
}

fn load(dir: &std::path::Path, kinds: u8, out: &Senders) {
    if kinds & SOUND != 0 {
        let (saved, keep) = sound::read_saved(dir);
        let _ = out.sounds.send(News::Loaded(saved, keep));
    }
    if kinds & DR != 0 {
        let (saved, keep) = dr::read_saved(dir);
        let _ = out.dr.send(News::Loaded(saved, keep));
    }
    if kinds & LOUDNESS != 0 {
        let (saved, keep) = loudness::read_saved(dir);
        let _ = out.loudness.send(News::Loaded(saved, keep));
    }
    if kinds & ORIGIN != 0 {
        let (saved, keep) = origin::read_saved(dir);
        let _ = out.origin.send(News::Loaded(saved, keep));
    }
}

/// The meters that a file decoded whole goes through.
struct Ears {
    wants: u8,
    sound: Option<sound::Listener>,
    dr: Option<dr::Meter>,
    loudness: Option<loudness::Meter>,
    origin: Option<origin::Meter>,
}

impl Ears {
    fn add(&mut self, format: PcmFormat, block: &[i32], at: u64) {
        let (rate, channels) = (format.rate, format.channels);
        if self.wants & DR != 0 {
            let meter = self
                .dr
                .get_or_insert_with(|| dr::Meter::new(rate, channels));
            meter.add(block);
        }
        if self.wants & LOUDNESS != 0 {
            let meter = (self.loudness).get_or_insert_with(|| loudness::Meter::new(rate, channels));
            meter.add(block);
        }
        if self.wants & ORIGIN != 0 {
            let meter = (self.origin).get_or_insert_with(|| origin::Meter::new(rate, channels));
            meter.add(block);
        }
        if let Some(sound) = &mut self.sound {
            sound.add(format, block, at);
        }
    }
}

/// The whole file through `ears`. `Ok(None)` when it cannot be decoded; an error when it could
/// not be reached now.
fn decode_once(
    sources: &Sources,
    track: &Track,
    mut ears: Ears,
    pace: &mut Pace,
) -> anyhow::Result<Option<Ears>> {
    let mut source = match Source::open(sources.open(&track.id)?, 0.0) {
        Ok(source) => source,
        Err(e) if decode::is_unreachable(&e) => return Err(e),
        Err(_) => return Ok(None),
    };
    let (mut block, mut first, mut at) = (Vec::new(), None, 0);
    loop {
        let format = match source.next(&mut block) {
            Ok(Some(format)) => format,
            Err(e) if decode::is_unreachable(&e) => return Err(e),
            _ => break,
        };
        let shape = (format.rate, format.channels.max(1));
        // A format change inside one file is rare enough to be treated as its end.
        if *first.get_or_insert(shape) != shape {
            break;
        }
        ears.add(format, &block, at);
        at += (block.len() / usize::from(shape.1)) as u64;
        pace.packet();
    }
    Ok(Some(ears))
}

/// Everything `track` still needs, from one pass over the file when a whole one is needed.
fn measure(sources: &Sources, track: &Track, needs: u8, out: &Senders, pace: &mut Pace) {
    let id = || track.id.clone();
    // Streamed tracks would have to be fetched whole: they stay at 0 dB.
    let tags = (needs & LOUDNESS != 0).then(|| loudness::read_tags(track));
    let measure_loudness = matches!(tags, Some(Some(t)) if !t.has_track_gain());
    let mut wants = needs & (SOUND | DR | ORIGIN);
    if measure_loudness {
        wants |= LOUDNESS;
    }
    if wants & (DR | LOUDNESS | ORIGIN) != 0 {
        let ears = Ears {
            wants,
            sound: (wants & SOUND != 0).then(|| sound::Listener::new(track)),
            dr: None,
            loudness: None,
            origin: None,
        };
        let passed = catch_unwind(AssertUnwindSafe(|| decode_once(sources, track, ears, pace)));
        let ears = match passed {
            Ok(Err(_)) => {
                if wants & SOUND != 0 {
                    let _ = out.sounds.send(News::Measured(id(), None));
                }
                if wants & DR != 0 {
                    let _ = out.dr.send(News::Measured(id(), None));
                }
                if wants & ORIGIN != 0 {
                    let _ = out.origin.send(News::Measured(id(), None));
                }
                if needs & LOUDNESS != 0 {
                    let _ = out.loudness.send(News::Measured(id(), None));
                }
                return;
            }
            Ok(Ok(ears)) => ears,
            // A codec that panics on this file will do it again.
            Err(_) => None,
        };
        let (sound, dr, meter, origin) = match ears {
            Some(e) => {
                let sound = e.sound.and_then(sound::Listener::finish);
                (sound, e.dr, e.loudness, e.origin)
            }
            None => (None, None, None, None),
        };
        if wants & ORIGIN != 0 {
            let found = origin::found(track, origin);
            let _ = out.origin.send(News::Measured(id(), Some(found)));
        }
        if wants & SOUND != 0 {
            let _ = out
                .sounds
                .send(News::Measured(id(), Some(sound::found(track, sound))));
        }
        if wants & DR != 0 {
            let dr = dr.and_then(dr::Meter::finish);
            let _ = out
                .dr
                .send(News::Measured(id(), Some(dr::found(track, dr))));
        }
        if let Some(Some(tags)) = tags {
            let found = loudness::found(track, tags, meter.as_ref());
            let _ = out.loudness.send(News::Measured(id(), Some(found)));
        } else if needs & LOUDNESS != 0 {
            let _ = out.loudness.send(News::Measured(id(), None));
        }
        return;
    }
    if needs & SOUND != 0 {
        let found = sound::examine(sources, track, pace);
        let _ = out.sounds.send(News::Measured(id(), found));
    }
    if let Some(tags) = tags {
        let found = tags.map(|tags| loudness::found(track, tags, None));
        let _ = out.loudness.send(News::Measured(id(), found));
    }
}

/// Lets everything else on the PC go first, the disk included.
#[cfg(windows)]
pub(crate) fn give_way() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_IDLE,
    };
    // SAFETY: the handle stands for the calling thread and is always valid. Failing is harmless.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
    }
}

/// Lets everything else on the phone go first: the lowest priority Linux gives.
#[cfg(target_os = "android")]
pub(crate) fn give_way() {
    // SAFETY: with 0, Linux changes only the calling thread. Failing is harmless.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
}

/// Measuring reads all of a file: it is not brought over the network for that.
fn measures(track: &Track) -> bool {
    !track.id.is_server() && !track.id.is_streamed()
}

/// What one measure keeps of a file.
pub trait Entry: Clone {
    fn id(&self) -> &TrackId;
    fn set_id(&mut self, id: TrackId);
    /// The time and size of the file when it was measured.
    fn stamp(&self) -> (u64, u64);
}

/// The measures of one kind: what is known, what is still to be measured and what is not saved.
/// Until the saved ones are read, nothing is asked of the thread.
pub struct Kept<T: Entry> {
    kind: u8,
    work: Arc<Work>,
    news: Receiver<News<T>>,
    /// Which tracks this measure is for.
    wanted: fn(&Track) -> bool,
    /// How many new measures make it time to save.
    batch: usize,
    pub known: HashMap<TrackId, T>,
    /// Asked for and not measured yet.
    missing: HashSet<TrackId>,
    unsaved: usize,
    /// `None` until the saved measures are read; then whether their file must be left alone.
    loaded: Option<bool>,
    /// What to do once they are read.
    later: Option<Arc<Library>>,
    moves: Vec<HashMap<TrackId, TrackId>>,
    /// Goes up whenever what is known may have changed.
    pub version: u64,
    /// How many files were measured since the app opened.
    pub measured: u64,
}

impl<T: Entry> Kept<T> {
    pub fn new(
        kind: u8,
        (work, news): (Arc<Work>, Receiver<News<T>>),
        wanted: fn(&Track) -> bool,
        batch: usize,
    ) -> Kept<T> {
        Kept {
            kind,
            work,
            news,
            wanted,
            batch,
            known: HashMap::new(),
            missing: HashSet::new(),
            unsaved: 0,
            loaded: None,
            later: None,
            moves: Vec::new(),
            version: 1,
            measured: 0,
        }
    }

    /// Takes what was saved before, without the thread. Only tests need it.
    #[cfg(test)]
    pub fn take(&mut self, saved: Vec<T>) {
        self.known = saved.into_iter().map(|e| (e.id().clone(), e)).collect();
        self.loaded = Some(false);
    }

    /// What was measured in this file as it is now.
    pub fn get(&self, t: &Track) -> Option<&T> {
        let e = self.known.get(&t.id)?;
        (e.stamp() == (t.modified, t.size)).then_some(e)
    }

    /// Measures what is new or has changed in the library, and forgets what is gone.
    pub fn follow(&mut self, lib: &Arc<Library>) {
        if self.loaded.is_none() {
            if self.later.is_none() {
                self.work.change(|q| q.load |= self.kind);
            }
            self.later = Some(lib.clone());
            return;
        }
        self.known.retain(|id, _| lib.track(id).is_some());
        let wanted = self.wanted;
        let todo: Vec<Arc<Track>> = (lib.tracks.iter())
            .filter(|t| measures(t) && wanted(t) && self.get(t).is_none())
            .cloned()
            .collect();
        self.missing = todo.iter().map(|t| t.id.clone()).collect();
        self.work.ask(self.kind, todo);
        self.version += 1;
    }

    /// This one is wanted now.
    pub fn hurry(&self, id: &TrackId) {
        self.work.hurry(id);
    }

    /// How many tracks are still to be measured, all of them while the saved measures are read.
    pub fn missing(&self) -> usize {
        match (&self.loaded, &self.later) {
            (None, Some(lib)) => (lib.tracks.iter())
                .filter(|t| measures(t) && (self.wanted)(t))
                .count(),
            _ => self.missing.len(),
        }
    }

    pub fn is_missing(&self, id: &TrackId) -> bool {
        match self.loaded {
            None => self.later.is_some(),
            Some(_) => self.missing.contains(id),
        }
    }

    /// Collects what the thread sent. True when it is time to save.
    pub fn update(&mut self) -> bool {
        for news in self.news.try_iter().collect::<Vec<_>>() {
            match news {
                News::Loaded(saved, keep) => self.loaded_now(saved, keep),
                News::Measured(id, found) => {
                    self.missing.remove(&id);
                    if let Some(found) = found {
                        self.known.insert(id, found);
                        self.version += 1;
                        self.measured += 1;
                        self.unsaved += 1;
                    }
                }
            }
        }
        self.unsaved >= self.batch || (self.unsaved > 0 && self.missing.is_empty())
    }

    fn loaded_now(&mut self, saved: Vec<T>, keep: bool) {
        self.known = saved.into_iter().map(|e| (e.id().clone(), e)).collect();
        self.loaded = Some(keep);
        self.version += 1;
        for moved in std::mem::take(&mut self.moves) {
            self.relink(&moved);
        }
        if let Some(lib) = self.later.take() {
            self.follow(&lib);
        }
    }

    /// Everything to save, or nothing when it is saved already or must not be.
    pub fn save(&self) -> Option<Vec<T>> {
        let free = self.loaded == Some(false);
        (free && self.unsaved > 0).then(|| self.known.values().cloned().collect())
    }

    /// What [`Kept::save`] gave is on disk.
    pub fn saved(&mut self) {
        self.unsaved = 0;
    }

    /// Follows files that were moved, so they are not measured again. Call before `follow`.
    pub fn relink(&mut self, moved: &HashMap<TrackId, TrackId>) {
        if self.loaded.is_none() {
            self.moves.push(moved.clone());
            return;
        }
        for (old, new) in moved {
            if !self.known.contains_key(new)
                && let Some(mut found) = self.known.remove(old)
            {
                found.set_id(new.clone());
                self.known.insert(new.clone(), found);
                self.unsaved += 1;
            }
        }
    }
}

impl<T: Entry> Drop for Kept<T> {
    fn drop(&mut self) {
        // The last one to go ends the thread.
        self.work.change(|q| q.users = q.users.saturating_sub(1));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::source::LocalFiles;

    /// A thread for one measure, as if the others were already gone.
    pub fn one<T: Entry>(
        sources: Sources,
        pick: impl FnOnce(Channels) -> Receiver<News<T>>,
    ) -> (Arc<Work>, Receiver<News<T>>) {
        let dir = crate::decode::tests::temp("no saved measures");
        let (work, channels) = start(&Context::default(), sources, dir);
        work.lock().users = 1;
        (work, pick(channels))
    }

    fn track(name: &str) -> Arc<Track> {
        Arc::new(Track {
            id: TrackId::new(format!("C:/m/{name}.flac")),
            ..Default::default()
        })
    }

    #[test]
    fn each_file_is_listed_once_with_everything_it_needs() {
        let work = Work::default();
        work.lock().users = 1;
        let (a, b, c) = (track("a"), track("b"), track("c"));
        work.ask(SOUND, vec![a.clone(), b.clone()]);
        work.ask(DR, vec![b.clone(), c.clone()]);
        // Asking again replaces what that measure asked before.
        work.ask(SOUND, vec![b.clone()]);
        work.hurry(&c.id);
        let mut got = Vec::new();
        while !work.lock().order.is_empty() {
            match work.next() {
                Some(Job::Measure(t, needs, pace)) => got.push((t.id.clone(), needs, pace.urgent)),
                _ => panic!("not a measure"),
            }
        }
        assert_eq!(
            got,
            vec![(c.id.clone(), DR, true), (b.id.clone(), SOUND | DR, false)]
        );
    }

    #[test]
    fn saved_measures_are_read_before_anything_is_asked() {
        let (work, news) = one(Sources::new(vec![Box::new(LocalFiles)]), |c| c.dr);
        let mut kept: Kept<dr::Measured> = Kept::new(DR, (work, news), |_| true, 50);
        let lib = Arc::new(Library::new(vec![(*track("a")).clone()]));
        kept.follow(&lib);
        assert!(kept.is_missing(&track("a").id));
        assert_eq!(kept.missing(), 1);
        let start = Instant::now();
        while kept.loaded.is_none() {
            assert!(start.elapsed().as_secs() < 20, "nothing was read");
            kept.update();
            std::thread::sleep(Duration::from_millis(5));
        }
        // Nothing was saved there, so the file is free to be written and the track is asked for.
        assert_eq!(kept.loaded, Some(false));
        assert!(kept.later.is_none() && kept.missing.contains(&track("a").id));
    }

    #[test]
    fn the_pace_rests_as_long_as_it_worked_unless_someone_waits() {
        let mut pace = Pace::new(false);
        pace.since -= Duration::from_millis(30);
        let start = Instant::now();
        pace.packet();
        assert!(start.elapsed() >= Duration::from_millis(30));
        let mut urgent = Pace::new(true);
        urgent.since -= Duration::from_millis(30);
        let start = Instant::now();
        urgent.packet();
        assert!(start.elapsed() < Duration::from_millis(20));
    }
}
