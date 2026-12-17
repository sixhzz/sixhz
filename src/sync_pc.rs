//! The PC's side of [`crate::sync`]: gives its lists as songs, joins them with what the phone sends
//! and puts the result in the settings.
//!
//! The PC names tracks by their files. A song that only the phone has is kept under an id of its
//! own, which is never a path, until a file with its tags shows up.

use crate::app::App;
use crate::library::Track;
use crate::listens::Listen;
use crate::source::TrackId;
use crate::store::{Playlist, Settings};
use crate::sync::{self, Answer, Ask, Index, List, Rated, Song, Sound, State};
use std::collections::{HashMap, HashSet, VecDeque};

/// Before the JSON of a song that has no file here.
const ELSEWHERE: &str = "song:";

fn elsewhere(song: &Song) -> TrackId {
    let json = serde_json::to_string(song).unwrap_or_default();
    TrackId::new(format!("{ELSEWHERE}{json}"))
}

fn song_elsewhere(id: &TrackId) -> Option<Song> {
    serde_json::from_str(id.as_str().strip_prefix(ELSEWHERE)?).ok()
}

/// The names of the PC's tracks: the files behind the tokens, and the songs behind the files.
struct Names<'a> {
    index: &'a Index,
    /// Every file that a token may name: those of the library and those of the lists.
    files: HashMap<String, TrackId>,
    token: &'a dyn Fn(&TrackId) -> String,
}

impl<'a> Names<'a> {
    fn new(
        index: &'a Index,
        settings: &Settings,
        token: &'a dyn Fn(&TrackId) -> String,
    ) -> Names<'a> {
        let lists = settings.playlists.iter().flat_map(|p| &p.tracks);
        let kept = (settings.favorites.iter())
            .chain(lists)
            .chain(settings.ratings.keys())
            .filter(|id| id.path().is_some());
        let files = (index.library().tracks.iter().map(|t| &t.id))
            .chain(kept)
            .map(|id| (token(id), id.clone()))
            .collect();
        Names {
            index,
            files,
            token,
        }
    }

    fn song(&self, id: &TrackId) -> Song {
        if let Some(song) = song_elsewhere(id) {
            return song;
        }
        let token = (self.token)(id);
        match self.index.library().track(id) {
            Some(track) => Song::of(track, token),
            // Its drive may be away. Only the name of the file is told, never where it is.
            None => Song {
                id: token,
                title: (id.path().and_then(|p| p.file_stem()))
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                ..Default::default()
            },
        }
    }

    fn file(&self, song: &Song) -> Option<TrackId> {
        let known = self.files.get(&song.id).cloned();
        known.or_else(|| Some(self.index.find(song)?.id.clone()))
    }

    /// The phone may know a song by older tags, or by those of its own copy: from here on it goes
    /// by those of the file here.
    fn as_here(&self, state: &mut State) {
        for song in state.songs_mut() {
            if let Some(id) = self.file(song) {
                *song = self.song(&id);
            }
        }
    }

    /// The ids of `songs`. The files a list already had stay: the same song may be there in two
    /// formats.
    fn ids(&self, songs: &[Song], had: &[TrackId]) -> Vec<TrackId> {
        let mut before: HashMap<String, VecDeque<&TrackId>> = HashMap::new();
        for id in had {
            before.entry(self.song(id).key()).or_default().push_back(id);
        }
        (songs.iter())
            .map(|song| {
                let same = before.get_mut(&song.key()).and_then(VecDeque::pop_front);
                (same.cloned())
                    .or_else(|| self.file(song))
                    .unwrap_or_else(|| elsewhere(song))
            })
            .collect()
    }

    fn state(&self, settings: &Settings, sound: bool) -> State {
        let songs = |ids: &[TrackId]| ids.iter().map(|id| self.song(id)).collect();
        let mut state = State {
            favorites: songs(&settings.favorites),
            playlists: (settings.playlists.iter())
                .map(|p| List {
                    name: p.name.clone(),
                    songs: songs(&p.tracks),
                })
                .collect(),
            ratings: (settings.ratings.iter())
                .map(|(id, &stars)| Rated {
                    song: self.song(id),
                    stars,
                })
                .collect(),
            sound: sound.then(|| Sound {
                equalizer: settings.equalizer.clone(),
                presets: settings.presets.clone(),
            }),
        };
        state.tidy();
        state
    }
}

/// Any number but 0, another one each time.
fn new_book() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(std::time::SystemTime::now()) | 1
}

/// The playlist each new one was before, by its name, or by its tracks when it was renamed.
fn origins(old: &[Playlist], new: &[(String, Vec<TrackId>)]) -> Vec<Option<usize>> {
    let mut free: Vec<bool> = vec![true; old.len()];
    let mut take = |fits: &dyn Fn(&Playlist) -> bool| {
        let i = (0..old.len()).find(|&i| free[i] && fits(&old[i]))?;
        free[i] = false;
        Some(i)
    };
    let mut origins: Vec<Option<usize>> = new
        .iter()
        .map(|(name, _)| take(&|p| p.name == *name))
        .collect();
    for (origin, (_, tracks)) in origins.iter_mut().zip(new) {
        if origin.is_none() && !tracks.is_empty() {
            *origin = take(&|p| p.tracks == *tracks);
        }
    }
    origins
}

