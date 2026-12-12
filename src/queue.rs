//! The play queue. Entries have their own ids so the same track can be queued twice.

use crate::library::Track;
use crate::source::TrackId;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

/// The queue as it is kept between runs of the app.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedQueue {
    /// In playing order, each with its place before shuffling.
    pub tracks: Vec<(TrackId, u64)>,
    /// Index in `tracks` of the one that was playing.
    pub current: Option<usize>,
    pub position: f64,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// Indexes in `tracks` of the ones the app added by itself.
    pub auto: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone)]
pub struct Entry {
    pub uid: u64,
    /// Position before shuffling, so that turning shuffle off restores the order.
    ord: u64,
    pub track: Arc<Track>,
    /// Added by the app to keep the music going.
    pub auto: bool,
}

#[derive(Default)]
pub struct Queue {
    pub entries: Vec<Entry>,
    pub repeat: Repeat,
    pub shuffle: bool,
    /// The music stops when this entry ends, as at the end of the queue: the sleep timer.
    pub end_after: Option<u64>,
    next_uid: u64,
    rng: u64,
}

impl Entry {
    pub fn ord(&self) -> u64 {
        self.ord
    }
}

impl Queue {
    pub fn new(seed: u64) -> Self {
        Queue {
            rng: seed | 1,
            next_uid: 1,
            ..Default::default()
        }
    }

