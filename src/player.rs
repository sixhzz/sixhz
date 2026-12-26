//! Playback control. The interface talks to [`Player`]; a decoder thread reads ahead and an
//! output thread feeds the device, so neither a slow disk nor a slow frame interrupts the sound.

use crate::blend::Blend;
use crate::cast::{Cast, Device, Note};
use crate::decode::{PcmFormat, Source, guarded};
use crate::dsd::Way;
use crate::effect::{Effect, Warp};
use crate::eq::Equalizer;
use crate::library::Track;
use crate::listens::{Listen, Meter};
use crate::loudness::{self, Leveling, Table};
use crate::onward::Onward;
use crate::output::{self, Aim, SignalPath};
use crate::queue::{Entry, Queue, Repeat, SavedQueue};
use crate::room::Impulse;
use crate::shape::Shaping;
use crate::source::{Sources, TrackId};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// A piece of decoded audio on its way to the device.
pub struct Chunk {
    /// Grows with every play, skip or seek. Older chunks are dropped.
    pub generation: u64,
    pub uid: u64,
    /// How many tracks the decoder went through before this one, since the last command.
    pub turn: u32,
    pub format: PcmFormat,
    /// Frame in the track where `samples` begins.
    pub start: u64,
    pub samples: Vec<i32>,
    /// Amplitude that evens out the loudness of tracks, 1.0 when off.
    pub level: f64,
    /// Marks the end of the queue; carries no audio.
    pub end: bool,
    /// Another track is mixed into this one, so the samples are no longer those of a file.
    pub mixed: bool,
    /// Frames of the track in each frame of `samples`, 1.0 at its own speed.
    pub pace: f64,
}

#[derive(Clone, Copy)]
pub struct Status {
    pub uid: u64,
    pub frame: u64,
    pub rate: u32,
    pub turn: u32,
    /// See [`Chunk::pace`].
    pub pace: f64,
}

/// What the decoder chose to read after a track, which may already be waiting to be heard.
/// `to` is `None` for the end of the queue.
struct Link {
    turn: u32,
    from: u64,
    to: Option<u64>,
    /// `from` gave no sound, so it was skipped even if it should repeat.
    skipped: bool,
}

impl Link {
    fn holds(&self, queue: &Queue) -> bool {
        queue.follows(self.from, self.skipped) == self.to
    }
}

#[derive(Default)]
struct State {
    /// Queue entry being heard.
    playing: Option<u64>,
    /// What was read ahead since the last command, from the track being heard on.
    links: Vec<Link>,
    position: f64,
    path: Option<SignalPath>,
    error: Option<String>,
    device: Option<String>,
    exclusive: bool,
    /// The rate exclusive mode plays at, `None` for each file's own.
    out_rate: Aim,
    /// How DSD goes to the DAC, whether it is made as loud as other music when it is converted,
    /// and the ways the output in use turned out not to take.
    dsd: Way,
    dsd_level: bool,
    dsd_refused: Vec<Way>,
    equalizer: Equalizer,
    /// The correction of the room or the headphones.
    room: Option<Arc<Impulse>>,
    /// The speed and the reverb.
    effect: Effect,
    shaping: Shaping,
    /// The equalizer of each output that has its own, by a name of the output, while that is
    /// wanted, and the output that plays.
    own: Option<HashMap<String, Equalizer>>,
    heard_on: String,
    leveling: Leveling,
    gains: Table,
    /// The gain in dB given to the latest queue entries the decoder opened.
    levels: Vec<(u64, f64)>,
    meter: Meter,
}

/// State shared by the interface and the two audio threads.
pub struct Shared {
    sources: Sources,
    pub queue: Mutex<Queue>,
    state: Mutex<State>,
    pub generation: AtomicU64,
    pub config_version: AtomicU64,
    pub equalizer_version: AtomicU64,
    pub paused: AtomicBool,
    pub quit: AtomicBool,
    /// Amplitude, as the bits of an `f64`.
    gain: AtomicU64,
    /// The same for a USB DAC driven directly, on Android, which has no other volume. Low until
    /// that of the DAC in use is known.
    direct_gain: AtomicU64,
    /// The most the listener lets the volume be on each output of Windows, by its id.
    limits: Mutex<HashMap<String, f32>>,
    /// The position of the volume of the system, where that is the one the listener uses.
    system: AtomicU32,
    /// The output that plays, or would, and its limit: a position of the volume, as an `f32`.
    plays_on: Mutex<String>,
    /// The volume of each ASIO driver that was used, by its id.
    asio: Mutex<HashMap<String, f32>>,
    limit: AtomicU32,
    /// The sleep timer turns the sound down until then; it stays silent until the next play.
    pub fade_end: Mutex<Option<Instant>>,
    /// What is left of the volume while someone talks in the voice chat, as the bits of an `f32`,
    /// and whether that is wanted at all.
    duck: AtomicU32,
    ducks: AtomicBool,
    /// The level of what goes to the device, for the meters.
    pub readout: crate::meter::Readout,
    /// Goes up each time another track starts, for the listening history.
    pub started: AtomicU64,
    /// Goes up each time the queue plays to its end, or to [`Queue::end_after`].
    pub ended: AtomicU64,
    /// Goes up when a sound device comes, goes or changes, and when the default one changes.
    pub devices: AtomicU64,
    /// Sleeps while paused, until [`Shared::wake`].
    output: OnceLock<Thread>,
    /// How long one track comes in over the end of another, in seconds. 0 is off.
    crossfade: AtomicU32,
    /// What plays after the end of the queue, when the listener wants the music to go on.
    onward: Mutex<Option<Arc<Onward>>>,
}

impl Shared {
    fn new(sources: Sources) -> Arc<Shared> {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        Arc::new(Shared {
            sources,
            queue: Mutex::new(Queue::new(seed)),
            state: Mutex::default(),
            generation: AtomicU64::new(0),
            config_version: AtomicU64::new(0),
            equalizer_version: AtomicU64::new(0),
            paused: AtomicBool::new(true),
            quit: AtomicBool::new(false),
            gain: AtomicU64::new(1f64.to_bits()),
            direct_gain: AtomicU64::new(0.2f64.powi(3).to_bits()),
            limits: Mutex::default(),
            system: AtomicU32::new(1f32.to_bits()),
            plays_on: Mutex::default(),
            asio: Mutex::default(),
            limit: AtomicU32::new(1f32.to_bits()),
            fade_end: Mutex::new(None),
            duck: AtomicU32::new(1f32.to_bits()),
            ducks: AtomicBool::new(false),
            readout: Default::default(),
            started: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            devices: AtomicU64::new(0),
            output: OnceLock::new(),
            crossfade: AtomicU32::new(0),
            onward: Mutex::default(),
        })
    }

    fn crossfade(&self) -> f64 {
        f64::from(self.crossfade.load(Relaxed))
    }

    /// True when `to` comes in over the end of `from`. The tracks of an album follow each other
    /// as they were recorded.
    fn blends(&self, from: u64, to: u64) -> bool {
        let queue = self.queue();
        let (Some(a), Some(b)) = (queue.get(from), queue.get(to)) else {
            return false;
        };
        from != to && (queue.shuffle || !loudness::album_in_order(&[&a.track, &b.track], 0))
    }