impl App {
    /// Joins the phone's lists and listens with the ones here. `token` names a file for the phone.
    pub fn sync_with_phone(&mut self, ask: Ask, token: &dyn Fn(&TrackId) -> String) -> Answer {
        if self.settings.book == 0 {
            self.settings.book = new_book();
            self.changed();
        }
        let book = self.settings.book;
        if ask.book != 0 && ask.book != book {
            return Answer {
                book,
                ..Default::default()
            };
        }
        let lib = self.lib.clone();
        if !self.songs.is_of(&lib) {
            self.songs = Index::new(lib);
        }
        let songs = std::mem::take(&mut self.songs);
        let names = Names::new(&songs, &self.settings, token);
        let mut theirs = names.state(&self.settings, ask.sound);
        if let Some(mut change) = ask.change {
            names.as_here(&mut change.base);
            names.as_here(&mut change.mine);
            if !ask.sound {
                (change.base.sound, change.mine.sound) = (None, None);
            }
            let joined = sync::merge(&change.base, &change.mine, &theirs);
            if joined != theirs {
                self.take_state(&joined, &names);
                theirs = names.state(&self.settings, ask.sound);
            }
        }
        let new = self.listens_of_phone(&ask.phone, ask.listens, &names);
        drop(names);
        self.songs = songs;
        self.add_listens(new);
        let since = if ask.since > self.listens.len() {
            0
        } else {
            ask.since
        };
        let next = self.listens.len().min(since + sync::LISTENS);
        let listens = (self.listens[since..next].iter())
            .filter(|l| l.from != ask.phone)
            .map(|l| Listen {
                id: match l.id.path() {
                    Some(_) => TrackId::new(token(&l.id)),
                    None => TrackId::default(),
                },
                from: String::new(),
                ..l.clone()
            })
            .collect();
        let seal = theirs.seal();
        Answer {
            book,
            seal,
            state: (seal != ask.seal).then_some(theirs),
            listens,
            next,
            more: next < self.listens.len(),
        }
    }

    fn take_state(&mut self, state: &State, names: &Names) {
        let mut seen = HashSet::new();
        let mut favorites = names.ids(&state.favorites, &self.settings.favorites);
        favorites.retain(|id| seen.insert(id.clone()));
        self.settings.favorites = favorites;
        let rated: Vec<Song> = state.ratings.iter().map(|r| r.song.clone()).collect();
        let before: Vec<TrackId> = self.settings.ratings.keys().cloned().collect();
        self.settings.ratings = (names.ids(&rated, &before).into_iter())
            .zip(state.ratings.iter().map(|r| r.stars.clamp(1, sync::STARS)))
            .collect();
        let old = &self.settings.playlists;
        let had = |name: &str| old.iter().find(|p| p.name == name);
        let new: Vec<(String, Vec<TrackId>)> = (state.playlists.iter())
            .map(|l| {
                let before = had(&l.name).map_or(&[][..], |p| &p.tracks);
                (l.name.clone(), names.ids(&l.songs, before))
            })
            .collect();
        let origins = origins(old, &new);
        let playlists: Vec<Playlist> = (new.into_iter().zip(&origins))
            .map(|((name, tracks), &origin)| Playlist {
                name,
                tracks,
                // What a newer version keeps with it.
                other: origin.map(|i| old[i].other.clone()).unwrap_or_default(),
            })
            .collect();
        self.replace_playlists(playlists, &origins);
        if let Some(sound) = &state.sound {
            self.settings.presets.clone_from(&sound.presets);
            if self.settings.equalizer != sound.equalizer {
                self.set_equalizer(sound.equalizer.clone());
            }
        }
        self.changed();
    }

    /// Those that are really new, with the files of here.
    fn listens_of_phone(&self, phone: &str, listens: Vec<Listen>, names: &Names) -> Vec<Listen> {
        if listens.is_empty() {
            return Vec::new();
        }
        let mut known: HashSet<_> = self.listens.iter().map(sync::listen_key).collect();
        (listens.into_iter())
            .filter(|l| known.insert(sync::listen_key(l)))
            .map(|l| {
                let song = Song {
                    id: l.id.as_str().to_string(),
                    title: l.title.clone(),
                    artist: l.artist.clone(),
                    album: l.album.clone(),
                    album_artist: l.album_artist.clone(),
                    seconds: l.length.max(0.0).round() as u32,
                    ..Default::default()
                };
                Listen {
                    id: names.file(&song).unwrap_or_default(),
                    from: phone.to_string(),
                    ..l
                }
            })
            .collect()
    }