    fn random(&mut self, below: usize) -> usize {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % below as u64) as usize
    }

    fn entry(&mut self, track: Arc<Track>) -> Entry {
        let uid = self.next_uid;
        self.next_uid += 1;
        Entry {
            uid,
            ord: 0,
            track,
            auto: false,
        }
    }

    fn renumber(&mut self) {
        for (i, e) in self.entries.iter_mut().enumerate() {
            e.ord = i as u64;
        }
    }

    fn shuffle_from(&mut self, start: usize) {
        for i in (start + 1..self.entries.len()).rev() {
            let j = start + self.random(i - start + 1);
            self.entries.swap(i, j);
        }
    }

    /// Replaces the queue and returns the id of the entry to play first.
    pub fn replace(&mut self, tracks: Vec<Arc<Track>>, start: usize) -> Option<u64> {
        self.entries = tracks.into_iter().map(|t| self.entry(t)).collect();
        self.renumber();
        let uid = self.entries.get(start)?.uid;
        if self.shuffle {
            self.entries.swap(0, start);
            self.shuffle_from(1);
        }
        Some(uid)
    }

    pub fn save(&self, current: Option<u64>, position: f64) -> SavedQueue {
        SavedQueue {
            tracks: self
                .entries
                .iter()
                .map(|e| (e.track.id.clone(), e.ord))
                .collect(),
            current: current.and_then(|u| self.index(u)),
            position,
            shuffle: self.shuffle,
            repeat: self.repeat,
            auto: (0..self.entries.len())
                .filter(|&i| self.entries[i].auto)
                .collect(),
        }
    }

    /// Brings a saved queue back and returns what was playing and where. Tracks that `find` does
    /// not know any more are left out; if the current one is gone, the next one takes its place.
    pub fn restore(
        &mut self,
        saved: &SavedQueue,
        find: impl Fn(&TrackId) -> Option<Arc<Track>>,
    ) -> Option<(u64, f64)> {
        self.entries.clear();
        self.shuffle = saved.shuffle;
        self.repeat = saved.repeat;
        let mut playing = None;
        for (i, (id, ord)) in saved.tracks.iter().enumerate() {
            let Some(track) = find(id) else { continue };
            let mut e = self.entry(track);
            e.ord = *ord;
            e.auto = saved.auto.contains(&i);
            if playing.is_none() && saved.current.is_some_and(|c| i >= c) {
                let same = saved.current == Some(i);
                playing = Some((e.uid, if same { saved.position } else { 0.0 }));
            }
            self.entries.push(e);
        }
        playing
    }

    /// Adds what the listener asked for: at the end, but before what the app added by itself.
    pub fn append(&mut self, current: Option<u64>, tracks: Vec<Arc<Track>>) {
        let from = current.and_then(|u| self.index(u)).map_or(0, |i| i + 1);
        match self.entries[from..].iter().position(|e| e.auto) {
            Some(n) => {
                let before = (from + n).checked_sub(1).map(|i| self.entries[i].uid);
                self.insert_next(before, tracks);
            }
            None => self.push(tracks, false),
        }
    }

    /// The listener is adding these, so the app's own copies of them are not needed.
    pub fn drop_auto(&mut self, current: Option<u64>, tracks: &[Arc<Track>]) {
        let from = current.and_then(|u| self.index(u)).map_or(0, |i| i + 1);
        let mut i = 0;
        self.entries.retain(|e| {
            i += 1;
            i <= from || !e.auto || tracks.iter().all(|t| t.id != e.track.id)
        });
    }

    /// Adds what the app chose, at the very end.
    pub fn append_auto(&mut self, tracks: Vec<Arc<Track>>) {
        self.push(tracks, true);
    }

    fn push(&mut self, tracks: Vec<Arc<Track>>, auto: bool) {
        let base = self.entries.iter().map(|e| e.ord + 1).max().unwrap_or(0);
        for (i, t) in tracks.into_iter().enumerate() {
            let mut e = self.entry(t);
            e.ord = base + i as u64;
            e.auto = auto;
            self.entries.push(e);
        }
    }

    pub fn insert_next(&mut self, after: Option<u64>, tracks: Vec<Arc<Track>>) {
        let at = after.and_then(|u| self.index(u)).map_or(0, |i| i + 1);
        // Keep the unshuffled order meaningful: the new tracks follow the current one there too.
        let ord = if at == 0 {
            0
        } else {
            self.entries[at - 1].ord + 1
        };
        let n = tracks.len() as u64;
        for e in self.entries.iter_mut().filter(|e| e.ord >= ord) {
            e.ord += n;
        }
        for (i, t) in tracks.into_iter().enumerate() {
            let mut e = self.entry(t);
            e.ord = ord + i as u64;
            self.entries.insert(at + i, e);
        }
    }

    pub fn remove(&mut self, uid: u64) {
        self.entries.retain(|e| e.uid != uid);
    }

    /// Moves an entry so that it ends up at `to`. While shuffled only the playing order changes:
    /// turning shuffle off still restores the original one.
    pub fn move_entry(&mut self, uid: u64, to: usize) {
        let Some(from) = self.index(uid) else { return };
        let to = to.min(self.entries.len() - 1);
        if from == to {
            return;
        }
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        // What the app added comes last. A track of its own that now plays before one of the
        // listener's has been chosen by them too.
        if self.entries.get(to + 1).is_some_and(|e| !e.auto) {
            self.entries[to].auto = false;
        }
        if !self.entries[to].auto {
            let before = self.entries[..to].iter_mut().rev();
            before.take_while(|e| e.auto).for_each(|e| e.auto = false);
        }
        if !self.shuffle {
            self.renumber();
        }
    }

    /// Brings back what is missing compared to `before`, each behind the entry it used to follow.
    /// What was added or moved since then stays.
    pub fn put_back(&mut self, before: &[Entry]) {
        let present: HashSet<u64> = self.entries.iter().map(|e| e.uid).collect();
        let mut at = 0;
        for e in before {
            if !present.contains(&e.uid) {
                self.entries.insert(at, e.clone());
            } else if self.entries.get(at).is_none_or(|n| n.uid != e.uid) {
                at = self.index(e.uid).unwrap_or(at);
            }
            at += 1;
        }
        if !self.shuffle {
            self.renumber();
        }
    }

    /// Drops everything except the entry that is playing.
    pub fn clear_except(&mut self, keep: Option<u64>) {
        self.entries.retain(|e| Some(e.uid) == keep);
    }

    pub fn set_shuffle(&mut self, on: bool, current: Option<u64>) {
        if self.shuffle == on {
            return;
        }
        self.shuffle = on;
        if on {
            let start = match current.and_then(|u| self.index(u)) {
                Some(i) => {
                    let e = self.entries.remove(i);
                    self.entries.insert(0, e);
                    1
                }
                None => 0,
            };
            self.shuffle_from(start);
        } else {
            self.entries.sort_by_key(|e| e.ord);
        }
    }

    pub fn index(&self, uid: u64) -> Option<usize> {
        self.entries.iter().position(|e| e.uid == uid)
    }

    pub fn get(&self, uid: u64) -> Option<&Entry> {
        self.entries.iter().find(|e| e.uid == uid)
    }

    /// What plays when `uid` ends by itself.
    pub fn after(&self, uid: u64) -> Option<u64> {
        if self.repeat == Repeat::One && self.index(uid).is_some() {
            return Some(uid);
        }
        self.skip_from(uid)
    }

    /// What the decoder reads after `uid`: `skipped` when it gave no sound, so that it does not
    /// repeat. Nothing after [`Queue::end_after`].
    pub fn follows(&self, uid: u64, skipped: bool) -> Option<u64> {
        if self.end_after == Some(uid) {
            return None;
        }
        if skipped {
            self.skip_from(uid)
        } else {
            self.after(uid)
        }
    }

    /// What plays when the listener presses "next".
    pub fn skip_from(&self, uid: u64) -> Option<u64> {
        let i = self.index(uid)?;
        match self.entries.get(i + 1) {
            Some(e) => Some(e.uid),
            None if self.repeat != Repeat::Off => self.entries.first().map(|e| e.uid),
            None => None,
        }
    }

    pub fn before(&self, uid: u64) -> Option<u64> {
        let i = self.index(uid)?;
        if i > 0 {
            Some(self.entries[i - 1].uid)
        } else if self.repeat == Repeat::All {
            self.entries.last().map(|e| e.uid)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracks(n: usize) -> Vec<Arc<Track>> {
        (0..n)
            .map(|i| {
                Arc::new(Track {
                    title: format!("t{i}"),
                    ..Default::default()
                })
            })
            .collect()
    }

    fn titles(q: &Queue) -> Vec<String> {
        q.entries.iter().map(|e| e.track.title.clone()).collect()
    }

    #[test]
    fn plays_through_and_stops() {
        let mut q = Queue::new(7);
        let a = q.replace(tracks(3), 1).unwrap();
        let b = q.after(a).unwrap();
        assert_eq!(q.get(b).unwrap().track.title, "t2");
        assert_eq!(q.after(b), None);
        assert_eq!(q.get(q.before(a).unwrap()).unwrap().track.title, "t0");
    }

    #[test]
    fn repeat_modes() {
        let mut q = Queue::new(7);
        let a = q.replace(tracks(2), 1).unwrap();
        q.repeat = Repeat::All;
        assert_eq!(q.get(q.after(a).unwrap()).unwrap().track.title, "t0");
        q.repeat = Repeat::One;
        assert_eq!(q.after(a), Some(a));
        // "Next" still moves on while one track repeats.
        assert_ne!(q.skip_from(a), Some(a));
    }

    #[test]
    fn shuffle_keeps_current_first_and_restores_order() {
        let mut q = Queue::new(99);
        let cur = q.replace(tracks(20), 5).unwrap();
        let original = titles(&q);
        q.set_shuffle(true, Some(cur));
        assert_eq!(q.entries[0].uid, cur);
        assert_ne!(titles(&q), original);
        let mut sorted = titles(&q);
        let mut expected = original.clone();
        sorted.sort();
        expected.sort();
        assert_eq!(sorted, expected);
        q.set_shuffle(false, Some(cur));
        assert_eq!(titles(&q), original);
    }

    #[test]
    fn a_saved_queue_comes_back_the_same() {
        let all: Vec<Arc<Track>> = (0..12)
            .map(|i| {
                Arc::new(Track {
                    id: TrackId::new(format!("memory:{i}")),
                    title: format!("t{i}"),
                    ..Default::default()
                })
            })
            .collect();
        let mut q = Queue::new(5);
        let cur = q.replace(all.clone(), 4).unwrap();
        let original = titles(&q);
        q.set_shuffle(true, Some(cur));
        q.repeat = Repeat::All;
        let cur = q.skip_from(cur).unwrap();
        let text = serde_json::to_string(&q.save(Some(cur), 42.5)).unwrap();
        let saved: SavedQueue = serde_json::from_str(&text).unwrap();

        let find = |id: &TrackId| all.iter().find(|t| t.id == *id).cloned();
        let mut back = Queue::new(9);
        let (uid, position) = back.restore(&saved, find).unwrap();
        assert_eq!(titles(&back), titles(&q));
        assert_eq!(back.get(uid).unwrap().track, q.get(cur).unwrap().track);
        assert_eq!((position, back.repeat), (42.5, Repeat::All));
        back.set_shuffle(false, Some(uid));
        assert_eq!(titles(&back), original);

        // The current file was deleted: go on from the next one, at its beginning.
        let gone = q.get(cur).unwrap().track.id.clone();
        let next = q.get(q.skip_from(cur).unwrap()).unwrap().track.clone();
        let mut back = Queue::new(9);
        let (uid, position) = back
            .restore(&saved, |id| if *id == gone { None } else { find(id) })
            .unwrap();
        assert_eq!(back.get(uid).unwrap().track, next);
        assert_eq!((position, back.entries.len()), (0.0, 11));

        assert!(back.restore(&SavedQueue::default(), find).is_none());
    }

    #[test]
    fn what_the_listener_adds_goes_before_what_the_app_added() {
        let named = |name: &str| {
            vec![Arc::new(Track {
                id: TrackId::new(format!("memory:{name}")),
                title: name.into(),
                ..Default::default()
            })]
        };
        let mut q = Queue::new(7);
        let cur = q.replace(tracks(2), 0).unwrap();
        q.append_auto(named("auto 1"));
        q.append_auto(named("auto 2"));
        q.append(Some(cur), named("mine 1"));
        q.append(Some(cur), named("mine 2"));
        let all = ["t0", "t1", "mine 1", "mine 2", "auto 1", "auto 2"];
        assert_eq!(titles(&q), all);
        // While one of the app's plays, right after it.
        let auto = q.entries[4].uid;
        q.append(Some(auto), named("mine 3"));
        assert_eq!(titles(&q)[4..], ["auto 1", "mine 3", "auto 2"]);
        // Asking for one the app already had leaves it there once. What has played stays.
        let mut other = Queue::new(7);
        let cur = other.replace(named("a"), 0).unwrap();
        other.append_auto(named("b"));
        other.append_auto(named("c"));
        other.drop_auto(Some(cur), &named("c"));
        other.append(Some(cur), named("c"));
        assert_eq!(titles(&other), ["a", "c", "b"]);
        let b = other.entries[2].uid;
        other.drop_auto(Some(b), &named("b"));
        assert_eq!(other.entries.len(), 3);
        // It is still known after a restart.
        let saved = q.save(Some(auto), 0.0);
        assert_eq!(saved.auto, [4, 6]);
        let mut back = Queue::new(7);
        back.restore(&saved, |id| Some(named(id.as_str()).remove(0)));
        let autos: Vec<bool> = back.entries.iter().map(|e| e.auto).collect();
        assert_eq!(autos, [false, false, false, false, true, false, true]);
    }

    #[test]
    fn an_entry_moves_and_the_order_is_right_with_and_without_shuffle() {
        let mut q = Queue::new(7);
        let cur = q.replace(tracks(5), 0).unwrap();
        let uid = q.entries[3].uid;
        q.move_entry(uid, 1);
        let moved = ["t0", "t3", "t1", "t2", "t4"];
        assert_eq!(titles(&q), moved);
        assert_eq!(q.after(cur), Some(uid));
        // The new order is the one that shuffling comes back to.
        q.set_shuffle(true, Some(cur));
        q.set_shuffle(false, Some(cur));
        assert_eq!(titles(&q), moved);
        // Far past the end is the end, and an unknown entry changes nothing.
        q.move_entry(uid, 99);
        q.move_entry(12_345, 0);
        assert_eq!(titles(&q), ["t0", "t1", "t2", "t4", "t3"]);

        // While shuffled the move holds, also in the saved queue, until shuffle is turned off.
        q.set_shuffle(true, Some(cur));
        let uid = q.entries[4].uid;
        q.move_entry(uid, 1);
        assert_eq!(q.entries[1].uid, uid);
        let saved = q.save(Some(cur), 0.0);
        let mut ords: Vec<u64> = saved.tracks.iter().map(|t| t.1).collect();
        ords.sort_unstable();
        assert_eq!(ords, [0, 1, 2, 3, 4]);
        q.set_shuffle(false, Some(cur));
        assert_eq!(titles(&q), ["t0", "t1", "t2", "t4", "t3"]);
    }

    #[test]
    fn moving_keeps_what_the_app_added_at_the_end() {
        let autos = |q: &Queue| q.entries.iter().map(|e| e.auto).collect::<Vec<_>>();
        let new = || {
            let mut q = Queue::new(7);
            q.replace(tracks(3), 0);
            q.append_auto(tracks(3));
            q
        };
        // One of the app's goes between two of the listener's.
        let mut q = new();
        q.move_entry(q.entries[5].uid, 1);
        assert_eq!(autos(&q), [false, false, false, false, true, true]);
        // One of the listener's goes between two of the app's.
        let mut q = new();
        q.move_entry(q.entries[1].uid, 4);
        assert_eq!(autos(&q), [false, false, false, false, false, true]);
        // Among themselves they stay what they are.
        let mut q = new();
        q.move_entry(q.entries[5].uid, 3);
        assert_eq!(autos(&q), [false, false, false, true, true, true]);
    }

    #[test]
    fn what_was_removed_comes_back_to_its_place() {
        let mut q = Queue::new(7);
        q.replace(tracks(6), 0);
        let before = q.entries.clone();
        let cur = before[3].uid;
        let extra = || {
            vec![Arc::new(Track {
                title: "x".into(),
                ..Default::default()
            })]
        };
        q.remove(before[4].uid);
        q.insert_next(Some(cur), extra());
        q.put_back(&before);
        assert_eq!(titles(&q), ["t0", "t1", "t2", "t3", "t4", "x", "t5"]);

        q.clear_except(Some(cur));
        q.append(Some(cur), extra());
        q.put_back(&before);
        assert_eq!(titles(&q), ["t0", "t1", "t2", "t3", "t4", "t5", "x"]);
        // With the order it had before shuffling.
        let before = q.entries.clone();
        q.set_shuffle(true, Some(cur));
        let shuffled = titles(&q);
        let now = q.entries.clone();
        q.clear_except(Some(cur));
        q.put_back(&now);
        assert_eq!(titles(&q), shuffled);
        q.set_shuffle(false, Some(cur));
        assert!(
            q.entries
                .iter()
                .map(|e| e.uid)
                .eq(before.iter().map(|e| e.uid))
        );
    }

    #[test]
    fn insert_next_goes_after_current() {
        let mut q = Queue::new(7);
        let cur = q.replace(tracks(3), 0).unwrap();
        let extra = Arc::new(Track {
            title: "x".into(),
            ..Default::default()
        });
        q.insert_next(Some(cur), vec![extra]);
        assert_eq!(titles(&q), ["t0", "x", "t1", "t2"]);
        q.set_shuffle(true, Some(cur));
        q.set_shuffle(false, Some(cur));
        assert_eq!(titles(&q), ["t0", "x", "t1", "t2"]);
    }
}
