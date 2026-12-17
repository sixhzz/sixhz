//! What the phone and the PC keep the same: the favourites, the playlists, the stars, what was
//! heard and, when the listener wants it, the equalizer. Both apps are built from this file.
//!
//! The phone remembers the [`State`] both had when they last met and sends it with its own of now.
//! The PC joins the two changes with [`merge`], which needs no clocks, and answers with the result.
//! Each side has its own files, so a song is named by its tags: see [`Song`] and [`Index`].

use crate::eq::{Equalizer, Preset};
use crate::library::{Library, Track, fold};
use crate::listens::Listen;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// Listens sent at once, either way.
pub const LISTENS: usize = 4000;
/// The most stars a song gets.
pub const STARS: u8 = 5;
/// The phone's own equalizer, kept as a preset when the PC's takes its place for the first time.
const FROM_PHONE: &str = "Do celular";

/// A song by what its tags say, so that it is the same one on both sides and after its file was
/// moved or renamed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Song {
    /// Its token on the PC, see `link`; empty for a song that only the phone has.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub disc: u32,
    pub number: u32,
    pub seconds: u32,
}

impl Song {
    pub fn of(track: &Track, id: String) -> Song {
        Song {
            id,
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            album_artist: track.album_artist.clone(),
            disc: track.disc,
            number: track.number,
            seconds: track.seconds.max(0.0).round() as u32,
        }
    }

    /// Equal for two that are the same song.
    pub fn key(&self) -> String {
        let place = format!("{}/{}", self.disc, self.number);
        let parts = [&self.title, &self.album, &self.album_artist].map(|s| fold(s));
        format!("{}\u{1f}{place}", parts.join("\u{1f}"))
    }
}

/// Finds the tracks of a library that songs name.
#[derive(Default)]
pub struct Index {
    lib: Arc<Library>,
    titles: HashMap<String, Vec<usize>>,
}

impl Index {
    pub fn new(lib: Arc<Library>) -> Index {
        let mut titles: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, t) in lib.tracks.iter().enumerate() {
            titles.entry(fold(&t.title)).or_default().push(i);
        }
        Index { lib, titles }
    }

    pub fn is_of(&self, lib: &Arc<Library>) -> bool {
        Arc::ptr_eq(&self.lib, lib)
    }

    pub fn library(&self) -> &Library {
        &self.lib
    }

    /// The track that fits best. The same song on another album is taken when its own is not
    /// there, but never another recording with a different length.
    pub fn find(&self, song: &Song) -> Option<&Arc<Track>> {
        let mut best: Option<(u32, &Arc<Track>)> = None;
        for &i in self.titles.get(&fold(&song.title))? {
            let track = &self.lib.tracks[i];
            if let Some(fit) = fit(song, track)
                && best.is_none_or(|b| fit > b.0)
            {
                best = Some((fit, track));
            }
        }
        best.map(|b| b.1)
    }
}

/// How well a track with the same title fits, None when it is another song.
fn fit(song: &Song, track: &Track) -> Option<u32> {
    let album = fold(&song.album) == fold(&track.album);
    let place = song.number > 0 && (song.disc, song.number) == (track.disc, track.number);
    let artist = share_a_name(
        [&song.artist, &song.album_artist],
        [&track.artist, &track.album_artist],
    );
    let close = song.seconds == 0
        || track.seconds <= 0.0
        || (f64::from(song.seconds) - track.seconds).abs() <= 3.0;
    let same = (artist && close) || (album && place && (artist || close));
    same.then(|| {
        u32::from(album) * 8 + u32::from(place) * 4 + u32::from(artist) * 2 + u32::from(close)
    })
}