    /// Puts what comes next at the end of the queue when `last` is the end of it. The search for
    /// it does not hold the queue, which the output thread also needs.
    fn lengthen(&self, last: u64) {
        let onward = (self.onward.lock()).unwrap_or_else(|e| e.into_inner());
        let Some(onward) = onward.clone() else {
            return;
        };
        let ends = |queue: &Queue| {
            queue.index(last).is_some()
                && queue.end_after != Some(last)
                && queue.after(last).is_none()
        };
        let tracks: Vec<Arc<Track>> = {
            let queue = self.queue();
            if !ends(&queue) {
                return;
            }
            queue.entries.iter().map(|e| e.track.clone()).collect()
        };
        let next = onward(&tracks);
        let mut queue = self.queue();
        if !next.is_empty() && ends(&queue) {
            queue.append_auto(next);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Call after changing anything the output thread must react to while paused.
    pub fn wake(&self) {
        if let Some(thread) = self.output.get() {
            thread.unpark();
        }
    }

    fn resume(&self) {
        // After the sleep timer, the music comes back at its own volume.
        let mut fade = self.fade_end.lock().unwrap_or_else(|e| e.into_inner());
        if fade.is_some_and(|end| end <= Instant::now()) {
            *fade = None;
        }
        drop(fade);
        self.paused.store(false, Release);
        self.wake();
    }

    /// Never above the limit of the output that plays.
    pub fn gain(&self) -> f64 {
        let gain = f64::from_bits(self.gain.load(Relaxed));
        gain.min(f64::from(self.limit()).powi(3))
    }

    /// The highest position of the volume on the output that plays, 1.0 without a limit.
    pub fn limit(&self) -> f32 {
        f32::from_bits(self.limit.load(Relaxed))
    }

    /// The sound goes to the output `id` from now on: its limit is the one that counts.
    pub fn plays_on(&self, id: &str) {
        let limits = self.limits.lock().unwrap_or_else(|e| e.into_inner());
        let mut on = self.plays_on.lock().unwrap_or_else(|e| e.into_inner());
        if *on != id {
            *on = id.into();
            if id.starts_with(output::ASIO) {
                // Before anything goes out: the volume it had, or something low.
                let known = self.asio().get(id).copied().filter(|v| v.is_finite());
                let first = || (self.gain().cbrt() as f32).min(output::FIRST_DIRECT);
                self.set_direct_volume(known.unwrap_or_else(first));
            }
        }
        let limit = limits.get(id).copied().unwrap_or(1.0);
        self.limit.store(limit.to_bits(), Relaxed);
    }

    /// Never above the limit of the output that plays.
    pub fn direct_gain(&self) -> f64 {
        let gain = f64::from_bits(self.direct_gain.load(Relaxed));
        gain.min(f64::from(self.limit()).powi(3))
    }

    /// The ASIO driver that plays, or would, if the sound goes to one.
    pub fn on_asio(&self) -> Option<String> {
        let on = self.plays_on.lock().unwrap_or_else(|e| e.into_inner());
        on.starts_with(output::ASIO).then(|| on.clone())
    }

    fn asio(&self) -> MutexGuard<'_, HashMap<String, f32>> {
        self.asio.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `volume` is the position of the volume, as in [`Player::set_volume`].
    pub fn set_direct_volume(&self, volume: f32) {
        let gain = f64::from(volume.clamp(0.0, 1.0)).powi(3);
        self.direct_gain.store(gain.to_bits(), Relaxed);
    }

    #[cfg(test)]
    pub fn last_steps(&self, shaping: Shaping, gain: f64) {
        self.state().shaping = shaping;
        self.gain.store(gain.to_bits(), Relaxed);
        self.equalizer_version.fetch_add(1, AcqRel);
    }

    /// What the sleep timer leaves of the volume at `now`, 1.0 when it is not turning it down.
    pub fn fade(&self, now: Instant) -> f64 {
        let fade = *self.fade_end.lock().unwrap_or_else(|e| e.into_inner());
        fade.map_or(1.0, |end| {
            crate::sleep::fade_gain(end.saturating_duration_since(now))
        })
    }

    /// What the voice chat leaves of the volume, never more than all of it.
    pub fn duck(&self) -> f64 {
        f64::from(f32::from_bits(self.duck.load(Relaxed)).clamp(0.0, 1.0))
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn set_duck(&self, part: f32) {
        self.duck.store(part.to_bits(), Relaxed);
    }

    /// True when the volume may be turned down for the voice chat.
    pub fn ducks(&self) -> bool {
        self.ducks.load(Relaxed)
    }

    pub fn effect(&self) -> Effect {
        self.state().effect
    }

    pub fn fail(&self, message: String) {
        self.state().error = Some(message);
    }

    pub fn equalizer(&self) -> Equalizer {
        self.state().equalizer.clone()
    }

    pub fn room(&self) -> Option<Arc<Impulse>> {
        self.state().room.clone()
    }

    pub fn shaping(&self) -> Shaping {
        self.state().shaping.clone()
    }

    /// The position of the volume that is heard, with that of the system when the sound goes
    /// through it.
    pub fn heard_volume(&self, direct: bool) -> f32 {
        if direct {
            return self.direct_gain().cbrt() as f32;
        }
        self.gain().cbrt() as f32 * f32::from_bits(self.system.load(Relaxed))
    }

    /// True when the loudness of tracks is evened out, which changes the samples.
    pub fn leveled(&self) -> bool {
        self.state().leveling != Leveling::Off
    }

    /// The gain in dB for the entry that starts now, as the mode and the queue around it say.
    /// `dsd` is for DSD turned into PCM, which is recorded 6 dB lower than other music.
    fn level_db(&self, uid: u64, dsd: bool) -> f64 {
        let mut s = self.state();
        let queue = self.queue();
        let tracks: Vec<&Track> = queue.entries.iter().map(|e| &*e.track).collect();
        let Some(at) = queue.entries.iter().position(|e| e.uid == uid) else {
            return 0.0;
        };
        let in_order = !queue.shuffle && loudness::album_in_order(&tracks, at);
        let gains = s.gains.get(&tracks[at].id).copied();
        let mut db = loudness::choose(s.leveling, gains.as_ref(), in_order);
        if dsd && s.dsd_level && db == 0.0 {
            let known = gains.and_then(|g| g.album.or(g.track));
            let peak = known.and_then(|g| g.peak);
            db = loudness::Gain { db: 6.0, peak }.safe_db().max(0.0);
        }
        drop(queue);
        s.levels.retain(|l| l.0 != uid);
        s.levels.push((uid, db));
        let extra = s.levels.len().saturating_sub(8);
        s.levels.drain(..extra);
        db
    }

    pub fn output_config(&self) -> (Option<String>, bool) {
        let s = self.state();
        (s.device.clone(), s.exclusive)
    }

    pub fn out_rate(&self) -> Aim {
        self.state().out_rate
    }

    pub fn set_out_rate(&self, rate: impl Into<Aim>) {
        self.state().out_rate = rate.into();
    }

    pub fn set_path(&self, path: Option<SignalPath>) {
        self.state().path = path;
    }

    /// The way DSD goes out now. As it is only when nothing has to change the sound: the volume
    /// cannot be turned down in DSD, so with any other volume than the full one it becomes PCM,
    /// and the limits and low volumes that protect the listener always hold.
    pub fn dsd_way(&self) -> Way {
        let s = self.state();
        let direct = (s.device.as_ref()).is_some_and(|d| output::is_direct(d));
        let gain = if direct {
            self.direct_gain()
        } else {
            self.gain()
        };
        let untouched = gain == 1.0
            && !s.equalizer.changes_sound()
            && s.leveling == Leveling::Off
            && s.room.is_none()
            && !s.shaping.speakers.acts(true)
            && !s.effect.is_on()
            && !self.ducks()
            && self.crossfade() == 0.0;
        if !untouched || !(direct || s.exclusive) {
            return Way::Pcm;
        }
        let ways: &[Way] = match s.dsd {
            Way::Pcm => &[],
            Way::Dop => &[Way::Dop],
            Way::Native => &[Way::Native, Way::Dop],
        };
        let takes = |w: &&Way| !s.dsd_refused.contains(w);
        ways.iter().find(takes).copied().unwrap_or_default()
    }

    #[cfg(test)]
    pub fn choose_dsd(&self, way: Way) {
        self.state().dsd = way;
    }

    /// The output does not take DSD this way.
    pub fn refuse_dsd(&self, way: Way) {
        self.state().dsd_refused.push(way);
    }

    /// Another output may take what the last one did not.
    pub fn forget_refused(&self) {
        self.state().dsd_refused.clear();
    }

    pub fn set_status(&self, status: Status, generation: u64) {
        let mut s = self.state();
        // A seek may have happened while this block was being written.
        if generation != self.generation.load(Acquire) {
            return;
        }
        if s.playing != Some(status.uid) {
            s.playing = Some(status.uid);
            self.started.fetch_add(1, Relaxed);
        }
        s.links.retain(|l| l.turn >= status.turn);
        s.position = status.frame as f64 / status.rate as f64;
        let position = s.position;
        // Nothing takes these two locks the other way round.
        s.meter.advance(status.uid, generation, position, || {
            let track = self.queue().get(status.uid)?.track.clone();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            Some(Listen::new(&track, now))
        });
    }

    /// The queue played to its end, unless something was asked for after `generation`.
    pub fn finished(&self, generation: u64) {
        let mut s = self.state();
        // A click during the last moments of sound asks for more music.
        if self.generation.load(Acquire) != generation {
            return;
        }
        s.position = 0.0;
        s.meter.finish();
        s.links.clear();
        s.path = None;
        self.paused.store(true, Release);
        self.ended.fetch_add(1, AcqRel);
    }

    /// Stops with something the listener should know.
    pub fn halt(&self, message: String) {
        self.fail(message);
        self.paused.store(true, Release);
    }

    #[cfg(test)]
    pub fn shape(&self, equalizer: Equalizer) {
        self.state().equalizer = equalizer;
        self.equalizer_version.fetch_add(1, AcqRel);
    }

    #[cfg(test)]
    pub fn choose_output(&self, id: &str) {
        self.state().device = Some(id.into());
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<String> {
        self.state().error.clone()
    }

    /// True when what was read ahead is no longer what the queue says comes next.
    fn read_ahead_is_stale(&self, s: &State) -> bool {
        let queue = self.queue();
        s.links.iter().any(|l| !l.holds(&queue))
    }
}

pub struct Play {
    pub generation: u64,
    pub uid: u64,
    pub position: f64,
}

/// Starts playback: for the interface, and for the output thread after the sound was lost.
#[derive(Clone)]
pub struct Control {
    pub shared: Arc<Shared>,
    commands: Sender<Play>,
}

impl Control {
    fn start(&self, s: &mut State, uid: u64, position: f64) {
        if s.playing != Some(uid) {
            self.shared.started.fetch_add(1, Relaxed);
        }
        s.playing = Some(uid);
        s.position = position;
        s.links.clear();
        let generation = self.shared.generation.fetch_add(1, AcqRel) + 1;
        let _ = self.commands.send(Play {
            generation,
            uid,
            position,
        });
        self.shared.wake();
    }

    /// Reads again from what is being heard, unless something else was asked for after
    /// `generation`.
    pub fn restart(&self, generation: u64) {
        let mut s = self.shared.state();
        if self.shared.generation.load(Acquire) == generation
            && let Some(uid) = s.playing
        {
            let position = s.position;
            self.start(&mut s, uid, position);
        }
    }
}

#[cfg(test)]
pub fn test_control() -> (Control, Receiver<Play>) {
    let (commands, rx) = mpsc::channel();
    let shared = Shared::new(Sources::new(Vec::new()));
    (Control { shared, commands }, rx)
}

/// A player without its audio threads: what it would play arrives as [`Play`]s.
#[cfg(test)]
pub fn test_player() -> (Player, Receiver<Play>) {
    let (control, plays) = test_control();
    let player = Player {
        shared: control.shared.clone(),
        control,
        volume: 1.0,
        cast: Mutex::default(),
    };
    (player, plays)
}

#[cfg(test)]
impl Player {
    /// True when this PC would make sound.
    pub fn sounds_here(&self) -> bool {
        !self.shared.paused.load(Acquire)
    }

    pub fn set_position(&self, position: f64) {
        self.shared.state().position = position;
    }
}

pub struct Player {
    shared: Arc<Shared>,
    control: Control,
    volume: f32,
    /// The speaker on the network that plays instead of this device.
    cast: Mutex<Option<Arc<Cast>>>,
}

impl Player {
    pub fn new(sources: Sources) -> Player {
        let shared = Shared::new(sources);
        let (commands, rx) = mpsc::channel();
        // Chunks are about 100 ms long, so this reads three seconds ahead.
        let (tx, chunks) = mpsc::sync_channel(30);
        let s = shared.clone();
        std::thread::Builder::new()
            .name("decoder".into())
            .spawn(move || decoder(s, rx, tx))
            .expect("start the decoder thread");
        let control = Control {
            shared: shared.clone(),
            commands,
        };
        let c = control.clone();
        let output = std::thread::Builder::new()
            .name("output".into())
            .spawn(move || output::run(c, chunks))
            .expect("start the output thread");
        let _ = shared.output.set(output.thread().clone());
        Player {
            shared,
            control,
            volume: 1.0,
            cast: Mutex::default(),
        }
    }

    fn start(&self, uid: u64, position: f64) {
        let cast = self.speaker();
        let mut s = self.shared.state();
        let Some(cast) = cast else {
            return self.control.start(&mut s, uid, position);
        };
        if s.playing != Some(uid) {
            self.shared.started.fetch_add(1, Relaxed);
        }
        (s.playing, s.position) = (Some(uid), position);
        s.links.clear();
        // A jump is not listening.
        self.shared.generation.fetch_add(1, AcqRel);
        if let Some(entry) = self.shared.queue().get(uid) {
            cast.load(entry.track.clone(), position);
        }
    }

    fn speaker(&self) -> Option<Arc<Cast>> {
        (self.cast.lock().unwrap_or_else(|e| e.into_inner())).clone()
    }

    fn resume(&self) {
        match self.speaker() {
            Some(cast) => cast.play(),
            None => self.shared.resume(),
        }
    }

    /// If something else than what the queue now says was already read ahead, starts over from
    /// the current position so that the change is heard. That includes the end of the queue.
    fn queue_changed(&self) {
        // The speaker gets each track when the one before ends.
        if !self.is_playing() || self.speaker().is_some() {
            return;
        }
        let mut s = self.shared.state();
        if self.shared.read_ahead_is_stale(&s)
            && let Some(uid) = s.playing
        {
            let position = s.position;
            self.control.start(&mut s, uid, position);
        }
    }

    pub fn save(&self) -> SavedQueue {
        let (playing, position) = {
            let s = self.shared.state();
            (s.playing, s.position)
        };
        self.shared.queue().save(playing, position)
    }

    /// Puts a saved queue back, paused. Only for a player that has not played yet.
    pub fn restore(&self, saved: &SavedQueue, find: impl Fn(&TrackId) -> Option<Arc<Track>>) {
        let playing = self.shared.queue().restore(saved, find);
        if let Some((uid, position)) = playing {
            let mut s = self.shared.state();
            s.playing = Some(uid);
            s.position = position.max(0.0);
        }
    }

    /// Replaces the queue by one that another device was playing, and goes on from there, or waits
    /// there paused. False when none of its tracks is known here, and then nothing changes.
    pub fn take_over(
        &self,
        saved: &SavedQueue,
        find: impl Fn(&TrackId) -> Option<Arc<Track>>,
        play: bool,
    ) -> bool {
        if !saved.tracks.iter().any(|t| find(&t.0).is_some()) {
            return false;
        }
        self.pause();
        let start = {
            let mut queue = self.shared.queue();
            let at = queue.restore(saved, find);
            at.or_else(|| Some((queue.entries.first()?.uid, 0.0)))
        };
        let Some((uid, position)) = start else {
            return false;
        };
        let position = position.max(0.0);
        if play {
            self.start(uid, position);
            self.resume();
        } else {
            let mut s = self.shared.state();
            (s.playing, s.position) = (Some(uid), position);
            s.links.clear();
            // What is still on its way to the device belongs to the queue before.
            self.shared.generation.fetch_add(1, AcqRel);
        }
        true
    }

    /// Follows files that were moved. What is playing goes on: its file is already open.
    pub fn relink(&self, find: impl Fn(&TrackId) -> Option<Arc<Track>>) {
        for entry in &mut self.shared.queue().entries {
            if let Some(track) = find(&entry.track.id) {
                entry.track = track;
            }
        }
    }

    pub fn play(&self, tracks: Vec<Arc<Track>>, start: usize) {
        let first = self.shared.queue().replace(tracks, start);
        if let Some(uid) = first {
            self.start(uid, 0.0);
            self.resume();
        }
    }

    pub fn play_entry(&self, uid: u64) {
        self.start(uid, 0.0);
        self.resume();
    }

    pub fn enqueue(&self, tracks: Vec<Arc<Track>>) {
        let playing = self.shared.state().playing;
        let mut queue = self.shared.queue();
        queue.drop_auto(playing, &tracks);
        queue.append(playing, tracks);
        drop(queue);
        self.queue_changed();
    }

    /// Adds tracks the app chose to keep the music going.
    pub fn continue_with(&self, tracks: Vec<Arc<Track>>) {
        self.shared.queue().append_auto(tracks);
        self.queue_changed();
    }

    pub fn play_next(&self, tracks: Vec<Arc<Track>>) {
        let playing = self.shared.state().playing;
        let mut queue = self.shared.queue();
        queue.drop_auto(playing, &tracks);
        queue.insert_next(playing, tracks);
        drop(queue);
        self.queue_changed();
    }

    pub fn remove(&self, uid: u64) {
        if self.shared.state().playing != Some(uid) {
            self.shared.queue().remove(uid);
            self.queue_changed();
        }
    }

    pub fn clear_queue(&self) {
        let playing = self.shared.state().playing;
        self.shared.queue().clear_except(playing);
        self.queue_changed();
    }

    /// See [`Queue::move_entry`].
    pub fn move_entry(&self, uid: u64, to: usize) {
        self.shared.queue().move_entry(uid, to);
        self.queue_changed();
    }

    /// Brings back what was taken out of the queue since it had these entries.
    pub fn put_back(&self, before: &[Entry]) {
        self.shared.queue().put_back(before);
        self.queue_changed();
    }

    pub fn is_playing(&self) -> bool {
        match self.speaker() {
            Some(cast) => cast.playing(),
            None => !self.shared.paused.load(Acquire),
        }
    }

    pub fn toggle(&self) {
        if let Some(cast) = self.speaker() {
            if cast.playing() {
                return cast.pause();
            }
            if cast.loaded() {
                return cast.play();
            }
        }
        if self.is_playing() {
            self.shared.paused.store(true, Release);
            return;
        }
        let (playing, position) = {
            let s = self.shared.state();
            (s.playing, s.position)
        };
        let uid = playing.or_else(|| self.shared.queue().entries.first().map(|e| e.uid));
        if let Some(uid) = uid {
            // Pausing can release the device with audio still in it: pick up where it was heard.
            self.start(uid, position);
            self.resume();
        }
    }

    pub fn pause(&self) {
        match self.speaker() {
            Some(cast) => cast.pause(),
            None => self.shared.paused.store(true, Release),
        }
    }

    pub fn seek(&self, position: f64) {
        if let Some(cast) = self.speaker() {
            let mut s = self.shared.state();
            if s.playing.is_some() {
                s.position = position.max(0.0);
                self.shared.generation.fetch_add(1, AcqRel);
                cast.seek(s.position);
            }
            return;
        }
        let playing = self.shared.state().playing;
        if let Some(uid) = playing {
            self.start(uid, position.max(0.0));
        }
    }

    pub fn next(&self) {
        let playing = self.shared.state().playing;
        if let Some(uid) = playing {
            self.shared.lengthen(uid);
        }
        let next = playing.and_then(|u| self.shared.queue().skip_from(u));
        if let Some(uid) = next {
            self.start(uid, 0.0);
        }
    }

    pub fn previous(&self) {
        let (playing, position) = {
            let s = self.shared.state();
            (s.playing, s.position)
        };
        let Some(uid) = playing else { return };
        let before = self.shared.queue().before(uid);
        match before {
            Some(b) if position < 3.0 => self.start(b, 0.0),
            _ => self.start(uid, 0.0),
        }
    }

    /// The volume of what plays now: this PC's, or the speaker's.
    pub fn volume(&self) -> f32 {
        match self.speaker() {
            Some(cast) => cast.volume(),
            None if self.on_asio().is_some() => self.shared.direct_gain().cbrt() as f32,
            None => self.volume.min(self.shared.limit()),
        }
    }

    /// The most the volume may be on each output, by its id, as positions of the volume. What is
    /// heard now goes on as loud as it is, or softer, also when a limit is taken away.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn set_limits(&mut self, limits: HashMap<String, f32>) {
        let asio = self.on_asio();
        let before = self.shared.limit();
        let heard = self.volume.min(before);
        *(self.shared.limits.lock()).unwrap_or_else(|e| e.into_inner()) = limits;
        let on = self.shared.plays_on.lock();
        let on = on.unwrap_or_else(|e| e.into_inner()).clone();
        self.shared.plays_on(&on);
        if asio.is_some() {
            self.set_asio_volume(self.shared.direct_gain().cbrt().min(before.into()) as f32);
        } else {
            self.set_local_volume(heard);
        }
    }

    /// The ASIO driver that plays, or would, if the sound goes to one. Then the volume is one of
    /// its own, as nothing else is between the app and the DAC.
    pub fn on_asio(&self) -> Option<String> {
        self.shared.on_asio()
    }

    /// The volumes of the ASIO drivers that were used, by their ids. Set before the output is.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn set_asio_volumes(&self, volumes: HashMap<String, f32>) {
        *self.shared.asio() = volumes;
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn asio_volumes(&self) -> HashMap<String, f32> {
        self.shared.asio().clone()
    }

    fn set_asio_volume(&self, volume: f32) {
        if let Some(id) = self.on_asio() {
            let volume = volume.clamp(0.0, 1.0);
            self.shared.asio().insert(id, volume);
            self.shared.set_direct_volume(volume);
        }
    }

    /// Where the sound will go when something plays, so that the volume shown is already right.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn expect_output(&self, id: &str) {
        if !self.is_playing() || self.speaker().is_some() {
            self.shared.plays_on(id);
        }
    }

    /// The volume of this PC, which is saved.
    pub fn local_volume(&self) -> f32 {
        self.volume
    }

    /// `volume` is the slider position; hearing is roughly logarithmic, so the gain is its cube.
    pub fn set_volume(&mut self, volume: f32) {
        if self.set_speaker_volume(volume) {
            return;
        }
        let volume = volume.min(self.shared.limit());
        if self.on_asio().is_some() {
            self.set_asio_volume(volume);
        } else {
            self.set_local_volume(volume);
        }
    }

    /// Changes the volume of the speaker, if one plays.
    pub fn set_speaker_volume(&self, volume: f32) -> bool {
        let speaker = self.speaker();
        if let Some(cast) = &speaker {
            cast.set_volume(volume.clamp(0.0, 1.0));
        }
        speaker.is_some()
    }

    fn set_local_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        let gain = (self.volume as f64).powi(3);
        self.shared.gain.store(gain.to_bits(), Relaxed);
    }

    /// Turns the sound down until `end`, without touching the volume; `None` brings it back.
    pub fn fade_out(&self, end: Option<Instant>) {
        *self
            .shared
            .fade_end
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = end;
    }

    /// See [`Queue::end_after`]. Starts over if the next track was already read.
    pub fn set_end_after(&self, uid: Option<u64>) {
        let mut queue = self.shared.queue();
        if queue.end_after != uid {
            queue.end_after = uid;
            drop(queue);
            self.queue_changed();
        }
    }

    pub fn end_after(&self) -> Option<u64> {
        self.shared.queue().end_after
    }

    /// Changes whenever the queue stops by itself.
    pub fn ended(&self) -> u64 {
        self.shared.ended.load(Acquire)
    }

    /// Waits at the start of what comes after `uid`, so that "play" goes on from there, as
    /// after a restart.
    pub fn cue_after(&self, uid: u64) {
        if self.is_playing() || self.speaker().is_some() {
            return;
        }
        let next = self.shared.queue().after(uid);
        if let Some(next) = next {
            let mut s = self.shared.state();
            (s.playing, s.position) = (Some(next), 0.0);
        }
    }

    /// For how many seconds one track comes in over the end of another, 0 to join them as they
    /// are. Takes effect from the next track that is read.
    pub fn set_crossfade(&self, seconds: u8) {
        let seconds = seconds.min(crate::blend::MOST);
        self.shared.crossfade.store(seconds.into(), Relaxed);
    }

    /// The speed and the reverb. The music goes on from where it is.
    pub fn set_effect(&self, effect: Effect) {
        let effect = effect.sane();
        let mut s = self.shared.state();
        if s.effect == effect {
            return;
        }
        s.effect = effect;
        let playing = s.playing;
        let position = s.position;
        drop(s);
        // What was read ahead is as it was before.
        if self.speaker().is_none()
            && self.is_playing()
            && let Some(uid) = playing
        {
            self.start(uid, position);
        }
    }

    pub fn effect(&self) -> Effect {
        self.shared.effect()
    }

    /// Seconds of the track in each second of the clock. A speaker of the network plays the files
    /// by itself, at their own speed.
    pub fn pace(&self) -> f64 {
        match self.casting() {
            Some(_) => 1.0,
            None => self.effect().pace(),
        }
    }

    /// Whether the volume may go down for the voice chat. DSD must then become PCM.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn set_ducks(&self, on: bool) {
        if self.shared.ducks.swap(on, AcqRel) == on {
            return;
        }
        if !on {
            self.shared.set_duck(1.0);
        }
        if self.path().is_some_and(|p| p.source.dsd.is_some()) {
            self.reopen();
        }
    }