    /// Songs the phone sent before their files were here now have them.
    pub fn find_songs_from_phone(&mut self) {
        // Of the library before this one.
        self.songs = Index::default();
        let s = &self.settings;
        let lists = s.playlists.iter().flat_map(|p| &p.tracks);
        let away: HashMap<TrackId, Song> = (s.favorites.iter())
            .chain(lists)
            .chain(s.ratings.keys())
            .filter_map(|id| Some((id.clone(), song_elsewhere(id)?)))
            .collect();
        if away.is_empty() {
            return;
        }
        let index = Index::new(self.lib.clone());
        let here: HashMap<TrackId, TrackId> = (away.into_iter())
            .filter_map(|(id, song)| Some((id, index.find(&song)?.id.clone())))
            .collect();
        if self.settings.relink(&here) {
            self.changed();
        }
    }

    /// The stars of a track, 0 without any.
    pub fn stars(&self, track: &Track) -> u8 {
        self.settings.ratings.get(&track.id).copied().unwrap_or(0)
    }
}

/// The answer the phone waits for, through the thread of its connection.
#[derive(Debug)]
pub struct Reply(pub std::sync::mpsc::Sender<Answer>);

impl PartialEq for Reply {
    fn eq(&self, _: &Reply) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use crate::link;
    use crate::sync::Change;
    use std::sync::Arc;

    fn settings(favorites: &[&str]) -> Settings {
        Settings {
            favorites: favorites.iter().map(|f| TrackId::new(*f)).collect(),
            ..Default::default()
        }
    }

    fn library() -> Arc<Library> {
        let track = |path: &str, title: &str, number: u32| Track {
            id: TrackId::new(path),
            title: title.into(),
            artist: "Ana".into(),
            album_artist: "Ana".into(),
            album: "Céu".into(),
            disc: 1,
            number,
            seconds: 200.0,
            ..Default::default()
        };
        Arc::new(Library::new(vec![
            track("C:/m/a/1.flac", "Maré", 1),
            track("C:/m/b/1.mp3", "Maré", 1),
            track("C:/m/a/2.flac", "Sol", 2),
        ]))
    }

    fn token(id: &TrackId) -> String {
        format!(
            "{:016x}",
            id.as_str().len() as u64 * 1000 + id.as_str().bytes().map(u64::from).sum::<u64>()
        )
    }

    #[test]
    fn paths_never_leave_and_a_song_without_a_file_comes_back_whole() {
        let index = Index::new(library());
        let away = Song {
            title: "Lua".into(),
            artist: "Bia".into(),
            ..Default::default()
        };
        let mut s = settings(&["C:/m/a/1.flac", "D:/fora/Rio.flac"]);
        s.favorites.push(elsewhere(&away));
        assert!(s.favorites[2].path().is_none());
        let names = Names::new(&index, &s, &token);
        let state = names.state(&s, false);
        let json = serde_json::to_string(&state).unwrap();
        assert!(!json.contains("C:") && !json.contains("fora"), "{json}");
        assert_eq!(state.favorites[1].title, "Rio");
        assert_eq!(state.favorites[2], away);
        assert_eq!(names.ids(&state.favorites, &s.favorites), s.favorites);
        // Also in a list that never had them.
        assert_eq!(names.ids(&state.favorites, &[]), s.favorites);
    }

    #[test]
    fn the_same_song_in_two_formats_stays_as_it_was() {
        let index = Index::new(library());
        let s = settings(&["C:/m/b/1.mp3", "C:/m/a/2.flac", "C:/m/a/1.flac"]);
        let names = Names::new(&index, &s, &token);
        let state = names.state(&s, false);
        assert_eq!(names.ids(&state.favorites, &s.favorites), s.favorites);
    }

    #[test]
    fn a_playlist_is_followed_when_its_name_changes() {
        let list = |name: &str, tracks: &[&str]| Playlist {
            name: name.into(),
            tracks: tracks.iter().map(|t| TrackId::new(*t)).collect(),
            ..Default::default()
        };
        let old = [
            list("Rio", &["a", "b"]),
            list("Mar", &["c"]),
            list("Mar", &[]),
        ];
        let plain = |p: Playlist| (p.name, p.tracks);
        let new = [
            plain(list("Sol", &["a", "b"])),
            plain(list("Mar", &["c", "d"])),
            plain(list("Lua", &[])),
        ];
        assert_eq!(origins(&old, &new), [Some(0), Some(1), None]);
    }

    #[test]
    fn the_request_has_room_for_years_of_lists() {
        let song = Song {
            title: "Uma música com um nome comprido".into(),
            artist: "Alguém, Outro alguém".into(),
            album: "Um álbum com um nome comprido".into(),
            album_artist: "Alguém".into(),
            id: "0123456789abcdef".into(),
            ..Default::default()
        };
        let state = State {
            favorites: vec![song; 20_000],
            ..Default::default()
        };
        let change = Some(Change {
            base: state.clone(),
            mine: state,
        });
        let ask = Ask {
            change,
            ..Default::default()
        };
        assert!(serde_json::to_vec(&ask).unwrap().len() < link::MAX_SYNC);
    }
}