fn share_a_name(a: [&String; 2], b: [&String; 2]) -> bool {
    let names = |lines: [&String; 2]| -> HashSet<String> {
        (lines.iter())
            .flat_map(|line| line.split([',', ';', '/']))
            .map(fold)
            .filter(|n| !n.is_empty())
            .collect()
    };
    !names(a).is_disjoint(&names(b))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct List {
    pub name: String,
    pub songs: Vec<Song>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rated {
    pub song: Song,
    /// 1 to [`STARS`].
    pub stars: u8,
}

/// The equalizer and the named ones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sound {
    pub equalizer: Equalizer,
    pub presets: Vec<Preset>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The newest first.
    pub favorites: Vec<Song>,
    pub playlists: Vec<List>,
    /// In the order of [`Song::key`].
    pub ratings: Vec<Rated>,
    /// Only while the listener wants the sound to be the same too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<Sound>,
}

impl State {
    /// Puts what has no order of its own in the order both sides use.
    pub fn tidy(&mut self) {
        self.ratings.sort_by_cached_key(|r| r.song.key());
        self.ratings.dedup_by(|a, b| a.song.key() == b.song.key());
    }

    pub fn songs_mut(&mut self) -> impl Iterator<Item = &mut Song> {
        let lists = self.playlists.iter_mut().flat_map(|l| &mut l.songs);
        let rated = self.ratings.iter_mut().map(|r| &mut r.song);
        self.favorites.iter_mut().chain(lists).chain(rated)
    }

    /// A number that tells two states apart: FNV-1a over their JSON, the same on both sides.
    pub fn seal(&self) -> u64 {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    }
}

/// What the phone asks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ask {
    /// The name the phone made for itself, so that its listens do not come back to it.
    pub phone: String,
    /// The [`Answer::book`] of when they last met, 0 on the first time.
    pub book: u64,
    /// Of the state both had when they last met.
    pub seal: u64,
    /// Only when the phone changed something since then, or on the first time.
    pub change: Option<Change>,
    /// The equalizer is kept the same too.
    pub sound: bool,
    /// What was heard on the phone and the PC does not know yet.
    pub listens: Vec<Listen>,
    /// How many of the PC's listens the phone already looked at.
    pub since: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Change {
    /// What both had when they last met, empty on the first time.
    pub base: State,
    pub mine: State,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    /// A number of the lists on the PC, another one after they were lost or on another PC. When it
    /// is not the one asked with, nothing was done: the phone asks again as on the first time, so
    /// that lists that are only missing are not taken for deleted ones.
    pub book: u64,
    pub seal: u64,
    /// What both have from now on, None when it is what the phone already has.
    pub state: Option<State>,
    /// The PC's listens after `since`, without those of this phone.
    pub listens: Vec<Listen>,
    /// The `since` to ask with next time.
    pub next: usize,
    /// There are more listens to ask for.
    pub more: bool,
}

/// What makes two listens the same one, as when an answer was lost and they are sent again.
pub fn listen_key(l: &Listen) -> (u64, String, String) {
    (l.at, l.title.clone(), l.artist.clone())
}

/// Joins what changed on both sides since `base`. Where both changed the same thing, `mine` stays.
pub fn merge(base: &State, mine: &State, theirs: &State) -> State {
    let mut state = State {
        favorites: merge_songs(&base.favorites, &mine.favorites, &theirs.favorites),
        playlists: merge_playlists(&base.playlists, &mine.playlists, &theirs.playlists),
        ratings: merge_ratings(&base.ratings, &mine.ratings, &theirs.ratings),
        sound: match (&mine.sound, &theirs.sound) {
            (Some(m), Some(t)) => Some(merge_sound(base.sound.as_ref(), m, t)),
            (None, t) => t.clone(),
            (m, None) => m.clone(),
        },
    };
    state.tidy();
    state
}

fn merge_songs(base: &[Song], mine: &[Song], theirs: &[Song]) -> Vec<Song> {
    merge_lists(base, mine, theirs, Song::key)
}

/// Each item with its key and, as a list may have the same one twice, which of them it is.
fn numbered<'a, T>(list: &'a [T], key: &impl Fn(&T) -> String) -> Vec<((String, usize), &'a T)> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    (list.iter())
        .map(|item| {
            let key = key(item);
            let n = seen.entry(key.clone()).or_default();
            *n += 1;
            ((key, *n), item)
        })
        .collect()
}