    /// For the thread that listens to the voice chat.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    /// See [`crate::onward::Guide`].
    pub fn set_onward(&self, onward: Option<Arc<Onward>>) {
        *(self.shared.onward.lock()).unwrap_or_else(|e| e.into_inner()) = onward;
        self.queue_changed();
    }

    /// Heard within a tenth of a second: it works on what is about to go to the device.
    pub fn set_equalizer(&self, equalizer: Equalizer) {
        self.shared.state().equalizer = equalizer;
        self.shared.equalizer_version.fetch_add(1, AcqRel);
    }

    /// What changes the sound besides what the equalizer page has, for the signal path.
    pub fn extras(&self) -> Vec<(&'static str, String)> {
        let s = self.shared.state();
        let mut all = s.effect.describe();
        if self.shared.duck() < 1.0 {
            all.push(("Modo jogo", "Mais baixo enquanto alguém fala".into()));
        }
        if let Some(room) = &s.room {
            all.push(("Correção de sala", room.name.clone()));
        }
        let direct = (s.path.as_ref())
            .is_some_and(|p| p.asio() || (p.exclusive && cfg!(target_os = "android")));
        let [bass, treble] = (s.shaping.loudness).gains(self.shared.heard_volume(direct));
        if bass >= 0.05 {
            let [bass, treble] = [bass, treble].map(|db| crate::eq::decimal(db.into(), 1));
            let text = format!("+{bass} dB no grave e +{treble} dB no agudo, pelo volume baixo");
            all.push(("Loudness", text));
        }
        let speakers = s.shaping.speakers;
        let wide = s.path.as_ref().is_some_and(|p| p.out_channels > 2);
        let surround = s.path.as_ref().is_some_and(|p| p.source.channels > 2);
        if speakers.aligns() && !surround {
            all.push(("Alinhamento", speakers.describe()));
        }
        if speakers.sub && wide && !surround {
            let text = format!("Os graves abaixo de {:.0} Hz vão para ele", speakers.hz);
            all.push(("Subwoofer", text));
        }
        let converted = s
            .path
            .as_ref()
            .is_some_and(|p| p.source.dsd == Some(Way::Pcm));
        let level = s.levels.iter().find(|l| Some(l.0) == s.playing);
        if converted
            && s.leveling == Leveling::Off
            && let Some((_, db)) = level.filter(|l| l.1 > 0.0)
        {
            let text = format!(
                "+{} dB, igual às outras músicas",
                crate::eq::decimal(*db, 1)
            );
            all.push(("Volume do DSD", text));
        }
        all
    }

