//! What Android Auto shows of the music: the library of the phone and its playlists as a tree of
//! rows, what each row plays, and what a spoken request means. The service in Java asks, see
//! `PlaybackService.java`; [`App`] leaves the [`Shelves`] here for it.
//!
//! Only the phone's own files are there, with the copies of those of the PC: the PC is at home.

use crate::app::App;
use crate::library::{Library, Track};
use crate::lists::Listed;
use crate::source::TrackId;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A car shows few rows, and all of them go through Android at once.
const MOST: usize = 1500;
const RECENT: usize = 40;

/// Parts of the name of a row. What follows comes after a tab, which no name of a file has.
const ROOT: &str = "/";
const ALBUMS: &str = "albums";
const ARTISTS: &str = "artists";
const LISTS: &str = "lists";
const RECENTS: &str = "recents";
const ALBUM: &str = "album";
const ARTIST: &str = "artist";
const LIST: &str = "list";
/// Before the name of what holds it: plays all of it, shuffled.
const SHUFFLE: &str = "shuffle";
/// A track: its file, then the row that it is in, so that the rest follows it.
const TRACK: &str = "track";

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// The track whose cover it has.
    pub cover: Option<TrackId>,
    /// Opens instead of playing.
    pub opens: bool,
}

/// What to play, and how.
#[derive(Debug, PartialEq)]
pub struct Plays {
    pub tracks: Vec<Arc<Track>>,
    pub start: usize,
    pub shuffled: bool,
}

#[derive(Clone, Default)]
pub struct Shelves {
    pub lib: Arc<Library>,
    /// The playlists, with the tracks of each that are on the phone.
    pub lists: Arc<Vec<(String, Vec<Arc<Track>>)>>,
}

static SHELVES: Mutex<Option<Shelves>> = Mutex::new(None);

fn shelves() -> MutexGuard<'static, Option<Shelves>> {
    SHELVES.lock().unwrap_or_else(|e| e.into_inner())
}