/// The side that changed gives the order. When both did it is mine, without what they removed and
/// with each thing they added after the one it follows there.
fn merge_lists<T: Clone>(
    base: &[T],
    mine: &[T],
    theirs: &[T],
    key: impl Fn(&T) -> String,
) -> Vec<T> {
    let [b, m, t] = [base, mine, theirs].map(|list| numbered(list, &key));
    let same = |x: &[((String, usize), &T)], y: &[((String, usize), &T)]| {
        x.len() == y.len() && x.iter().zip(y).all(|(x, y)| x.0 == y.0)
    };
    if same(&m, &b) {
        return theirs.to_vec();
    }
    if same(&t, &b) || same(&t, &m) {
        return mine.to_vec();
    }
    let was: HashSet<&(String, usize)> = b.iter().map(|x| &x.0).collect();
    let there: HashSet<&(String, usize)> = t.iter().map(|x| &x.0).collect();
    let kept: Vec<_> = (m.iter())
        .filter(|x| !was.contains(&x.0) || there.contains(&x.0))
        .collect();
    let here: HashSet<&(String, usize)> = kept.iter().map(|x| &x.0).collect();
    let mut added: HashMap<Option<&(String, usize)>, Vec<&T>> = HashMap::new();
    let mut after = None;
    for (k, item) in &t {
        if here.contains(k) {
            after = Some(k);
        } else if !was.contains(k) {
            added.entry(after).or_default().push(item);
        }
    }
    let mut out: Vec<T> = Vec::with_capacity(kept.len());
    out.extend(added.remove(&None).into_iter().flatten().cloned());
    for (k, item) in kept {
        out.push((*item).clone());
        out.extend(added.remove(&Some(k)).into_iter().flatten().cloned());
    }
    out
}

fn same_songs(a: &[Song], b: &[Song]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.key() == b.key())
}

fn merge_playlists(base: &[List], mine: &[List], theirs: &[List]) -> Vec<List> {
    let name = |l: &List| l.name.clone();
    fn by_name(list: &[List]) -> HashMap<(String, usize), &List> {
        numbered(list, &|l: &List| l.name.clone())
            .into_iter()
            .collect()
    }
    let (b, m, t) = (by_name(base), by_name(mine), by_name(theirs));
    // A playlist that one side deleted and the other changed meanwhile is not lost: as if it had
    // not been there before, it counts as new.
    let lost_change = |k: &(String, usize), was: &List| match (m.get(k), t.get(k)) {
        (Some(l), None) | (None, Some(l)) => !same_songs(&l.songs, &was.songs),
        _ => false,
    };
    let base: Vec<List> = (numbered(base, &name).into_iter())
        .filter(|(k, l)| !lost_change(k, l))
        .map(|(_, l)| l.clone())
        .collect();
    let joined = merge_lists(&base, mine, theirs, name);
    (numbered(&joined, &name).into_iter())
        .map(|(k, l)| match (m.get(&k), t.get(&k)) {
            (Some(mine), Some(theirs)) => {
                let base = b.get(&k).map_or(&[][..], |l| &l.songs);
                List {
                    name: l.name.clone(),
                    songs: merge_songs(base, &mine.songs, &theirs.songs),
                }
            }
            _ => l.clone(),
        })
        .collect()
}

/// The one of `mine` and `theirs` that is not as before; mine when neither is.
fn newer<T: PartialEq>(base: T, mine: T, theirs: T) -> T {
    if mine == base { theirs } else { mine }
}

fn merge_ratings(base: &[Rated], mine: &[Rated], theirs: &[Rated]) -> Vec<Rated> {
    let by_key = |list: &[Rated]| -> BTreeMap<String, Rated> {
        list.iter().map(|r| (r.song.key(), r.clone())).collect()
    };
    let (b, m, t) = (by_key(base), by_key(mine), by_key(theirs));
    let keys: HashSet<&String> = m.keys().chain(t.keys()).collect();
    (keys.into_iter())
        .filter_map(|k| {
            let stars = |of: &BTreeMap<String, Rated>| of.get(k).map(|r| r.stars);
            let stars = newer(stars(&b), stars(&m), stars(&t))?;
            let song = t.get(k).or_else(|| m.get(k))?.song.clone();
            Some(Rated { song, stars })
        })
        .collect()
}