    /// How DSD goes to the DAC, and whether it is made as loud as other music in PCM.
    pub fn set_dsd(&self, way: Way, level: bool) {
        let mut s = self.shared.state();
        if (s.dsd, s.dsd_level) == (way, level) {
            return;
        }
        (s.dsd, s.dsd_level) = (way, level);
        let plays = s.path.as_ref().is_some_and(|p| p.source.dsd.is_some());
        drop(s);
        if plays {
            self.reopen();
        }
    }

    pub fn shaping(&self) -> Shaping {
        self.shared.shaping()
    }

    /// The last steps of the sound. Only what needs another stream opens the device again.
    pub fn set_shaping(&self, shaping: Shaping) {
        let mut s = self.shared.state();
        let resampled = s.path.as_ref().is_some_and(SignalPath::resampled);
        let again = shaping.speakers.sub != s.shaping.speakers.sub
            || (shaping.cut != s.shaping.cut && resampled);
        s.shaping = shaping;
        drop(s);
        self.shared.equalizer_version.fetch_add(1, AcqRel);
        if again {
            self.reopen();
        }
    }

    /// The position of the volume of the system, where the sound goes through that one.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn set_system_volume(&self, position: f32) {
        self.shared
            .system
            .store(position.clamp(0.0, 1.0).to_bits(), Relaxed);
    }

    /// The equalizer of each output, by its name, or none when they all have the same.
    pub fn set_own_equalizers(&self, own: Option<HashMap<String, Equalizer>>) {
        self.shared.state().own = own;
    }

    /// The sound goes to the output of this name: its equalizer acts from now on, if it has one.
    pub fn heard_on(&self, output: &str) {
        let mut s = self.shared.state();
        if s.heard_on == output {
            return;
        }
        s.heard_on = output.into();
        let own = s.own.as_ref().and_then(|own| own.get(output)).cloned();
        if let Some(own) = own
            && own != s.equalizer
        {
            s.equalizer = own;
            drop(s);
            self.shared.equalizer_version.fetch_add(1, AcqRel);
        }
    }

    /// The name of the output that plays, or would, empty until it is known.
    pub fn heard_at(&self) -> String {
        self.shared.state().heard_on.clone()
    }

    /// Corrects the room with this impulse, or with none.
    pub fn set_room(&self, room: Option<Arc<Impulse>>) {
        let rate = self.path().map(|p| p.out_rate);
        if let (Some(room), Some(rate)) = (&room, rate) {
            // Here, so that the output thread finds it ready.
            room.prepare(rate);
        }
        self.shared.state().room = room;
        self.shared.equalizer_version.fetch_add(1, AcqRel);
    }

    pub fn set_output(&self, device: Option<String>, exclusive: bool) {
        {
            let mut s = self.shared.state();
            s.device = device;
            s.exclusive = exclusive;
        }
        self.reopen();
    }

    /// The output and the rate it was told to use.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn output(&self) -> (Option<String>, bool) {
        self.shared.output_config()
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn out_rate(&self) -> Aim {
        self.shared.out_rate()
    }

    /// For exclusive mode: [`Aim::Own`] plays each file at its own rate when the device takes it.
    pub fn set_out_rate(&self, rate: Aim) {
        self.shared.set_out_rate(rate);
        self.reopen();
    }

    /// Opens the device again with the new output settings, from where the music is.
    fn reopen(&self) {
        self.shared.forget_refused();
        self.shared.config_version.fetch_add(1, AcqRel);
        self.shared.wake();
        if self.is_playing() {
            let (playing, position) = {
                let s = self.shared.state();
                (s.playing, s.position)
            };
            if let Some(uid) = playing {
                self.start(uid, position);
            }
        }
    }

    pub fn current(&self) -> Option<Entry> {
        let uid = self.shared.state().playing?;
        self.shared.queue().get(uid).cloned()
    }

    pub fn position(&self) -> f64 {
        match self.speaker() {
            Some(cast) => cast.position(),
            None => self.shared.state().position,
        }
    }

    pub fn casting(&self) -> Option<Device> {
        self.speaker().map(|c| c.device.clone())
    }

    /// Goes on playing on a speaker, from where this device was, or the speaker before.
    pub fn cast_to(&self, cast: Cast) {
        let playing = self.is_playing();
        self.leave_cast(false);
        self.shared.paused.store(true, Release);
        *self.cast.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(cast));
        let (uid, position) = {
            let s = self.shared.state();
            (s.playing, s.position)
        };
        if let Some(uid) = uid {
            self.start(uid, position);
            if playing {
                self.resume();
            }
        }
    }

    /// Stops the speaker and goes on playing here, from where it was.
    pub fn stop_cast(&self) {
        self.leave_cast(true);
    }

    fn leave_cast(&self, go_on: bool) {
        let cast = (self.cast.lock().unwrap_or_else(|e| e.into_inner())).take();
        let Some(cast) = cast else { return };
        let (playing, position) = (cast.playing(), cast.position());
        drop(cast);
        let uid = {
            let mut s = self.shared.state();
            s.position = position;
            s.playing
        };
        if go_on
            && playing
            && let Some(uid) = uid
        {
            self.start(uid, position);
            self.shared.resume();
        }
    }

    /// Follows the speaker: counts what is heard, and goes to the next track when one ends.
    /// Returns what the listener must be told.
    pub fn update_cast(&self) -> Option<String> {
        let cast = self.speaker()?;
        let notes = cast.update();
        let uid = self.shared.state().playing;
        if let Some(uid) = uid
            && cast.playing()
        {
            // Milliseconds, as frames at a rate of 1000.
            let status = Status {
                uid,
                frame: (cast.position().max(0.0) * 1000.0) as u64,
                rate: 1000,
                turn: 0,
                pace: 1.0,
            };
            self.shared
                .set_status(status, self.shared.generation.load(Acquire));
        }
        let (name, browser) = (cast.device.name.clone(), cast.device.is_browser());
        drop(cast);
        for note in notes {
            match note {
                Note::Finished => self.cast_finished(),
                Note::Failed(text) => return Some(text),
                Note::Refused(text) => {
                    self.leave_cast(false);
                    return Some(text);
                }
                Note::Lost { .. } if browser => {
                    self.leave_cast(false);
                    return Some(format!(
                        "A música voltou do {name} para o PC e ficou pausada."
                    ));
                }
                Note::Lost { connected } => {
                    self.leave_cast(false);
                    return Some(if connected {
                        format!("A conexão com “{name}” caiu. A música foi pausada.")
                    } else {
                        format!(
                            "Não foi possível tocar em “{name}”. \
                             Os dois aparelhos precisam estar na mesma rede."
                        )
                    });
                }
            }
        }
        None
    }

    /// What comes next is chosen as when this PC plays: by the queue, with repeat and shuffle.
    fn cast_finished(&self) {
        let uid = self.shared.state().playing;
        self.shared.finished(self.shared.generation.load(Acquire));
        if let Some(uid) = uid {
            self.shared.lengthen(uid);
        }
        let next = uid.and_then(|u| self.shared.queue().follows(u, false));
        if let Some(next) = next {
            self.start(next, 0.0);
            self.resume();
        }
    }

    /// Takes effect from the next track, so that nothing jumps in the middle of one.
    pub fn set_leveling(&self, leveling: Leveling, gains: Table) {
        let mut s = self.shared.state();
        (s.leveling, s.gains) = (leveling, gains);
    }

    /// The gain in dB given to what is heard now, while the loudness is evened out.
    pub fn replay_gain(&self) -> Option<f64> {
        let s = self.shared.state();
        let playing = s.playing.filter(|_| s.leveling != Leveling::Off)?;
        s.levels.iter().find(|l| l.0 == playing).map(|l| l.1)
    }

    pub fn path(&self) -> Option<SignalPath> {
        self.shared.state().path.clone()
    }

    pub fn readout(&self) -> &crate::meter::Readout {
        &self.shared.readout
    }

    pub fn take_error(&self) -> Option<String> {
        self.shared.state().error.take()
    }

    /// What was heard since the last call. The current track is there once it ends.
    pub fn take_listens(&self) -> Vec<Listen> {
        self.shared.state().meter.take()
    }

    /// Ends the current listen, because the app is closing.
    pub fn finish_listen(&self) {
        self.shared.state().meter.finish();
    }

    pub fn has_queue(&self) -> bool {
        !self.shared.queue().entries.is_empty()
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.shared.queue().entries.clone()
    }

    pub fn repeat(&self) -> Repeat {
        self.shared.queue().repeat
    }

    pub fn set_repeat(&self, repeat: Repeat) {
        self.shared.queue().repeat = repeat;
        self.queue_changed();
    }

    pub fn shuffle(&self) -> bool {
        self.shared.queue().shuffle
    }

    pub fn set_shuffle(&self, on: bool) {
        let playing = self.shared.state().playing;
        self.shared.queue().set_shuffle(on, playing);
        self.queue_changed();
    }

    /// Changes whenever another track starts.
    pub fn started(&self) -> u64 {
        self.shared.started.load(Relaxed)
    }

    /// A sound device came, went or changed: the output thread looks at them again.
    #[cfg(target_os = "android")]
    pub fn devices_changed(&self) {
        self.shared.devices.fetch_add(1, AcqRel);
        self.shared.wake();
    }

    /// Changes whenever the sound devices change.
    pub fn devices(&self) -> u64 {
        self.shared.devices.load(Acquire)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.quit.store(true, Relaxed);
        self.shared.wake();
    }
}