/// What there is. Waits a little for the library when the app has only just begun.
pub fn ready() -> Shelves {
    let since = Instant::now();
    loop {
        if let Some(all) = &*shelves() {
            return all.clone();
        }
        if since.elapsed() > Duration::from_secs(8) {
            return Shelves::default();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What the shelves were last made of.
#[derive(Default)]
pub struct Told(Option<(Arc<Library>, u64)>);

impl App {
    /// Leaves what there is now for the car, when it changed.
    pub fn tick_car(&mut self) {
        let version = self.lists.version();
        if let Some((lib, lists)) = &self.car.0
            && Arc::ptr_eq(lib, &self.lib)
            && *lists == version
        {
            return;
        }
        let mut lists = Vec::new();
        let favorites = self.lists.shown(Listed::Favorites, false).here();
        if !favorites.is_empty() {
            lists.push(("Favoritas".to_string(), favorites));
        }
        for i in 0..self.lists.playlists().len() {
            let name = self.lists.playlists()[i].name.clone();
            let tracks = self.lists.shown(Listed::List(i), false).here();
            if !tracks.is_empty() {
                lists.push((name, tracks));
            }
        }
        self.car.0 = Some((self.lib.clone(), version));
        *shelves() = Some(Shelves {
            lib: self.lib.clone(),
            lists: Arc::new(lists),
        });
    }
}

fn named(what: &str, of: &str) -> String {
    format!("{what}\t{of}")
}

fn songs(n: usize) -> String {
    crate::widgets::count(n, "música", "músicas")
}

impl Shelves {
    pub fn children(&self, id: &str) -> Vec<Row> {
        let (what, of) = id.split_once('\t').unwrap_or((id, ""));
        let mut rows = match what {
            ROOT => self.top(),
            ALBUMS => (0..self.lib.albums.len()).map(|i| self.album(i)).collect(),
            RECENTS => {
                let mut all: Vec<usize> = (0..self.lib.albums.len()).collect();
                all.sort_by_key(|&i| std::cmp::Reverse(self.lib.albums[i].added));
                all.iter().take(RECENT).map(|&i| self.album(i)).collect()
            }
            ARTISTS => {
                let all = self.lib.artists.iter();
                all.map(|a| Row {
                    id: named(ARTIST, &a.name),
                    title: a.name.clone(),
                    detail: songs(a.tracks(&self.lib).len()),
                    cover: Some(a.cover(&self.lib).clone()),
                    opens: true,
                })
                .collect()
            }
            LISTS => (self.lists.iter())
                .map(|(name, tracks)| Row {
                    id: named(LIST, name),
                    title: name.clone(),
                    detail: songs(tracks.len()),
                    cover: tracks.first().map(|t| self.cover_of(t)),
                    opens: true,
                })
                .collect(),
            ARTIST => {
                let found = self.lib.artists.iter().find(|a| a.name == of);
                let albums = found.map_or(&[][..], |a| &a.albums);
                let albums = albums.iter().map(|&i| self.album(i)).collect();
                self.with_shuffle(id, albums)
            }
            ALBUM | LIST => {
                let rows = (self.tracks(id).iter())
                    .map(|t| Row {
                        id: format!("{TRACK}\t{}\t{id}", t.id.as_str()),
                        title: t.title.clone(),
                        detail: t.artist.clone(),
                        cover: Some(self.cover_of(t)),
                        opens: false,
                    })
                    .collect();
                self.with_shuffle(id, rows)
            }
            _ => Vec::new(),
        };
        rows.truncate(MOST);
        rows
    }

    fn top(&self) -> Vec<Row> {
        [
            (RECENTS, "Recentes", self.lib.albums.len()),
            (ALBUMS, "Álbuns", self.lib.albums.len()),
            (ARTISTS, "Artistas", self.lib.artists.len()),
            (LISTS, "Playlists", self.lists.len()),
        ]
        .into_iter()
        .filter(|(.., n)| *n > 0)
        .map(|(id, title, _)| Row {
            id: id.into(),
            title: title.into(),
            detail: String::new(),
            cover: None,
            opens: true,
        })
        .collect()
    }

    fn album(&self, i: usize) -> Row {
        let album = &self.lib.albums[i];
        Row {
            id: named(ALBUM, album.tracks[0].id.as_str()),
            title: album.title.clone(),
            detail: album.artist.clone(),
            cover: Some(album.cover_key().clone()),
            opens: true,
        }
    }

    /// All the tracks of an album have one cover.
    fn cover_of(&self, t: &Track) -> TrackId {
        let album = self.lib.album_of(&t.id);
        album
            .map_or(&t.id, |i| self.lib.albums[i].cover_key())
            .clone()
    }

    fn with_shuffle(&self, id: &str, mut rows: Vec<Row>) -> Vec<Row> {
        if !rows.is_empty() {
            let shuffle = Row {
                id: named(SHUFFLE, id),
                title: "Aleatório".into(),
                detail: songs(self.tracks(id).len()),
                cover: None,
                opens: false,
            };
            rows.insert(0, shuffle);
        }
        rows
    }

    /// Every track in the row `id`.
    fn tracks(&self, id: &str) -> Vec<Arc<Track>> {
        let lib = &self.lib;
        match id.split_once('\t') {
            Some((ALBUM, first)) => (lib.album_of(&TrackId::new(first)))
                .map_or_else(Vec::new, |i| lib.albums[i].tracks.clone()),
            Some((ARTIST, name)) => (lib.artists.iter().find(|a| a.name == name))
                .map_or_else(Vec::new, |a| a.tracks(lib)),
            Some((LIST, name)) => {
                (self.lists.iter().find(|l| l.0 == name)).map_or_else(Vec::new, |l| l.1.clone())
            }
            _ => lib.tracks.clone(),
        }
    }

    /// What the row `id` plays.
    pub fn plays(&self, id: &str) -> Option<Plays> {
        let (what, of) = id.split_once('\t')?;
        let (tracks, start, shuffled) = match what {
            SHUFFLE => (self.tracks(of), 0, true),
            TRACK => {
                let (file, holder) = of.split_once('\t')?;
                let tracks = self.tracks(holder);
                let start = tracks.iter().position(|t| t.id.as_str() == file)?;
                (tracks, start, false)
            }
            _ => (self.tracks(id), 0, false),
        };
        (!tracks.is_empty()).then_some(Plays {
            tracks,
            start,
            shuffled,
        })
    }

    /// What was asked for aloud: an artist, an album, a playlist or a song, the closest name
    /// first. Anything at all when nothing was named.
    pub fn asked(&self, words: &str) -> Option<Plays> {
        let lib = &self.lib;
        let all = |tracks: Vec<Arc<Track>>, shuffled| {
            (!tracks.is_empty()).then_some(Plays {
                tracks,
                start: 0,
                shuffled,
            })
        };
        if words.trim().is_empty() {
            return all(lib.tracks.clone(), true);
        }
        let same = |name: &str| crate::library::fold(name) == crate::library::fold(words);
        let list = |whole: bool| {
            let wanted = crate::library::fold(words);
            (self.lists.iter()).find(|(name, _)| match whole {
                true => same(name),
                false => crate::library::fold(name).contains(&wanted),
            })
        };
        if let Some((_, tracks)) = list(true) {
            return all(tracks.clone(), false);
        }
        let artists = lib.search_artists(words);
        let albums = lib.search_albums(words);
        let exact = |i: &&usize| same(&lib.albums[**i].title);
        if let Some(&i) = artists.iter().find(|&&i| same(&lib.artists[i].name)) {
            return all(lib.artists[i].tracks(lib), true);
        }
        if let Some(&i) = albums.iter().find(exact) {
            return all(lib.albums[i].tracks.clone(), false);
        }
        let songs = lib.search_tracks(words);
        if let Some(t) = songs.iter().find(|t| same(&t.title)) {
            return all(vec![t.clone()], false);
        }
        if let Some(&i) = artists.first() {
            return all(lib.artists[i].tracks(lib), true);
        }
        if let Some((_, tracks)) = list(false) {
            return all(tracks.clone(), false);
        }
        // Of the words of both the album and its artist.
        if let Some(&i) = albums.first() {
            return all(lib.albums[i].tracks.clone(), false);
        }
        all(songs, false)
    }
}