fn merge_sound(base: Option<&Sound>, mine: &Sound, theirs: &Sound) -> Sound {
    let name = |p: &Preset| p.name.to_lowercase();
    let none = Vec::new();
    let before = base.map_or(&none, |b| &b.presets);
    let joined = merge_lists(before, &mine.presets, &theirs.presets, name);
    let find = |list: &[Preset], p: &Preset| list.iter().find(|o| name(o) == name(p)).cloned();
    let mut presets: Vec<Preset> = (joined.into_iter())
        .map(
            |p| match (find(&mine.presets, &p), find(&theirs.presets, &p)) {
                (Some(m), Some(t)) => newer(find(before, &p), Some(m), Some(t)).unwrap_or(p),
                _ => p,
            },
        )
        .collect();
    let equalizer = match base {
        Some(base) => newer(&base.equalizer, &mine.equalizer, &theirs.equalizer).clone(),
        // The first time: the PC's, unless nobody ever touched it. The phone's is not lost.
        None if theirs.equalizer == Equalizer::default() => mine.equalizer.clone(),
        None => {
            let own = Preset::of(FROM_PHONE, &mine.equalizer);
            let known = presets
                .iter()
                .any(|p| p.is(&mine.equalizer) || p.name == FROM_PHONE);
            let used = mine.equalizer.is_active() && !own.is(&theirs.equalizer);
            if used && !known {
                presets.push(own);
            }
            theirs.equalizer.clone()
        }
    };
    Sound { equalizer, presets }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::TrackId;

    fn song(title: &str) -> Song {
        Song {
            title: title.into(),
            artist: "Ana".into(),
            album_artist: "Ana".into(),
            album: "Céu".into(),
            disc: 1,
            number: 1,
            seconds: 180,
            ..Default::default()
        }
    }

    fn songs(titles: &str) -> Vec<Song> {
        titles.split_whitespace().map(song).collect()
    }

    fn titles(songs: &[Song]) -> String {
        let all: Vec<&str> = songs.iter().map(|s| &*s.title).collect();
        all.join(" ")
    }

    fn list(name: &str, titles: &str) -> List {
        List {
            name: name.into(),
            songs: songs(titles),
        }
    }

    fn lists(all: &[(&str, &str)]) -> State {
        State {
            playlists: all.iter().map(|(n, t)| list(n, t)).collect(),
            ..Default::default()
        }
    }

    fn shown(state: &State) -> Vec<(&str, String)> {
        (state.playlists.iter())
            .map(|l| (&*l.name, titles(&l.songs)))
            .collect()
    }

    #[test]
    fn the_side_that_changed_wins_and_both_changes_are_joined() {
        let m = |b, m, t| titles(&merge_songs(&songs(b), &songs(m), &songs(t)));
        assert_eq!(m("a b c", "a b c", "c a"), "c a");
        assert_eq!(m("a b c", "c b a", "a b c"), "c b a");
        // I moved and removed, they added in the middle and removed another.
        assert_eq!(m("a b c d", "d c a", "a x b c y"), "c y a x");
        // The same song twice stays twice, and comes out once when one is removed.
        assert_eq!(m("a b a", "a b a", "a b"), "a b");
        assert_eq!(m("a b", "a b a", "a b c"), "a b c a");
        // The first time, nothing is known: both lists, each thing once.
        assert_eq!(m("", "a b", "b c"), "a b c");
        // Sent again after an answer was lost.
        assert_eq!(m("a", "a b", "a b"), "a b");
    }

    #[test]
    fn playlists_are_made_renamed_and_deleted_on_either_side() {
        let base = lists(&[("Rio", "a b"), ("Mar", "c")]);
        let mine = lists(&[("Rio", "a b x"), ("Sol", "d")]);
        let theirs = lists(&[("Rio", "b a"), ("Mar", "c"), ("Lua", "e")]);
        let joined = merge(&base, &mine, &theirs);
        assert_eq!(
            shown(&joined),
            [
                ("Rio", "a b x".into()),
                ("Lua", "e".into()),
                ("Sol", "d".into())
            ]
        );
        // Deleted here, changed there: it stays, with the change.
        let mine = lists(&[("Rio", "a b")]);
        let theirs = lists(&[("Rio", "a b"), ("Mar", "c d")]);
        let joined = merge(&base, &mine, &theirs);
        assert_eq!(
            shown(&joined),
            [("Rio", "a b".into()), ("Mar", "c d".into())]
        );
        let joined = merge(&base, &theirs, &mine);
        assert_eq!(
            shown(&joined),
            [("Rio", "a b".into()), ("Mar", "c d".into())]
        );
        // Deleted here and left alone there: gone.
        let joined = merge(&base, &mine, &base);
        assert_eq!(shown(&joined), [("Rio", "a b".into())]);
    }

    #[test]
    fn stars_follow_the_last_to_change_them() {
        let state = |all: &[(&str, u8)]| State {
            ratings: (all.iter())
                .map(|&(t, stars)| Rated {
                    song: song(t),
                    stars,
                })
                .collect(),
            ..Default::default()
        };
        let joined = merge(
            &state(&[("a", 3), ("b", 2), ("c", 1)]),
            &state(&[("a", 5), ("b", 2), ("d", 4)]),
            &state(&[("a", 3), ("c", 1)]),
        );
        let got: Vec<(&str, u8)> = (joined.ratings.iter())
            .map(|r| (&*r.song.title, r.stars))
            .collect();
        assert_eq!(got, [("a", 5), ("d", 4)]);
    }

    #[test]
    fn the_equalizer_of_the_phone_is_kept_as_a_preset_the_first_time() {
        let sound = |gain: f32| {
            let mut equalizer = Equalizer {
                on: true,
                ..Default::default()
            };
            equalizer.bands[0] = gain;
            State {
                sound: Some(Sound {
                    equalizer,
                    presets: Vec::new(),
                }),
                ..Default::default()
            }
        };
        let (phone, pc, none) = (sound(3.0), sound(-2.0), State::default());
        let first = merge(&none, &phone, &pc).sound.unwrap();
        assert_eq!(first.equalizer.bands[0], -2.0);
        assert_eq!(
            (&*first.presets[0].name, first.presets[0].bands[0]),
            (FROM_PHONE, 3.0)
        );
        // From then on, whoever changes it.
        assert_eq!(merge(&pc, &phone, &pc).sound, phone.sound);
        assert_eq!(merge(&pc, &pc, &phone).sound, phone.sound);
        // Off on the phone: the PC's is left alone.
        assert_eq!(merge(&none, &none, &pc).sound, pc.sound);
    }

    #[test]
    fn a_song_is_found_by_its_tags_wherever_its_file_is() {
        let track = |id: &str, title: &str, album: &str, number: u32, seconds: f64| Track {
            id: TrackId::new(id),
            title: title.into(),
            artist: "Ana, Rui".into(),
            album_artist: "Ana".into(),
            album: album.into(),
            disc: 1,
            number,
            seconds,
            ..Default::default()
        };
        let lib = Arc::new(Library::new(vec![
            track("1", "Maré", "Céu", 1, 180.2),
            track("2", "Maré", "Ao vivo", 4, 260.0),
            track("3", "Maré", "Melhores", 9, 181.0),
        ]));
        let index = Index::new(lib);
        let find = |s: &Song| index.find(s).map(|t| t.id.as_str().to_string());
        assert_eq!(find(&song("MARÉ")), Some("1".into()));
        // Its album is not here: the same recording from another one.
        let other = Song {
            album: "Single".into(),
            number: 1,
            ..song("Maré")
        };
        assert_eq!(find(&other), Some("1".into()));
        let live = Song {
            seconds: 259,
            ..other.clone()
        };
        assert_eq!(find(&live), Some("2".into()));
        let unknown = Song {
            artist: "Bia".into(),
            album_artist: "Bia".into(),
            ..other
        };
        assert_eq!(find(&unknown), None);
    }

    #[test]
    fn the_seal_survives_the_way_over_the_network() {
        let mut state = lists(&[("Rio", "a b")]);
        state.sound = Some(Sound::default());
        let there: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(there.seal(), state.seal());
        assert_ne!(lists(&[("Rio", "b a")]).seal(), state.seal());
    }
}