struct Job {
    generation: u64,
    uid: u64,
    turn: u32,
    source: Source,
    level: f64,
    /// Some sound came from it, or it was opened at a later point and ends at once.
    heard: bool,
    /// How long the library says it is, 0 when that is not known.
    seconds: f64,
}

impl Job {
    /// For how long this track may share the sound with another, when `wanted` is asked for.
    fn overlap(&self, wanted: f64) -> f64 {
        if self.seconds > 0.0 {
            wanted.min(self.seconds / 2.0)
        } else {
            wanted
        }
    }
}

/// Where one track meets the next. Near its end a track is kept back, until it is known what it
/// is mixed with.
#[derive(Default)]
struct Seam {
    held: VecDeque<Chunk>,
    /// The end of the track before, until the first sound of this one.
    leaving: Vec<Chunk>,
    blend: Option<Blend>,
}

impl Seam {
    /// Takes the next piece of `job`, and puts in `out` what can be heard by now.
    fn push(&mut self, mut chunk: Chunk, job: &Job, wanted: f64, out: &mut VecDeque<Chunk>) {
        // DSD cannot be mixed.
        let wanted = if chunk.format.is_raw() { 0.0 } else { wanted };
        if !self.leaving.is_empty() {
            let tail = std::mem::take(&mut self.leaving);
            let (before, blend) = Blend::new(tail, &chunk, job.overlap(wanted));
            out.extend(before);
            self.blend = blend;
        }
        if let Some(blend) = &mut self.blend {
            blend.mix(&mut chunk);
            if blend.is_over() {
                self.blend = None;
            }
        }
        let overlap = job.overlap(wanted);
        // Where it ends in the track, and how much of the track the overlap takes.
        let begin = chunk.start as f64 / f64::from(chunk.format.rate);
        let (end, last) = (begin + chunk.seconds() * chunk.pace, overlap * chunk.pace);
        // Half a second more, for a length that is not exact.
        let near = overlap > 0.0 && job.seconds > 0.0 && end >= job.seconds - last - 0.5;
        if !near && self.held.is_empty() {
            return out.push_back(chunk);
        }
        self.held.push_back(chunk);
        let mut held: f64 = self.held.iter().map(Chunk::seconds).sum();
        while let Some(first) = self.held.front()
            && held - first.seconds() >= overlap
        {
            held -= first.seconds();
            out.extend(self.held.pop_front());
        }
    }

    /// The track ended. With `blends` its end waits for the first sound of the next one.
    fn end(&mut self, blends: bool, out: &mut VecDeque<Chunk>) {
        out.extend(self.leaving.drain(..));
        self.blend = None;
        if blends {
            self.leaving = std::mem::take(&mut self.held).into();
        } else {
            out.append(&mut self.held);
        }
    }
}

/// How long the decoder waits for room, at first and at most.
const SHORT: Duration = Duration::from_millis(2);
const LONG: Duration = Duration::from_secs(1);

fn decoder(shared: Arc<Shared>, commands: Receiver<Play>, chunks: SyncSender<Chunk>) {
    let mut run = Run::new(0);
    let mut job: Option<Job> = None;
    let mut pending: VecDeque<Chunk> = VecDeque::new();
    let mut seam = Seam::default();
    let mut block = Vec::new();
    let mut wait = SHORT;
    loop {
        // Take the newest command: when someone drags the seek bar only the last one matters.
        let idle = job.is_none() && pending.is_empty();
        let first = if idle {
            match commands.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            }
        } else if !pending.is_empty() {
            match commands.recv_timeout(wait) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            commands.try_recv().ok()
        };
        if let Some(first) = first {
            let play = std::iter::from_fn(|| commands.try_recv().ok())
                .last()
                .unwrap_or(first);
            pending.clear();
            seam = Seam::default();
            wait = SHORT;
            run = Run::new(play.generation);
            job = run.open(&shared, play.uid, play.position);
            if job.is_none() {
                pending.push_back(end_of_queue(play.generation));
            }
        }

        if pending.is_empty() {
            let Some(j) = &mut job else { continue };
            match guarded(|| read(j, &mut block)) {
                Ok(Some(chunk)) => {
                    j.heard = true;
                    let chunk = run.warp(&shared, chunk);
                    seam.push(chunk, j, shared.crossfade(), &mut pending);
                }
                ended => {
                    if let Err(e) = ended {
                        report(&shared, j.uid, &e);
                    }
                    let (uid, heard) = (j.uid, j.heard);
                    job = run
                        .next(&shared, uid, !heard)
                        .and_then(|n| run.open(&shared, n, 0.0));
                    let blends = job.as_ref().is_some_and(|n| shared.blends(uid, n.uid));
                    seam.end(blends, &mut pending);
                    if job.is_none() {
                        pending.push_back(end_of_queue(run.generation));
                    }
                }
            }
        }

        while let Some(chunk) = pending.pop_front() {
            match chunks.try_send(chunk) {
                Ok(()) => wait = SHORT,
                Err(TrySendError::Full(c)) => {
                    pending.push_front(c);
                    // Three seconds are ready. While paused that lasts, and resuming sends a command.
                    let paused = shared.paused.load(Acquire);
                    wait = (wait * 2).min(if paused { LONG } else { SHORT * 25 });
                    break;
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        if shared.quit.load(Relaxed) {
            return;
        }
    }
}

/// The decoder's way through the queue since the last command.
struct Run {
    generation: u64,
    turn: u32,
    /// Tracks in a row that gave no sound.
    silent: usize,
    /// It goes on from one track to the next, so that they stay joined.
    warp: Option<Warp>,
}

impl Run {
    fn new(generation: u64) -> Run {
        Run {
            generation,
            turn: 0,
            silent: 0,
            warp: None,
        }
    }

    /// Gives `chunk` the speed and the reverb that are wanted.
    fn warp(&mut self, shared: &Shared, mut chunk: Chunk) -> Chunk {
        let format = chunk.format;
        if format.is_raw() {
            return chunk;
        }
        let takes = |w: &Warp| w.takes(format.rate, format.channels);
        if !self.warp.as_ref().is_some_and(takes) {
            self.warp = Warp::new(shared.effect(), format.rate, format.channels);
        }
        if let Some(warp) = &mut self.warp {
            chunk.samples = warp.run(&chunk.samples);
            chunk.pace = warp.pace();
            chunk.mixed = true;
        }
        chunk
    }

    /// What to read after `from`, noted so that a change to the queue can be noticed. A `silent`
    /// track is skipped even when it should repeat, and a whole queue of them ends the music.
    fn next(&mut self, shared: &Shared, from: u64, silent: bool) -> Option<u64> {
        self.silent = if silent { self.silent + 1 } else { 0 };
        // Not after files that cannot be played: they would go on and on.
        if !silent {
            shared.lengthen(from);
        }
        let mut s = shared.state();
        let queue = shared.queue();
        let to = queue.follows(from, silent);
        let to = to.filter(|_| self.silent < queue.entries.len());
        if shared.generation.load(Acquire) == self.generation {
            s.links.push(Link {
                turn: self.turn,
                from,
                to,
                skipped: silent,
            });
        }
        self.turn += 1;
        to
    }

    /// Opens `uid`, or the first one after it that works.
    fn open(&mut self, shared: &Shared, uid: u64, position: f64) -> Option<Job> {
        let (mut uid, mut position) = (uid, position);
        loop {
            let track = shared.queue().get(uid)?.track.clone();
            let id = track.id.clone();
            match guarded(|| open_at(shared, &id, position)) {
                Ok((source, way)) => {
                    // Set once per track, so that the volume never jumps in the middle of one.
                    let dsd = source.is_dsd() && way == Way::Pcm;
                    let db = shared.level_db(uid, dsd);
                    return Some(Job {
                        generation: self.generation,
                        uid,
                        turn: self.turn,
                        source,
                        level: 10f64.powf(db / 20.0),
                        heard: position > 0.0,
                        seconds: track.seconds,
                    });
                }
                Err(e) => report(shared, uid, &e),
            }
            uid = self.next(shared, uid, true)?;
            position = 0.0;
        }
    }
}

/// A file that cannot go to `position` is played from its beginning.
fn open_at(shared: &Shared, id: &TrackId, position: f64) -> anyhow::Result<(Source, Way)> {
    let way = shared.dsd_way();
    let open = |position| {
        let media = shared.sources.open(id)?;
        Ok((Source::open_as(media, position, way)?, way))
    };
    match open(position) {
        Err(_) if position > 0.0 => open(0.0),
        opened => opened,
    }
}

fn end_of_queue(generation: u64) -> Chunk {
    Chunk {
        generation,
        uid: 0,
        turn: 0,
        format: PcmFormat {
            rate: 44_100,
            channels: 2,
            bits: None,
            dsd: None,
        },
        start: 0,
        samples: Vec::new(),
        level: 1.0,
        end: true,
        mixed: false,
        pace: 1.0,
    }
}

fn report(shared: &Shared, uid: u64, error: &anyhow::Error) {
    let title = shared.queue().get(uid).map(|e| e.track.title.clone());
    shared.fail(format!("“{}”: {error}", title.unwrap_or_default()));
}

/// Collects about 100 ms, so the channel length means the same for every codec.
fn read(job: &mut Job, block: &mut Vec<i32>) -> anyhow::Result<Option<Chunk>> {
    let start = job.source.position;
    let Some(format) = job.source.next(block)? else {
        return Ok(None);
    };
    let mut samples = std::mem::take(block);
    let target = format.rate as usize / 10 * format.channels as usize;
    while samples.len() < target {
        match job.source.next(block) {
            // A format change inside one file is rare enough to be treated as its end.
            Ok(Some(f)) if f == format => samples.extend_from_slice(block),
            // The next call reports the end or the error.
            _ => break,
        }
    }
    Ok(Some(Chunk {
        generation: job.generation,
        uid: job.uid,
        turn: job.turn,
        format,
        start,
        samples,
        level: job.level,
        end: false,
        mixed: false,
        pace: 1.0,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::{Explodes, noise, temp, write_wav};
    use crate::source::LocalFiles;
    use crate::source::tests::Memory;

    fn track(path: &std::path::Path) -> Arc<Track> {
        Arc::new(Track {
            id: TrackId::local(path),
            title: path.file_name().unwrap().to_string_lossy().into_owned(),
            ..Default::default()
        })
    }

    fn local() -> Sources {
        Sources::new(vec![Box::new(LocalFiles)])
    }

    /// A tone of a given level that the library knows the length of.
    fn steady(name: &str, rate: u32, seconds: u32, value: i32) -> Arc<Track> {
        let path = temp(name);
        let samples = vec![value; (rate * seconds) as usize * 2];
        write_wav(&path, &samples, rate, 2, 16);
        let mut track = (*track(&path)).clone();
        track.seconds = f64::from(seconds);
        Arc::new(track)
    }

    fn rest(chunks: &Receiver<Chunk>) -> Vec<Chunk> {
        std::iter::from_fn(|| Some(next(chunks)).filter(|c| !c.end)).collect()
    }

    #[test]
    fn a_track_comes_in_over_the_end_of_another() {
        let a = steady("fade-a.wav", 44_100, 5, 1 << 28);
        let b = steady("fade-b.wav", 48_000, 5, 1 << 28);
        let shared = Shared::new(local());
        shared.crossfade.store(2, Relaxed);
        let (shared, chunks) = decode_with(shared, vec![a, b], 0.0, Repeat::Off);
        let all = rest(&chunks);
        let uids: Vec<u64> = shared.queue().entries.iter().map(|e| e.uid).collect();
        let of = |uid: u64| all.iter().filter(move |c| c.uid == uid);
        let long = |uid| of(uid).map(Chunk::seconds).sum::<f64>();
        assert!((long(uids[0]) - 3.0).abs() < 0.001, "{}", long(uids[0]));
        assert!((long(uids[1]) - 5.0).abs() < 0.001);
        assert!(of(uids[0]).all(|c| !c.mixed));
        let mixed: f64 = of(uids[1]).filter(|c| c.mixed).map(Chunk::seconds).sum();
        assert!((1.99..2.2).contains(&mixed), "{mixed}");
        // Nothing is missing, and each piece follows the one before.
        for uid in uids {
            let mut at = 0;
            for c in of(uid) {
                assert_eq!(c.start, at);
                at += c.frames() as u64;
            }
        }
        // Never quieter than one of them alone.
        let least = all.iter().flat_map(|c| &c.samples).min().unwrap();
        assert!(*least > (1 << 28) - (1 << 20), "{least}");
    }

    #[test]
    fn an_album_is_not_mixed_and_without_crossfade_nothing_is() {
        let one = |n: u32| {
            let mut t = (*steady(&format!("album-{n}.wav"), 44_100, 3, 1 << 20)).clone();
            (t.album, t.number) = ("Disco".into(), n);
            Arc::new(t)
        };
        let album = vec![one(1), one(2)];
        for (seconds, tracks) in [
            (4, album.clone()),
            (0, vec![album[1].clone(), album[0].clone()]),
        ] {
            let shared = Shared::new(local());
            shared.crossfade.store(seconds, Relaxed);
            let chunks = decode_with(shared, tracks, 0.0, Repeat::Off).1;
            let all = rest(&chunks);
            assert!(all.iter().all(|c| !c.mixed));
            assert_eq!(all.iter().map(Chunk::frames).sum::<usize>(), 6 * 44_100);
        }
    }

    #[test]
    fn the_music_goes_on_after_the_queue_until_nothing_comes_next() {
        let [a, b] = [1, 2].map(|n| steady(&format!("on-{n}.wav"), 44_100, 1, 1 << 20));
        let shared = Shared::new(local());
        let then = b.clone();
        let onward = move |queue: &[Arc<Track>]| match queue.len() {
            1 => vec![then.clone()],
            _ => Vec::new(),
        };
        *shared.onward.lock().unwrap() = Some(Arc::new(onward));
        let (shared, chunks) = decode_with(shared, vec![a], 0.0, Repeat::Off);
        assert_eq!(
            rest(&chunks).iter().map(Chunk::frames).sum::<usize>(),
            2 * 44_100
        );
        let queue = shared.queue();
        assert_eq!(queue.entries.len(), 2);
        assert!(queue.entries[1].auto && queue.entries[1].track.id == b.id);
    }

    /// Runs the decoder thread alone, from the first track at `position`.
    fn decode(
        sources: Sources,
        tracks: Vec<Arc<Track>>,
        position: f64,
        repeat: Repeat,
    ) -> (Arc<Shared>, Receiver<Chunk>) {
        decode_with(Shared::new(sources), tracks, position, repeat)
    }

    fn decode_with(
        shared: Arc<Shared>,
        tracks: Vec<Arc<Track>>,
        position: f64,
        repeat: Repeat,
    ) -> (Arc<Shared>, Receiver<Chunk>) {
        let uid = shared.queue().replace(tracks, 0).unwrap();
        shared.queue().repeat = repeat;
        let (commands, rx) = mpsc::channel();
        let (tx, chunks) = mpsc::sync_channel(4);
        let s = shared.clone();
        std::thread::spawn(move || decoder(s, rx, tx));
        let generation = 0;
        let play = Play {
            generation,
            uid,
            position,
        };
        commands.send(play).unwrap();
        // The thread ends when the commands go away.
        std::mem::forget(commands);
        (shared, chunks)
    }

    fn next(chunks: &Receiver<Chunk>) -> Chunk {
        chunks.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    /// Everything up to the end of the queue.
    fn collect_from(
        sources: Sources,
        tracks: Vec<Arc<Track>>,
        position: f64,
    ) -> (Vec<i32>, Vec<u64>, Option<String>) {
        let (shared, chunks) = decode(sources, tracks, position, Repeat::Off);
        let (mut all, mut uids) = (Vec::new(), Vec::new());
        loop {
            let c = next(&chunks);
            if c.end {
                break;
            }
            if uids.last() != Some(&c.uid) {
                uids.push(c.uid);
            }
            all.extend_from_slice(&c.samples);
        }
        let error = shared.state().error.take();
        (all, uids, error)
    }

    fn collect(tracks: Vec<Arc<Track>>, position: f64) -> (Vec<i32>, Vec<u64>, Option<String>) {
        collect_from(local(), tracks, position)
    }

    #[test]
    fn tracks_join_without_a_gap() {
        let signal = noise(2 * 88_200, 24);
        // An odd split: neither part is a whole number of blocks.
        let (a, b) = signal.split_at(2 * 31_337);
        let (pa, pb) = (temp("gap-a.wav"), temp("gap-b.wav"));
        write_wav(&pa, a, 88_200, 2, 24);
        write_wav(&pb, b, 88_200, 2, 24);
        let (got, uids, error) = collect(vec![track(&pa), track(&pb)], 0.0);
        assert!(got == signal, "samples were lost or added between tracks");
        assert_eq!(uids.len(), 2);
        assert_eq!(error, None);
    }

    #[test]
    fn music_does_not_have_to_be_a_file() {
        let signal = noise(2 * 30_000, 24);
        let wav = temp("memory.wav");
        write_wav(&wav, &signal, 96_000, 2, 24);
        let sources = Sources::new(vec![
            Box::new(LocalFiles),
            Box::new(Memory(std::fs::read(&wav).unwrap())),
        ]);
        let remote = Arc::new(Track {
            id: TrackId::new("memory:1"),
            ..Default::default()
        });
        // One track from each source, back to back.
        let (got, uids, error) = collect_from(sources, vec![remote, track(&wav)], 0.0);
        assert!(got == [signal.clone(), signal].concat());
        assert_eq!((uids.len(), error), (2, None));
    }

    #[test]
    fn a_broken_file_is_skipped_and_reported() {
        let signal = noise(2 * 8_000, 16);
        let (bad, good) = (temp("bad.flac"), temp("good.wav"));
        std::fs::write(&bad, b"not audio").unwrap();
        write_wav(&good, &signal, 44_100, 2, 16);
        let (got, uids, error) = collect(vec![track(&bad), track(&good)], 0.0);
        assert!(got == signal);
        assert_eq!(uids.len(), 1);
        assert!(error.unwrap().contains("bad.flac"));
    }

    #[test]
    fn only_broken_files_end_the_queue() {
        let bad = temp("bad2.flac");
        std::fs::write(&bad, b"not audio").unwrap();
        let (got, _, error) = collect(vec![track(&bad), track(&bad)], 0.0);
        assert!(got.is_empty());
        assert!(error.is_some());
    }

    #[test]
    fn a_codec_that_panics_costs_only_its_track() {
        let signal = noise(2 * 8_000, 16);
        let good = temp("after-the-bomb.wav");
        write_wav(&good, &signal, 44_100, 2, 16);
        let sources = Sources::new(vec![Box::new(LocalFiles), Box::new(Explodes)]);
        let bomb = Arc::new(Track {
            id: TrackId::new("bomb:1"),
            title: "Bomba".into(),
            ..Default::default()
        });
        let (got, uids, error) = collect_from(sources, vec![bomb, track(&good)], 0.0);
        assert!(got == signal, "the good track did not play");
        assert_eq!(uids.len(), 1);
        assert!(error.unwrap().contains("Bomba"));
    }

    #[test]
    fn repeating_files_without_sound_ends_instead_of_spinning() {
        let empty = temp("empty.wav");
        write_wav(&empty, &[], 44_100, 2, 16);
        for repeat in [Repeat::One, Repeat::All] {
            let (_, chunks) = decode(local(), vec![track(&empty), track(&empty)], 0.0, repeat);
            assert!(next(&chunks).end, "{repeat:?}");
        }
    }

    #[test]
    fn a_start_after_the_end_is_the_end_of_the_track() {
        let (a, b) = (noise(2 * 4_000, 16), noise(2 * 6_000, 24));
        let (pa, pb) = (temp("end-a.wav"), temp("end-b.wav"));
        write_wav(&pa, &a, 44_100, 2, 16);
        write_wav(&pb, &b, 44_100, 2, 24);
        let (got, _, error) = collect(vec![track(&pa), track(&pb)], 30.0);
        assert!(got == b, "the next track did not follow");
        assert_eq!(error, None);
        // Repeating the track plays it again from the start.
        let (_, chunks) = decode(local(), vec![track(&pa), track(&pb)], 30.0, Repeat::One);
        let first = next(&chunks);
        assert_eq!((first.start, &first.samples[..8]), (0, &a[..8]));
    }

    #[test]
    fn only_a_change_to_what_was_read_ahead_starts_over() {
        // Two seconds each: the decoder cannot read far into the second one.
        let signal = noise(2 * 88_200, 16);
        let paths = ["ahead-a.wav", "ahead-b.wav", "ahead-c.wav"].map(temp);
        for p in &paths {
            write_wav(p, &signal, 44_100, 2, 16);
        }
        let tracks: Vec<_> = paths.iter().map(|p| track(p)).collect();
        let (shared, chunks) = decode(local(), tracks.clone(), 0.0, Repeat::Off);
        let a = next(&chunks).uid;
        while next(&chunks).uid == a {}
        // Being heard: the first. Read ahead: the second.
        let stale = || shared.read_ahead_is_stale(&shared.state());
        shared.state().playing = Some(a);
        assert!(!stale());
        shared.queue().append(Some(a), vec![tracks[0].clone()]);
        assert!(!stale(), "a track at the end changed nothing");
        shared.queue().insert_next(Some(a), vec![tracks[2].clone()]);
        assert!(stale(), "the inserted track would not play");
        let inserted = shared.queue().entries[1].uid;
        shared.queue().remove(inserted);
        assert!(!stale());
        shared.queue().repeat = Repeat::One;
        assert!(stale(), "repeating would not repeat");
        shared.queue().repeat = Repeat::Off;

        // At the end of the queue, the end itself was read ahead.
        while !next(&chunks).end {}
        let status = Status {
            uid: shared.queue().entries.last().unwrap().uid,
            frame: 0,
            rate: 44_100,
            turn: 3,
            pace: 1.0,
        };
        shared.set_status(status, 0);
        assert!(!stale());
        let last = status.uid;
        shared.queue().append(Some(last), vec![tracks[1].clone()]);
        assert!(stale(), "a track added in the last seconds would not play");
    }

    #[test]
    fn a_move_is_heard_when_it_changes_any_track_read_ahead() {
        let (control, plays) = test_control();
        let shared = control.shared.clone();
        let player = Player {
            shared: shared.clone(),
            control,
            volume: 1.0,
            cast: Mutex::default(),
        };
        let tracks = ["a", "b", "c", "d", "e"].map(|n| track(std::path::Path::new(n)));
        shared.queue().replace(tracks.into(), 0);
        let uid: Vec<u64> = shared.queue().entries.iter().map(|e| e.uid).collect();
        let link = |from: usize, to: usize| Link {
            turn: to as u32,
            from: uid[from],
            to: Some(uid[to]),
            skipped: false,
        };
        let read_ahead = |links| {
            let mut s = shared.state();
            s.playing = Some(uid[0]);
            s.links = links;
        };
        shared.paused.store(false, Release);
        // Read ahead: the second track and the third.
        read_ahead(vec![link(0, 1), link(1, 2)]);
        player.move_entry(uid[4], 2);
        assert!(plays.try_recv().is_ok(), "the moved track would not play");
        // Further on than what was read ahead, nothing has to start over.
        read_ahead(vec![link(0, 1), link(1, 4)]);
        player.move_entry(uid[3], 3);
        assert!(plays.try_recv().is_err());
    }

    #[test]
    fn the_speaker_plays_the_queue_from_where_the_pc_was_and_hands_it_back() {
        use crate::cast::tests::FakeSpeaker;
        use crate::cast_media::tests::{flac, server};
        let (control, plays) = test_control();
        let shared = control.shared.clone();
        let mut player = Player {
            shared: shared.clone(),
            control,
            volume: 1.0,
            cast: Mutex::default(),
        };
        let paths = ["cast-q-a.flac", "cast-q-b.flac"].map(temp);
        for p in &paths {
            std::fs::write(p, b"fLaC").unwrap();
        }
        let tracks = vec![flac(&paths[0], "Primeira"), flac(&paths[1], "Segunda")];
        player.play(tracks, 0);
        let first = player.current().unwrap().uid;
        shared.state().position = 42.0;
        while plays.try_recv().is_ok() {}

        let speaker = FakeSpeaker::start();
        player.cast_to(speaker.cast(server()));
        assert!(shared.paused.load(Acquire), "the PC went on playing");
        let load = speaker.expect("media LOAD");
        assert_eq!(load["currentTime"], 42.0);
        assert_eq!(load["autoplay"], true);
        assert_eq!(load["media"]["metadata"]["title"], "Primeira");
        player.set_volume(0.2);
        assert_eq!(
            player.local_volume(),
            1.0,
            "the speaker's volume replaced the PC's"
        );

        speaker.finish();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while player.current().unwrap().uid == first {
            assert_eq!(player.update_cast(), None);
            assert!(
                std::time::Instant::now() < until,
                "the queue did not move on"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let load = speaker.expect("media LOAD");
        assert_eq!(load["media"]["metadata"]["title"], "Segunda");
        assert_eq!(load["currentTime"], 0.0);
        assert!(player.is_playing());
        assert!(plays.try_recv().is_err(), "the PC played too");

        player.seek(30.0);
        speaker.expect("media SEEK");
        player.stop_cast();
        speaker.expect("receiver STOP");
        let play = plays
            .try_recv()
            .expect("the PC did not take the music back");
        assert!(play.position >= 30.0);
        assert!(!shared.paused.load(Acquire));
    }

    #[test]
    fn a_queue_from_another_device_goes_on_where_it_was() {
        let (player, plays) = test_player();
        let names = ["a", "b", "c", "d"];
        let all = names.map(|n| track(std::path::Path::new(n)));
        player.play(vec![all[3].clone()], 0);
        while plays.try_recv().is_ok() {}
        let find = |id: &TrackId| all.iter().find(|t| t.id == *id).cloned();
        // Shuffled there: the order in which it plays, with the places from before.
        let saved = SavedQueue {
            tracks: vec![
                (all[2].id.clone(), 2),
                (TrackId::new("unknown"), 3),
                (all[0].id.clone(), 0),
                (all[1].id.clone(), 1),
            ],
            current: Some(2),
            position: 61.5,
            shuffle: true,
            repeat: Repeat::All,
            ..Default::default()
        };
        assert!(player.take_over(&saved, find, true));
        let play = plays.try_recv().expect("it did not play");
        assert_eq!(play.position, 61.5);
        assert!(player.is_playing());
        let titles = |p: &Player| -> Vec<String> {
            p.entries().iter().map(|e| e.track.title.clone()).collect()
        };
        assert_eq!(titles(&player), ["c", "a", "b"]);
        assert_eq!(player.current().unwrap().track.title, "a");
        assert_eq!(player.repeat(), Repeat::All);
        player.set_shuffle(false);
        assert_eq!(titles(&player), ["a", "b", "c"]);

        // Paused there, paused here.
        while plays.try_recv().is_ok() {}
        assert!(player.take_over(&saved, find, false));
        assert!(!player.is_playing() && plays.try_recv().is_err());
        assert_eq!(player.position(), 61.5);

        // Nothing known: what was here stays.
        let strange = SavedQueue {
            tracks: vec![(TrackId::new("unknown"), 0)],
            ..Default::default()
        };
        assert!(!player.take_over(&strange, find, true));
        assert_eq!(player.entries().len(), 3);
    }

    #[test]
    fn a_click_during_the_last_sound_is_not_lost() {
        let shared = Shared::new(local());
        shared.paused.store(false, Release);
        let old = shared.generation.fetch_add(1, AcqRel);
        shared.finished(old);
        assert!(!shared.paused.load(Acquire), "the new play was paused");
        shared.finished(old + 1);
        assert!(shared.paused.load(Acquire));
    }

    #[test]
    fn the_sleep_timer_stops_the_decoder_where_the_track_ends() {
        let (a, b) = (noise(2 * 5_000, 16), noise(2 * 7_000, 16));
        let (pa, pb) = (temp("sleep-a.wav"), temp("sleep-b.wav"));
        write_wav(&pa, &a, 44_100, 2, 16);
        write_wav(&pb, &b, 44_100, 2, 16);
        for repeat in [Repeat::Off, Repeat::One, Repeat::All] {
            let shared = Shared::new(local());
            let uid = shared
                .queue()
                .replace(vec![track(&pa), track(&pb)], 0)
                .unwrap();
            shared.queue().repeat = repeat;
            shared.queue().end_after = Some(uid);
            let (commands, rx) = mpsc::channel();
            let (tx, chunks) = mpsc::sync_channel(4);
            let s = shared.clone();
            std::thread::spawn(move || decoder(s, rx, tx));
            let play = Play {
                generation: 0,
                uid,
                position: 0.0,
            };
            commands.send(play).unwrap();
            let mut got = Vec::new();
            loop {
                let c = next(&chunks);
                if c.end {
                    break;
                }
                assert_eq!(c.uid, uid, "the next track was read, {repeat:?}");
                got.extend_from_slice(&c.samples);
            }
            assert!(got == a, "{repeat:?}");
            drop(commands);
        }
    }

    #[test]
    fn a_sleep_timer_set_after_the_next_track_was_read_starts_over() {
        let signal = noise(2 * 88_200, 16);
        let paths = ["sleep-ahead-a.wav", "sleep-ahead-b.wav"].map(temp);
        for p in &paths {
            write_wav(p, &signal, 44_100, 2, 16);
        }
        let tracks = paths.iter().map(|p| track(p)).collect();
        let (shared, chunks) = decode(local(), tracks, 0.0, Repeat::Off);
        let a = next(&chunks).uid;
        while next(&chunks).uid == a {}
        shared.state().playing = Some(a);
        let stale = || shared.read_ahead_is_stale(&shared.state());
        assert!(!stale());
        shared.queue().end_after = Some(a);
        assert!(stale(), "the next track would still be heard");
    }

    #[test]
    fn each_output_brings_its_own_equalizer() {
        let (player, _plays) = test_player();
        let with = |balance| Equalizer {
            balance,
            ..Equalizer::default()
        };
        player.set_equalizer(with(0.1));
        player.heard_on("fone");
        assert_eq!(player.shared.state().equalizer, with(0.1));
        player.set_own_equalizers(Some([("caixa".to_string(), with(-0.6))].into()));
        player.heard_on("caixa");
        assert_eq!(player.shared.state().equalizer, with(-0.6));
        // One that was not seen before goes on with the sound of now.
        player.heard_on("outra");
        assert_eq!(player.shared.state().equalizer, with(-0.6));
        assert_eq!(player.heard_at(), "outra");
    }

    #[test]
    fn the_volume_never_goes_above_the_limit_of_the_output_that_plays() {
        let (mut player, _plays) = test_player();
        let limits = |part: f32| HashMap::from([("fone".to_string(), part)]);
        player.set_volume(0.8);
        player.set_limits(limits(0.5));
        assert_eq!(player.volume(), 0.8, "the speakers have no limit");
        player.expect_output("fone");
        assert_eq!(player.volume(), 0.5);
        assert_eq!(player.shared.gain(), 0.125);
        // From the slider, the keys or the phone, all come through here.
        player.set_volume(1.0);
        assert_eq!((player.volume(), player.shared.gain()), (0.5, 0.125));
        // Another output without a limit, and back.
        player.shared.plays_on("caixas");
        player.set_volume(0.9);
        assert_eq!(player.volume(), 0.9);
        player.shared.plays_on("fone");
        assert_eq!(player.volume(), 0.5);
        // Taking the limit away does not make it louder by itself.
        player.set_limits(HashMap::new());
        assert_eq!(player.volume(), 0.5);
        player.set_volume(1.0);
        assert_eq!(player.volume(), 1.0);
    }

    #[test]
    fn an_asio_driver_has_a_volume_of_its_own_that_begins_low() {
        let (mut player, _plays) = test_player();
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-4, "{a} is not {b}");
        player.set_volume(1.0);
        player.shared.plays_on("asio:a");
        near(player.volume(), 0.2);
        assert!(player.shared.direct_gain() < 0.0081);
        player.set_volume(0.6);
        near(player.volume(), 0.6);
        assert_eq!(player.local_volume(), 1.0, "the volume of Windows changed");
        // Another driver begins low again, and each keeps its own.
        player.shared.plays_on("asio:b");
        near(player.volume(), 0.2);
        player.shared.plays_on("caixas");
        assert_eq!(player.volume(), 1.0);
        player.shared.plays_on("asio:a");
        near(player.volume(), 0.6);
        assert_eq!(
            player.asio_volumes().len(),
            1,
            "only what was chosen is kept"
        );
        // A limit holds here too, and taking it away does not make it louder.
        player.set_limits(HashMap::from([("asio:a".to_string(), 0.5)]));
        near(player.volume(), 0.5);
        player.set_volume(1.0);
        near(player.volume(), 0.5);
        player.set_limits(HashMap::new());
        near(player.volume(), 0.5);
        assert_eq!(player.local_volume(), 1.0);
        // Read from a damaged file, and softer than the beginning.
        player.set_asio_volumes(HashMap::from([("asio:c".to_string(), f32::NAN)]));
        player.shared.plays_on("caixas");
        player.set_volume(0.1);
        player.shared.plays_on("asio:c");
        near(player.volume(), 0.1);
    }

    #[test]
    fn the_queue_stopping_is_counted_and_a_fade_ends_at_the_next_play() {
        let shared = Shared::new(local());
        let generation = shared.generation.load(Acquire);
        shared.finished(generation + 1);
        assert_eq!(shared.ended.load(Acquire), 0, "an old end counted");
        shared.finished(generation);
        assert_eq!(shared.ended.load(Acquire), 1);

        let now = Instant::now();
        *shared.fade_end.lock().unwrap() = Some(now + Duration::from_secs(15));
        assert!((shared.fade(now) - 0.125).abs() < 1e-9);
        shared.resume();
        assert!(shared.fade(now) < 1.0, "playing on cut the fade short");
        *shared.fade_end.lock().unwrap() = Some(now);
        assert_eq!(shared.fade(Instant::now()), 0.0);
        shared.resume();
        assert_eq!(shared.fade(Instant::now()), 1.0);
        assert_eq!(shared.gain(), 1.0, "the volume changed");
    }
}
