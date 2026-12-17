//! The music library: reads tags from the chosen folders and groups tracks into albums.

use crate::source::TrackId;
use lofty::config::{GlobalOptions, ParseOptions, apply_global_options};
use lofty::file::{FileType, TaggedFile};
use lofty::prelude::*;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::UNIX_EPOCH;
use walkdir::{DirEntry, WalkDir};

pub const EXTENSIONS: [&str; 13] = [
    "flac", "wav", "aiff", "aif", "m4a", "mp3", "ogg", "oga", "caf", "aac", "mp4", "dsf", "dff",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Track {
    pub id: TrackId,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<u32>,
    pub disc: u32,
    pub number: u32,
    pub seconds: f64,
    pub rate: u32,
    /// `None` for lossy files.
    pub bits: Option<u32>,
    pub kbps: u32,
    pub codec: String,
    pub modified: u64,
    pub size: u64,
    /// When the track first showed up in the library, in Unix seconds.
    pub added: u64,
    /// Of a track of the PC on the phone: its folder, from the music folder on. Empty otherwise.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// Of a track of the PC on the phone: it shares its file with the rest of the album.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub inside: bool,
}

/// How faithful a file is to the recording, for the filters of the library.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Grade {
    HiRes,
    /// Lossless at CD quality.
    Lossless,
    Lossy,
}

impl Track {
    /// More than CD quality: DSD, or above 16 bits or 48 kHz.
    pub fn hi_res(&self) -> bool {
        self.bits
            .is_some_and(|b| b > 16 || b == 1 || (b == 16 && self.rate > 48_000))
    }

    /// Lossy files have no bit depth, so that alone tells them apart.
    pub fn grade(&self) -> Grade {
        match self.bits {
            None => Grade::Lossy,
            Some(_) if self.hi_res() => Grade::HiRes,
            Some(_) => Grade::Lossless,
        }
    }

    pub fn quality(&self) -> String {
        match self.bits {
            // Its name says the rate, and all of it has one bit.
            Some(1) => self.codec.clone(),
            Some(b) => format!(
                "{} {b} bits / {} kHz",
                self.codec,
                crate::output::khz(self.rate)
            ),
            None => format!("{} {} kbps", self.codec, self.kbps),
        }
    }

    fn album_key(&self) -> (String, String) {
        // Tracks without an album stay together by folder instead of forming one giant album.
        let album = if self.album.is_empty() {
            self.id
                .file()
                .and_then(Path::parent)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            fold(&self.album)
        };
        (fold(&self.album_artist), album)
    }
}

pub struct Album {
    pub title: String,
    pub artist: String,
    /// The people named in `artist`.
    pub credits: Vec<Credit>,
    pub year: Option<u32>,
    pub genre: String,
    pub added: u64,
    pub tracks: Vec<Arc<Track>>,
    search: String,
}

/// Where one person's name is in a line of names, and their place in [`Library::artists`].
#[derive(Clone, Debug, PartialEq)]
pub struct Credit {
    pub at: Range<usize>,
    pub artist: usize,
}

pub struct Artist {
    pub name: String,
    /// The albums where they are the main artist, newest first.
    pub albums: Vec<usize>,
    /// Their tracks on albums of others.
    pub guest: Vec<Arc<Track>>,
}

impl Artist {
    /// Their own albums' tracks, then those where they are a guest.
    pub fn tracks(&self, lib: &Library) -> Vec<Arc<Track>> {
        let own = self.albums.iter().flat_map(|&i| &lib.albums[i].tracks);
        own.chain(&self.guest).cloned().collect()
    }

    /// The picture for them: their newest album's, or that of an album they are on.
    pub fn cover<'a>(&'a self, lib: &'a Library) -> &'a TrackId {
        match (self.albums.first(), self.guest.first()) {
            (Some(&i), _) => lib.albums[i].cover_key(),
            (None, Some(t)) => lib
                .album_of(&t.id)
                .map_or(&t.id, |i| lib.albums[i].cover_key()),
            (None, None) => &lib.albums[0].tracks[0].id,
        }
    }
}

impl Album {
    pub fn seconds(&self) -> f64 {
        self.tracks.iter().map(|t| t.seconds).sum()
    }

    pub fn hi_res(&self) -> bool {
        self.tracks.iter().all(|t| t.hi_res())
    }

    /// The grade all its tracks share; `None` for a mixed album.
    pub fn grade(&self) -> Option<Grade> {
        let first = self.tracks.first()?.grade();
        self.tracks
            .iter()
            .all(|t| t.grade() == first)
            .then_some(first)
    }

    /// Identifies the album's cover. Stable while the files stay in place.
    pub fn cover_key(&self) -> &TrackId {
        &self.tracks[0].id
    }
}

#[derive(Default)]
pub struct Library {
    /// Sorted by artist, album, disc and number.
    pub tracks: Vec<Arc<Track>>,
    pub albums: Vec<Album>,
    /// Everyone named as an artist, guests too, by name.
    pub artists: Vec<Artist>,
    /// The place in `artists` of each [`artist_key`].
    people: HashMap<String, usize>,
    /// The people in each track's artist line.
    credits: HashMap<TrackId, Vec<Credit>>,
    /// Names with a comma that are one artist, as [`bare`] keys.
    whole: HashSet<String>,
    by_id: HashMap<TrackId, Arc<Track>>,
    album_of: HashMap<TrackId, usize>,
    /// Second copies of files in `tracks`. They can be played by id but are not listed.
    copies: Vec<Arc<Track>>,
    track_search: Vec<String>,
}

impl Library {
    pub fn new(mut tracks: Vec<Track>) -> Library {
        tidy_artists(&mut tracks);
        let whole = whole_names(&tracks);
        let mut groups: BTreeMap<(String, String), Vec<Arc<Track>>> = BTreeMap::new();
        for t in tracks {
            groups.entry(t.album_key()).or_default().push(Arc::new(t));
        }
        let mut lib = Library {
            whole,
            ..Default::default()
        };
        for (_, tracks) in groups {
            let (mut tracks, copies) = split_copies(tracks);
            tracks.sort_by(|a, b| (a.disc, a.number, &a.id).cmp(&(b.disc, b.number, &b.id)));
            let first = &tracks[0];
            let title = match first.album.as_str() {
                "" => first
                    .id
                    .file()
                    .and_then(Path::parent)
                    .and_then(|p| p.file_name())
                    .map_or("Sem álbum".into(), |n| n.to_string_lossy().into_owned()),
                a => a.to_string(),
            };
            let index = lib.albums.len();
            for t in &tracks {
                lib.album_of.insert(t.id.clone(), index);
                lib.by_id.insert(t.id.clone(), t.clone());
                lib.track_search
                    .push(fold(&format!("{} {} {}", t.title, t.artist, t.album)));
            }
            for t in copies {
                lib.album_of.insert(t.id.clone(), index);
                lib.by_id.insert(t.id.clone(), t.clone());
                lib.copies.push(t);
            }
            lib.tracks.extend(tracks.iter().cloned());
            let artist = first.album_artist.clone();
            lib.albums.push(Album {
                search: fold(&format!("{title} {artist}")),
                credits: Vec::new(),
                year: tracks.iter().find_map(|t| t.year),
                genre: first.genre.clone(),
                added: tracks.iter().map(|t| t.added).max().unwrap_or(0),
                title,
                artist,
                tracks,
            });
        }
        lib.credit_people();
        lib
    }

    /// Finds everyone in the album and track artist lines, with one spelling each: the most used.
    fn credit_people(&mut self) {
        let mut spellings: HashMap<String, BTreeMap<String, usize>> = HashMap::new();
        let mut lines: Vec<(&str, Vec<Range<usize>>)> = Vec::new();
        for album in &self.albums {
            lines.push((&album.artist, self.names_or_all(&album.artist)));
        }
        for t in self.tracks.iter().chain(&self.copies) {
            lines.push((&t.artist, split_names(&t.artist, &self.whole)));
        }
        for (text, names) in &lines {
            for r in names {
                let name = &text[r.clone()];
                *spellings
                    .entry(artist_key(name))
                    .or_default()
                    .entry(name.to_string())
                    .or_default() += 1;
            }
        }
        let mut artists: Vec<(String, String)> = spellings
            .into_iter()
            .filter_map(|(key, names)| {
                let best = names
                    .into_iter()
                    .max_by_key(|(name, uses)| (*uses, name.starts_with(char::is_uppercase)))?;
                Some((key, best.0))
            })
            .collect();
        artists.sort_by_cached_key(|(_, name)| (fold(name), name.clone()));
        let credit = |people: &HashMap<String, usize>, text: &str, names: &[Range<usize>]| {
            (names.iter())
                .map(|r| Credit {
                    at: r.clone(),
                    artist: people[&artist_key(&text[r.clone()])],
                })
                .collect::<Vec<_>>()
        };
        let people: HashMap<String, usize> = (artists.iter().enumerate())
            .map(|(i, (key, _))| (key.clone(), i))
            .collect();
        let mut lines = lines.into_iter();
        let album_credits: Vec<Vec<Credit>> = (lines.by_ref().take(self.albums.len()))
            .map(|(text, names)| credit(&people, text, &names))
            .collect();
        let ids = self.tracks.iter().chain(&self.copies).map(|t| t.id.clone());
        let credits: HashMap<TrackId, Vec<Credit>> = ids
            .zip(lines.map(|(text, names)| credit(&people, text, &names)))
            .collect();
        self.artists = (artists.into_iter())
            .map(|(_, name)| Artist {
                name,
                albums: Vec::new(),
                guest: Vec::new(),
            })
            .collect();
        for (index, (album, main)) in self.albums.iter_mut().zip(album_credits).enumerate() {
            for c in &main {
                let albums = &mut self.artists[c.artist].albums;
                if albums.last() != Some(&index) {
                    albums.push(index);
                }
            }
            for t in &album.tracks {
                for c in &credits[&t.id] {
                    let guest = &mut self.artists[c.artist].guest;
                    let new = guest.last().is_none_or(|g| g.id != t.id);
                    if new && !main.iter().any(|m| m.artist == c.artist) {
                        guest.push(t.clone());
                    }
                }
            }
            album.credits = main;
        }
        for artist in &mut self.artists {
            let albums = &self.albums;
            artist
                .albums
                .sort_by_key(|&i| std::cmp::Reverse(albums[i].year));
        }
        self.people = people;
        self.credits = credits;
    }

    /// The names in a line, or the whole line as one name when nothing is left after cutting it.
    fn names_or_all(&self, text: &str) -> Vec<Range<usize>> {
        let names = split_names(text, &self.whole);
        if names.is_empty() {
            std::iter::once(0..text.len()).collect()
        } else {
            names
        }
    }

    /// The people in a track's artist line.
    pub fn credits(&self, track: &Track) -> &[Credit] {
        let credits = self.credits.get(&track.id).map_or(&[][..], Vec::as_slice);
        // A track from before a rescan may have another line.
        let fits = credits
            .iter()
            .all(|c| track.artist.get(c.at.clone()).is_some());
        if fits { credits } else { &[] }
    }

    /// An artist by any spelling of their name. For a line of names, its first person.
    pub fn artist(&self, name: &str) -> Option<&Artist> {
        let index = self.people.get(&artist_key(name)).or_else(|| {
            let first = split_names(name, &self.whole).into_iter().next()?;
            self.people.get(&artist_key(&name[first]))
        })?;
        Some(&self.artists[*index])
    }

    /// The names of the people in a line of names, as the library spells them.
    pub fn people_of(&self, text: &str) -> Vec<String> {
        (self.names_or_all(text).into_iter())
            .map(|r| match self.people.get(&artist_key(&text[r.clone()])) {
                Some(&i) => self.artists[i].name.clone(),
                None => text[r].to_string(),
            })
            .collect()
    }

    /// Whether someone is on a track, named on it or as its album's artist.
    pub fn is_on(&self, artist: usize, track: &Track) -> bool {
        let album = self.album_of(&track.id).map(|i| &self.albums[i].credits);
        (self.credits(track).iter())
            .chain(album.into_iter().flatten())
            .any(|c| c.artist == artist)
    }

    /// The first person in a line of names, keeping whole the names with a comma that are one
    /// artist, such as "Tyler, The Creator".
    pub fn first_name<'a>(&self, line: &'a str) -> &'a str {
        let first = split_names(line, &self.whole).into_iter().next();
        first.map_or(line.trim(), |r| &line[r])
    }

    /// The place of an artist in `artists`.
    pub fn artist_index(&self, name: &str) -> Option<usize> {
        let artist = self.artist(name)?;
        self.people.get(&artist_key(&artist.name)).copied()
    }

    /// Every file that was read, for the index on disk and the next scan. What servers have is
    /// not here.
    pub fn files(&self) -> Vec<Arc<Track>> {
        let mut all = self.everything();
        all.retain(|t| !t.id.is_server());
        all
    }

    /// The files and what servers have, the copies too.
    pub fn everything(&self) -> Vec<Arc<Track>> {
        self.tracks.iter().chain(&self.copies).cloned().collect()
    }

    /// Whether a scan found exactly what is already here.
    pub fn is_made_of(&self, tracks: &[Track]) -> bool {
        tracks.len() == self.by_id.keys().filter(|id| !id.is_server()).count()
            && tracks
                .iter()
                .all(|t| self.track(&t.id).is_some_and(|known| **known == *t))
    }

    pub fn track(&self, id: &TrackId) -> Option<&Arc<Track>> {
        self.by_id.get(id)
    }

    pub fn album_of(&self, id: &TrackId) -> Option<usize> {
        self.album_of.get(id).copied()
    }

    /// Every word must match, in any order, ignoring case and accents.
    pub fn search_albums(&self, query: &str) -> Vec<usize> {
        let words = fold(query);
        (0..self.albums.len())
            .filter(|&i| matches(&self.albums[i].search, &words))
            .collect()
    }

    /// Indexes into `artists`, in their order.
    pub fn search_artists(&self, query: &str) -> Vec<usize> {
        let words = fold(query);
        (0..self.artists.len())
            .filter(|&i| matches(&fold(&self.artists[i].name), &words))
            .collect()
    }

    pub fn search_tracks(&self, query: &str) -> Vec<Arc<Track>> {
        let words = fold(query);
        self.tracks
            .iter()
            .zip(&self.track_search)
            .filter(|(_, s)| matches(s, &words))
            .map(|(t, _)| t.clone())
            .collect()
    }
}

/// Separates files that were saved twice, such as "Song.flac" and "Song (1).flac". The one with the
/// shortest name is kept, and a file of this device before one of a server. All the tracks must be
/// from the same album.
fn split_copies(tracks: Vec<Arc<Track>>) -> (Vec<Arc<Track>>, Vec<Arc<Track>>) {
    let key = |t: &Track| (t.disc, t.number, fold(&t.title), t.size);
    let rank = |t: &Track| {
        let length = t.id.path().map_or(0, |p| p.as_os_str().len());
        (t.id.is_server(), length, t.id.clone())
    };
    let mut best = HashMap::new();
    for t in &tracks {
        let rank = rank(t);
        let kept = best.entry(key(t)).or_insert_with(|| rank.clone());
        if rank < *kept {
            *kept = rank;
        }
    }
    tracks
        .into_iter()
        .partition(|t| t.size == 0 || best[&key(t)].2 == t.id)
}

/// Finds whose album each track is on. Many files list every guest as the album's artist, which
/// would split albums and fill the artist list with one-song entries.
fn tidy_artists(tracks: &mut [Track]) {
    for t in tracks.iter_mut() {
        if let Some(name) = artist_in_file_name(t) {
            t.album_artist = name;
        }
    }
    join_guests(tracks);
    // One spelling for each artist: the most used one.
    let mut spellings: HashMap<String, BTreeMap<String, usize>> = HashMap::new();
    for t in tracks.iter() {
        *spellings
            .entry(artist_key(&t.album_artist))
            .or_default()
            .entry(t.album_artist.clone())
            .or_default() += 1;
    }
    for t in tracks {
        let best = spellings[&artist_key(&t.album_artist)]
            .iter()
            .max_by_key(|(name, uses)| (**uses, name.starts_with(char::is_uppercase), *name));
        if let Some((name, _)) = best {
            t.album_artist.clone_from(name);
        }
    }
}

/// Equal for names that differ only in case, accents or commas.
pub fn artist_key(name: &str) -> String {
    fold(name).replace(',', "")
}

/// Where each name is in a line such as "Ana, Rui/ Bia;Gil". Names end at a comma, a semicolon or a
/// slash with a space after it, so "AC/DC" is one. A run of them is kept as one name when it is in
/// `whole` ("Ryu, the Runner"). "&" and " e " are not cut: they join duos such as "Djadja & Dinaz".
pub fn split_names(text: &str, whole: &HashSet<String>) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let mut from = 0;
    for (i, c) in text.char_indices() {
        let slash = c == '/' && text[i + 1..].starts_with(char::is_whitespace);
        if matches!(c, ',' | ';') || slash {
            parts.push(from..i);
            from = i + 1;
        }
    }
    parts.push(from..text.len());
    let parts: Vec<Range<usize>> = (parts.into_iter())
        .map(|r| trimmed(text, r))
        .filter(|r| !r.is_empty())
        .collect();
    let mut names = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let end = (i + 1..parts.len())
            .rev()
            .find(|&j| whole.contains(&bare(&text[parts[i].start..parts[j].end])))
            .unwrap_or(i);
        names.push(parts[i].start..parts[end].end);
        i = end + 1;
    }
    names
}

fn trimmed(text: &str, r: Range<usize>) -> Range<usize> {
    let part = &text[r.clone()];
    let start = r.start + part.len() - part.trim_start().len();
    start..(r.end - (part.len() - part.trim_end().len())).max(start)
}

/// Only the letters and digits of a name, in words: "N.A.N.A." and "N.A.N.A" are the same.
fn bare(name: &str) -> String {
    let folded = fold(name);
    let words: Vec<&str> = (folded.split(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

/// The names with a comma that are one artist: those of album artists and of artist folders, unless
/// every part is an artist by itself, as in "Ana, Bia" for an album the two made together.
fn whole_names(tracks: &[Track]) -> HashSet<String> {
    let mut names: HashSet<&str> = HashSet::new();
    for t in tracks {
        names.insert(&t.album_artist);
        let folder = t.id.file().and_then(Path::parent).and_then(Path::parent);
        if let Some(name) = folder.and_then(Path::file_name).and_then(|n| n.to_str()) {
            names.insert(name);
        }
    }
    let known: HashSet<String> = names.iter().map(|n| bare(n)).collect();
    let none = HashSet::new();
    (names.into_iter())
        .filter(|name| {
            let parts = split_names(name, &none);
            parts.len() > 1
                && !parts
                    .iter()
                    .all(|r| known.contains(&bare(&name[r.clone()])))
        })
        .map(bare)
        .collect()
}

/// "Ana, Rui/ Bia" gives "Ana", then "Ana, Rui", then all of it. Where a name itself ends cannot be
/// told from the text alone: "Ana, the Cat" may be one artist.
fn leading_names(names: &str) -> impl Iterator<Item = &str> {
    names
        .char_indices()
        .filter(|&(i, c)| matches!(c, ',' | '/' | ';') && names[i + 1..].starts_with(' '))
        .map(|(i, _)| names[..i].trim_end())
        .chain([names])
}

/// The main artist when the file is called "Artist - Title" and the tag begins with that artist.
fn artist_in_file_name(t: &Track) -> Option<String> {
    let stem = t.id.path()?.file_stem()?.to_string_lossy();
    let key = artist_key(stem.split_once(" - ")?.0);
    leading_names(&t.album_artist)
        .find(|n| artist_key(n) == key)
        .map(str::to_string)
}

/// Tracks of the same album and folder whose artists begin with the same names get just those
/// names: "Ana, Rui" and "Ana, Bia" become "Ana".
fn join_guests(tracks: &mut [Track]) {
    let mut groups: HashMap<(PathBuf, String, String), Vec<usize>> = HashMap::new();
    for (i, t) in tracks.iter().enumerate() {
        let Some(folder) = t.id.file().and_then(Path::parent) else {
            continue;
        };
        if t.album.is_empty() {
            continue;
        }
        let first = leading_names(&t.album_artist).next().unwrap_or_default();
        groups
            .entry((folder.to_path_buf(), fold(&t.album), artist_key(first)))
            .or_default()
            .push(i);
    }
    for group in groups.into_values() {
        // A band's own name may have a comma, so keep every name they share, not only the first.
        let shared = leading_names(&tracks[group[0]].album_artist)
            .filter(|name| {
                group.iter().all(|&i| {
                    leading_names(&tracks[i].album_artist)
                        .any(|other| artist_key(other) == artist_key(name))
                })
            })
            .last()
            .map(str::to_string);
        if let Some(artist) = shared {
            for i in group {
                tracks[i].album_artist.clone_from(&artist);
            }
        }
    }
}

fn matches(text: &str, words: &str) -> bool {
    words.split_whitespace().all(|w| text.contains(w))
}

/// Lower case without accents, for searching and grouping.
pub fn fold(s: &str) -> String {
    s.trim()
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            '’' => '\'',
            c => c,
        })
        .collect()
}

pub enum ScanEvent {
    Progress(usize),
    Done {
        tracks: Vec<Track>,
        /// The files that could not be read, and why, in words for the listener.
        unreadable: Vec<(PathBuf, String)>,
    },
}

/// Finds the files that only changed place: gone from `old`, and the same in all but the path as
/// one in `new`. When two could be meant, neither is taken.
pub fn relink(old: &[Arc<Track>], new: &[Track]) -> HashMap<TrackId, TrackId> {
    type Key<'a> = (u64, u64, &'a str, u32, u32);
    fn only<'a>(tracks: impl Iterator<Item = &'a Track>) -> HashMap<Key<'a>, Option<&'a TrackId>> {
        let mut all = HashMap::new();
        for t in tracks.filter(|t| t.size > 0) {
            let key = (t.size, t.seconds.to_bits(), &*t.title, t.disc, t.number);
            all.entry(key)
                .and_modify(|id| *id = None)
                .or_insert(Some(&t.id));
        }
        all
    }
    let here: HashSet<&TrackId> = new.iter().map(|t| &t.id).collect();
    let gone = only(old.iter().map(|t| &**t).filter(|t| !here.contains(&t.id)));
    if gone.is_empty() {
        return HashMap::new();
    }
    let places = only(new.iter());
    let mut moved: HashMap<TrackId, TrackId> = (gone.into_iter())
        .filter_map(|(key, id)| Some((id?.clone(), (*places.get(&key)?)?.clone())))
        .collect();
    // A file without tags is called by its name, and a new name changes its title too. It is still
    // the same file when nothing else in it is different.
    type Bare = (u64, u64, u64);
    fn bare<'a>(tracks: impl Iterator<Item = &'a Track>) -> HashMap<Bare, Option<&'a TrackId>> {
        let mut all = HashMap::new();
        for t in tracks.filter(|t| t.size > 0 && t.modified > 0) {
            let key = (t.size, t.seconds.to_bits(), t.modified);
            all.entry(key)
                .and_modify(|id| *id = None)
                .or_insert(Some(&t.id));
        }
        all
    }
    let was: HashSet<&TrackId> = old.iter().map(|t| &t.id).collect();
    let taken: HashSet<TrackId> = moved.values().cloned().collect();
    let left =
        (old.iter().map(|t| &**t)).filter(|t| !here.contains(&t.id) && !moved.contains_key(&t.id));
    let left = bare(left);
    let fresh = (new.iter()).filter(|t| !was.contains(&t.id) && !taken.contains(&t.id));
    let fresh = bare(fresh);
    let renamed: Vec<(TrackId, TrackId)> = (left.into_iter())
        .filter_map(|(key, id)| Some((id?.clone(), (*fresh.get(&key)?)?.clone())))
        .collect();
    moved.extend(renamed);
    moved
}

/// For each thread that reads tags: the usual limit refuses files with a large cover.
pub fn allow_large_covers() {
    apply_global_options(GlobalOptions::new().allocation_limit(64 * 1024 * 1024));
}

type Walk = Box<dyn Iterator<Item = walkdir::Result<DirEntry>>>;

/// Reads the folders. Files that did not change since `known` are not opened again.
pub fn scan(folders: &[PathBuf], known: Vec<Arc<Track>>, now: u64, events: &Sender<ScanEvent>) {
    let walk = |folder: &Path| Box::new(WalkDir::new(folder).into_iter()) as Walk;
    scan_with(walk, folders, known, now, events);
}

fn scan_with(
    walk: impl Fn(&Path) -> Walk,
    folders: &[PathBuf],
    known: Vec<Arc<Track>>,
    now: u64,
    events: &Sender<ScanEvent>,
) {
    allow_large_covers();
    // A file with a whole album has many.
    let mut files: HashMap<PathBuf, Vec<Arc<Track>>> = HashMap::new();
    for t in known {
        if let Some(path) = t.id.file() {
            files.entry(path.to_path_buf()).or_default().push(t);
        }
    }
    let known = files;
    let mut found: BTreeMap<PathBuf, Vec<Track>> = BTreeMap::new();
    let mut unreadable: Vec<(PathBuf, String)> = Vec::new();
    for folder in folders {
        // Whether everything in the folder was seen, so that what is missing was really deleted.
        let mut complete = folder.is_dir();
        let entries = complete.then(|| walk(folder));
        let mut sheets = Vec::new();
        for entry in entries.into_iter().flatten() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    if complete {
                        crate::log::write(&format!("part of a music folder was not read: {e}"));
                    }
                    complete = false;
                    continue;
                }
            };
            let path = entry.path();
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            // What Android keeps in its trash stays in the folder under such a name.
            let trashed = (entry.file_name().to_string_lossy()).starts_with(".trashed-");
            if ext == "cue" && !trashed && !entry.file_type().is_dir() {
                sheets.push(path.to_path_buf());
                continue;
            }
            let disc = ext == "iso";
            if !(disc || EXTENSIONS.contains(&ext.as_str()))
                || trashed
                || entry.file_type().is_dir()
                || found.contains_key(path)
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                complete = false;
                continue;
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let old = known.get(path).map_or(&[][..], Vec::as_slice);
            let whole = || old.iter().find(|t| t.id.path().is_some());
            let same = |t: &&Arc<Track>| t.modified == modified && t.size == meta.len();
            let reading = || match whole().filter(same) {
                Some(t) => Ok(vec![Track::clone(t)]),
                None if disc => read_disc(path),
                None => Ok(vec![read(path)?]),
            };
            let mut tracks = match guarded(reading) {
                Ok(tracks) => tracks,
                Err(Unread::Gone) => {
                    complete = false;
                    continue;
                }
                Err(Unread::Because(reason)) => {
                    unreadable.push((path.to_path_buf(), reason.into()));
                    // It may only be in use. With its old date it is read again next time.
                    if !old.is_empty() {
                        let old = old.iter().map(|t| Track::clone(t)).collect();
                        found.insert(path.to_path_buf(), old);
                    }
                    continue;
                }
            };
            let added = old.iter().map(|t| t.added).min().unwrap_or(now);
            for t in &mut tracks {
                (t.modified, t.added) = (modified, added);
                if !disc {
                    t.size = meta.len();
                }
            }
            // Only a long file may have an album inside.
            if let [one] = &tracks[..]
                && one.seconds > 600.0
            {
                let cut = catch_unwind(|| crate::cue::cut_by_itself(one)).unwrap_or_default();
                if !cut.is_empty() {
                    tracks = cut;
                }
            }
            if tracks.is_empty() {
                continue;
            }
            found.insert(path.to_path_buf(), tracks);
            if found.len().is_multiple_of(25) {
                let _ = events.send(ScanEvent::Progress(found.len()));
            }
        }
        for sheet in sheets {
            let Some(dir) = sheet.parent() else { continue };
            let here: Vec<PathBuf> = (found.keys())
                .filter(|p| p.parent() == Some(dir))
                .cloned()
                .collect();
            let whole = |path: &Path| match &found.get(path)?[..] {
                [one] if one.id.path().is_some() => Some(one.clone()),
                _ => None,
            };
            let cut = catch_unwind(AssertUnwindSafe(|| {
                crate::cue::cut_beside(&sheet, &here, whole)
            }));
            found.extend(cut.unwrap_or_default());
        }
        let mut missing: Vec<(&PathBuf, &Vec<Arc<Track>>)> = known
            .iter()
            .filter(|(path, _)| path.starts_with(folder) && !found.contains_key(*path))
            .collect();
        let gone: HashSet<&PathBuf> = if complete {
            missing.iter().map(|m| m.0).collect()
        } else {
            // Windows finds a file by its old name when only upper and lower case changed.
            let lower = |p: &Path| p.to_string_lossy().to_lowercase();
            let names: HashSet<String> = found.keys().map(|p| lower(p)).collect();
            (missing.iter().map(|m| m.0))
                .filter(|p| matches!(p.try_exists(), Ok(false)) || names.contains(&lower(p)))
                .collect()
        };
        // Asked last: a drive unplugged at any moment until now should not empty the library.
        if folder.is_dir() {
            missing.retain(|(path, _)| !gone.contains(path));
        } else {
            unreadable.retain(|(path, _)| !path.starts_with(folder));
        }
        for (path, tracks) in missing {
            let tracks = tracks.iter().map(|t| Track::clone(t)).collect();
            found.insert(path.clone(), tracks);
        }
    }
    if let Some((path, reason)) = unreadable.first() {
        crate::log::write(&format!(
            "{} files could not be read, the first is {}: {reason}",
            unreadable.len(),
            path.display()
        ));
    }
    let _ = events.send(ScanEvent::Done {
        tracks: found.into_values().flatten().collect(),
        unreadable,
    });
}

#[derive(Debug, PartialEq)]
pub enum Unread {
    /// Deleted since it was listed, or its drive is gone.
    Gone,
    Because(&'static str),
}

const DAMAGED: Unread = Unread::Because("O arquivo está danificado ou não é de música");

impl From<std::io::Error> for Unread {
    fn from(e: std::io::Error) -> Unread {
        Unread::of(&e)
    }
}

impl Unread {
    fn of(e: &std::io::Error) -> Unread {
        // Windows: another program has the file open, or a part of it.
        if matches!(e.raw_os_error(), Some(32 | 33)) {
            return Unread::Because("O arquivo está sendo usado por outro programa");
        }
        match e.kind() {
            ErrorKind::NotFound => Unread::Gone,
            ErrorKind::PermissionDenied => Unread::Because("O Windows não deixa abrir o arquivo"),
            // The file ended too early or makes no sense: the disk itself is fine.
            _ if e.raw_os_error().is_none() => DAMAGED,
            _ => Unread::Because("O disco não conseguiu ler o arquivo"),
        }
    }
}

/// One strange file must not stop the scan.
pub fn guarded<T>(read: impl FnOnce() -> Result<T, Unread>) -> Result<T, Unread> {
    catch_unwind(AssertUnwindSafe(read)).unwrap_or(Err(DAMAGED))
}

/// The tracks of the image of a SACD; none when it is of another kind of disc.
fn read_disc(path: &Path) -> Result<Vec<Track>, Unread> {
    match crate::sacd::tracks(path) {
        Ok(tracks) => Ok(tracks.unwrap_or_default()),
        Err(e) => {
            crate::log::write(&format!("{}: {e:#}", path.display()));
            let io = e.downcast_ref::<std::io::Error>();
            Err(io.map_or(DAMAGED, Unread::of))
        }
    }
}

pub fn read(path: &Path) -> Result<Track, Unread> {
    if std::fs::File::open(path)?.metadata()?.len() == 0 {
        return Err(Unread::Because("O arquivo está vazio"));
    }
    let dsd = match crate::dsd::head_of(path) {
        Some(Ok(head)) => Some(head),
        Some(Err(e)) => {
            crate::log::write(&format!("{}: {e:#}", path.display()));
            return Err(DAMAGED);
        }
        None => None,
    };
    let options = ParseOptions::new().read_cover_art(false);
    let file = crate::dsd::tags(path, options).map_err(|e| {
        (e.chain())
            .find_map(|e| e.downcast_ref::<std::io::Error>())
            .map_or(DAMAGED, Unread::of)
    })?;
    let stem = path.file_stem().unwrap_or_default();
    let mut track = describe(&file, &stem.to_string_lossy());
    track.id = TrackId::local(path);
    if let Some(head) = dsd {
        (track.rate, track.bits) = (head.rate, Some(1));
        (track.seconds, track.kbps) = (head.seconds(), head.kbps());
        track.codec = crate::dsd::name(head.rate);
    }
    Ok(track)
}

/// What the tags of a file say. `stem` is its name, for when they say nothing.
pub fn describe(file: &TaggedFile, stem: &str) -> Track {
    let props = file.properties();
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let text = |key: ItemKey| {
        tag.and_then(|t| t.get_string(key))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let or = |value: String, other: &str| {
        if value.is_empty() {
            other.to_string()
        } else {
            value
        }
    };
    let artist = or(text(ItemKey::TrackArtist), "Artista desconhecido");
    let codec = match file.file_type() {
        FileType::Flac => "FLAC",
        FileType::Wav => "WAV",
        FileType::Aiff => "AIFF",
        FileType::Mpeg => "MP3",
        FileType::Vorbis => "Vorbis",
        FileType::Opus => "Opus",
        FileType::Aac => "AAC",
        // An MP4 file with a bit depth holds ALAC; AAC has none.
        FileType::Mp4 if props.bit_depth().is_some() => "ALAC",
        FileType::Mp4 => "AAC",
        _ => "Áudio",
    };
    let lossless = matches!(codec, "FLAC" | "WAV" | "AIFF" | "ALAC");
    let year = [ItemKey::RecordingDate, ItemKey::Year, ItemKey::ReleaseDate]
        .into_iter()
        .find_map(|k| text(k).get(..4)?.parse().ok());
    Track {
        title: or(text(ItemKey::TrackTitle), stem),
        album: text(ItemKey::AlbumTitle),
        album_artist: or(text(ItemKey::AlbumArtist), &artist),
        artist,
        genre: text(ItemKey::Genre),
        year,
        disc: tag.and_then(|t| t.disk()).unwrap_or(1),
        number: tag.and_then(|t| t.track()).unwrap_or(0),
        seconds: props.duration().as_secs_f64(),
        rate: props.sample_rate().unwrap_or(0),
        bits: props.bit_depth().filter(|_| lossless).map(u32::from),
        kbps: props.audio_bitrate().unwrap_or(0),
        codec: codec.into(),
        ..Default::default()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::decode::tests::{ffmpeg, noise, temp, write_wav};

    fn track(artist: &str, album: &str, number: u32, title: &str) -> Track {
        Track {
            id: TrackId::new(format!("C:/m/{artist}/{album}/{number}.flac")),
            title: title.into(),
            artist: artist.into(),
            album_artist: artist.into(),
            album: album.into(),
            number,
            ..Default::default()
        }
    }

    #[test]
    fn groups_sorts_and_searches() {
        let lib = Library::new(vec![
            track("João", "Manhã", 2, "Segunda"),
            track("joão", "Manhã ", 1, "Primeira"),
            track("Ana", "Céu", 1, "Maré"),
        ]);
        assert_eq!(lib.albums.len(), 2);
        assert_eq!(lib.artists.len(), 2);
        let manha = &lib.albums[lib.search_albums("manha JOAO")[0]];
        assert_eq!(manha.tracks[0].title, "Primeira");
        assert_eq!(lib.search_tracks("mare")[0].artist, "Ana");
        assert!(lib.search_tracks("mare joao").is_empty());
        assert_eq!(lib.search_artists("JOAO"), [1]);
        assert_eq!(lib.search_artists("a").len(), 2);
        assert!(lib.search_artists("manha").is_empty());
    }

    #[test]
    fn guests_do_not_split_an_album() {
        let at = |folder: &str, artist: &str, album: &str, number| Track {
            id: TrackId::new(format!("C:/m/{folder}/{artist} {number}.mp3")),
            ..track(artist, album, number, "t")
        };
        let lib = Library::new(vec![
            at("x", "Lua, the Cat, Rui", "Um", 2),
            at("x", "Lua, the Cat, Bia, Rui", "Um", 3),
            at("x", "Lua, the Cat", "Um", 1),
            // Same title, but someone else's album.
            at("x", "Zeca, Rui", "Um", 1),
            // Another album, and another folder.
            at("x", "Lua, the Cat, Rui", "Dois", 1),
            at("y", "Lua, the Cat, Bia", "Um", 1),
        ]);
        assert_eq!(lib.albums.len(), 4);
        let joined = &lib.albums[0];
        assert_eq!(
            (joined.artist.as_str(), joined.tracks.len()),
            ("Lua, the Cat", 3)
        );
        let numbers: Vec<u32> = joined.tracks.iter().map(|t| t.number).collect();
        assert_eq!(numbers, [1, 2, 3]);
        // The guests are still shown on each track.
        assert_eq!(joined.tracks[1].artist, "Lua, the Cat, Rui");

        // What was joined is what gets saved; a track that arrives later must still fit in.
        let mut saved: Vec<Track> = joined.tracks.iter().map(|t| Track::clone(t)).collect();
        saved.push(at("x", "Lua, the Cat, Gil", "Um", 4));
        let lib = Library::new(saved);
        assert_eq!((lib.albums.len(), lib.albums[0].tracks.len()), (1, 4));
    }

    #[test]
    fn the_file_name_tells_the_main_artist() {
        let at = |file: &str, artist: &str, album: &str| Track {
            id: TrackId::new(format!("C:/m/{file}.flac")),
            ..track(artist, album, 1, file)
        };
        let lib = Library::new(vec![
            at("Lua, the Cat - A", "Lua, the Cat/ Rui/ Bia", "A"),
            at("Lua, the Cat - B", "Lua, the Cat, Gil", "B"),
            at("Lua the Cat - C", "Lua the Cat", "C"),
            at("LUA, THE CAT - D", "LUA, THE CAT", "D"),
            at("Rui - E", "Rui, Lua, the Cat", "E"),
            // Nothing in the name confirms where the artist ends, so these stay whole.
            at("01 Mar", "Sol, Mar & Céu", "F"),
            at("Sol, Mar & Céu - Rio", "Sol, Mar & Céu", "G"),
            at("Bia - Sal", "Vários artistas", "H"),
            at("AC/DC", "AC/DC", "I"),
        ]);
        let artists: Vec<(&str, usize, usize)> = lib
            .artists
            .iter()
            .map(|a| (a.name.as_str(), a.albums.len(), a.guest.len()))
            .collect();
        assert_eq!(
            artists,
            [
                ("AC/DC", 1, 0),
                ("Bia", 0, 1),
                ("Gil", 0, 1),
                ("Lua, the Cat", 4, 1),
                ("Rui", 1, 1),
                ("Sol, Mar & Céu", 2, 0),
                ("Vários artistas", 1, 0),
            ]
        );
        // Every track leads to an artist that exists.
        for t in &lib.tracks {
            assert_eq!(lib.artist(&t.album_artist).unwrap().name, t.album_artist);
        }
        // Reading back what was saved changes nothing.
        let mut saved: Vec<Track> = lib.files().iter().map(|t| Track::clone(t)).collect();
        assert!(lib.is_made_of(&saved));
        assert_eq!(Library::new(saved.clone()).tracks, lib.tracks);
        // One track less, or one that is different, is a change.
        assert!(!lib.is_made_of(&saved[1..]));
        saved[0].title = "outro".into();
        assert!(!lib.is_made_of(&saved));
    }

    #[test]
    fn a_line_of_artists_is_cut_into_people() {
        let whole: HashSet<String> = [bare("Ryu, the Runner")].into();
        let names = |text: &str| -> Vec<String> {
            let cut = split_names(text, &whole);
            cut.into_iter().map(|r| text[r].to_string()).collect()
        };
        assert_eq!(
            names("Ryu, the Runner;Plumasdecera;Salve Crazy"),
            ["Ryu, the Runner", "Plumasdecera", "Salve Crazy"]
        );
        assert_eq!(
            names("Plumasdecera, Big Rush, iknowfelipe, Blamecrxz"),
            ["Plumasdecera", "Big Rush", "iknowfelipe", "Blamecrxz"]
        );
        assert_eq!(names("Murillo e LT no Beat"), ["Murillo e LT no Beat"]);
        assert_eq!(
            names("Kyan, MU540, Tasha & Tracie"),
            ["Kyan", "MU540", "Tasha & Tracie"]
        );
        assert_eq!(
            names("Aklipe44/ RYU, THE RUNNER/ WMBR"),
            ["Aklipe44", "RYU, THE RUNNER", "WMBR"]
        );
        assert_eq!(names("AC/DC"), ["AC/DC"]);
        assert_eq!(names(" Ana ,, Bia "), ["Ana", "Bia"]);
        assert!(names("").is_empty());
    }

    #[test]
    fn a_guest_is_an_artist_too() {
        let at = |folder: &str, artist: &str, album_artist: &str, album: &str, title: &str| Track {
            id: TrackId::new(format!("C:/m/{folder}/{album}/{title}.flac")),
            album_artist: album_artist.into(),
            ..track(artist, album, 1, title)
        };
        let lib = Library::new(vec![
            at(
                "Ryu, the Runner",
                "Ryu, the Runner, Big Rush",
                "Ryu, the Runner",
                "Adulto",
                "a",
            ),
            at(
                "Plumas",
                "Plumasdecera, Big Rush, iknowfelipe",
                "Plumasdecera",
                "Céu",
                "b",
            ),
            at(
                "Plumas",
                "Plumasdecera, BIG RUSH",
                "Plumasdecera",
                "Céu",
                "c",
            ),
            at(
                "Plumas",
                "Plumasdecera, Bíg Rush",
                "Plumasdecera",
                "Céu",
                "d",
            ),
            at("Duo", "Ana, Bia", "Ana, Bia", "Juntas", "e"),
            at("Ana", "Ana", "Ana", "Só", "f"),
            at("Bia", "Bia", "Bia", "Também", "g"),
        ]);
        // The albums are as before: one for each album artist.
        assert_eq!(lib.albums.len(), 5);
        let names: Vec<&str> = lib.artists.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Ana",
                "Bia",
                "Big Rush",
                "iknowfelipe",
                "Plumasdecera",
                "Ryu, the Runner"
            ]
        );
        let rush = lib.artist("big rush").unwrap();
        assert!(rush.albums.is_empty());
        let titles: Vec<&str> = rush.guest.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["b", "c", "d", "a"]);
        assert_eq!(rush.tracks(&lib).len(), 4);
        // An album made by two belongs to both.
        assert_eq!(lib.artist("Ana").unwrap().albums.len(), 2);
        assert_eq!(lib.artist("Bia").unwrap().albums.len(), 2);
        // Each name on a track leads to its person.
        let b = &rush.guest[0];
        let people: Vec<&str> = (lib.credits(b).iter())
            .map(|c| lib.artists[c.artist].name.as_str())
            .collect();
        assert_eq!(people, ["Plumasdecera", "Big Rush", "iknowfelipe"]);
        assert_eq!(&b.artist[lib.credits(b)[1].at.clone()], "Big Rush");
        assert_eq!(lib.search_artists("rush").len(), 1);
        let ryu = lib.artist_index("Ryu, the Runner").unwrap();
        assert!(lib.is_on(ryu, &rush.guest[3]));
        assert!(!lib.is_on(ryu, b));
    }

    #[test]
    fn a_file_saved_twice_is_listed_once() {
        let at = |file: &str, size| Track {
            id: TrackId::new(format!("C:/m/{file}.flac")),
            size,
            ..track("Ana", "Céu", 1, "Maré")
        };
        // The third has the same name and number, but is not the same file.
        let lib = Library::new(vec![
            at("Maré (1)", 9),
            at("Maré", 9),
            at("Maré ao vivo", 7),
        ]);
        let (kept, copy) = (at("Maré", 9).id, at("Maré (1)", 9).id);
        assert_eq!(lib.tracks.len(), 2);
        assert_eq!(lib.albums[0].tracks.len(), 2);
        assert!(lib.tracks.iter().any(|t| t.id == kept));
        // A playlist or queue that has the copy still finds it, and it stays in the index.
        assert_eq!(lib.track(&copy).unwrap().id, copy);
        assert_eq!(lib.album_of(&copy), Some(0));
        assert_eq!(lib.files().len(), 3);
    }

    /// Prints how a real `library.json` is grouped. Only reads it.
    #[test]
    #[ignore = "needs SIXHZ_LIBRARY"]
    fn show_albums() {
        let path = std::env::var("SIXHZ_LIBRARY").unwrap_or_default();
        let Ok(text) = std::fs::read(path) else {
            eprintln!("SIXHZ_LIBRARY not set, skipping");
            return;
        };
        let mut tracks: Vec<Track> = serde_json::from_slice(&text).unwrap();
        // Optionally reads a music folder first, as the app would on its next scan.
        if let Some(folder) = std::env::var_os("SIXHZ_SCAN") {
            let (tx, rx) = std::sync::mpsc::channel();
            let known = tracks.into_iter().map(Arc::new).collect();
            scan(&[folder.into()], known, 0, &tx);
            let Some(ScanEvent::Done {
                tracks: found,
                unreadable,
            }) = rx.try_iter().last()
            else {
                panic!("the scan did not finish");
            };
            println!(
                "{} files read, {} unreadable",
                found.len(),
                unreadable.len()
            );
            tracks = found;
        }
        let lib = Library::new(tracks);
        // Optionally keeps the result, for scripts that need to know the groups.
        if let Some(out) = std::env::var_os("SIXHZ_TIDY") {
            let files = lib.files();
            let plain: Vec<&Track> = files.iter().map(|t| &**t).collect();
            std::fs::write(out, serde_json::to_vec(&plain).unwrap()).unwrap();
        }
        println!("{} artists, {} albums", lib.artists.len(), lib.albums.len());
        println!("{} tracks, {} copies", lib.tracks.len(), lib.copies.len());
        for a in &lib.albums {
            println!("{} | {} | {} tracks", a.artist, a.title, a.tracks.len());
            for t in &a.tracks {
                println!("  {}-{} {}", t.disc, t.number, t.title);
            }
        }
    }

    #[test]
    fn grades_put_cd_quality_apart_from_hi_res_and_lossy() {
        let g = |codec: &str, bits, rate| {
            Track {
                codec: codec.into(),
                bits,
                rate,
                ..Default::default()
            }
            .grade()
        };
        assert_eq!(g("FLAC", Some(16), 48_000), Grade::Lossless);
        assert_eq!(g("FLAC", Some(16), 96_000), Grade::HiRes);
        assert_eq!(g("WAV", Some(24), 44_100), Grade::HiRes);
        assert_eq!(g("ALAC", Some(16), 44_100), Grade::Lossless);
        assert_eq!(g("MP3", None, 44_100), Grade::Lossy);
        assert_eq!(g("AAC", None, 96_000), Grade::Lossy);
    }

    #[test]
    fn a_mixed_album_has_no_grade() {
        let t = |bits| {
            Arc::new(Track {
                bits,
                rate: 44_100,
                ..Default::default()
            })
        };
        let album = |tracks| Album {
            title: String::new(),
            artist: String::new(),
            credits: Vec::new(),
            year: None,
            genre: String::new(),
            added: 0,
            tracks,
            search: String::new(),
        };
        assert_eq!(
            album(vec![t(Some(24)), t(Some(24))]).grade(),
            Some(Grade::HiRes)
        );
        assert_eq!(album(vec![t(Some(16)), t(None)]).grade(), None);
    }

    #[test]
    fn hi_res_is_above_cd_quality() {
        let q = |bits, rate| {
            Track {
                bits,
                rate,
                ..Default::default()
            }
            .hi_res()
        };
        assert!(q(Some(24), 44_100));
        assert!(q(Some(16), 96_000));
        assert!(!q(Some(16), 44_100));
        assert!(!q(None, 96_000));
    }

    #[test]
    fn scan_reads_tags_and_reuses_unchanged_files() {
        let dir = temp("scan");
        std::fs::create_dir_all(&dir).unwrap();
        let flac = dir.join("a.flac");
        if !ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "sine=duration=1:sample_rate=96000",
            "-ac",
            "2",
            "-sample_fmt",
            "s32",
            "-metadata",
            "title=Título",
            "-metadata",
            "artist=Alguém",
            "-metadata",
            "album=Disco",
            "-metadata",
            "track=3",
            "-metadata",
            "date=2021-05-01",
            flac.to_str().unwrap(),
        ]) {
            eprintln!("ffmpeg not found, skipping");
            return;
        }
        std::fs::write(dir.join("broken.flac"), b"nope").unwrap();
        let run = |known, now| {
            let (tx, rx) = std::sync::mpsc::channel();
            scan(std::slice::from_ref(&dir), known, now, &tx);
            match rx.try_iter().last() {
                Some(ScanEvent::Done { tracks, unreadable }) => (tracks, unreadable),
                _ => panic!("the scan did not finish"),
            }
        };
        let (tracks, unreadable) = run(vec![], 100);
        assert_eq!(tracks.len(), 1);
        let reason = "O arquivo está danificado ou não é de música".to_string();
        assert_eq!(unreadable, [(dir.join("broken.flac"), reason)]);
        let t = &tracks[0];
        assert_eq!((t.title.as_str(), t.artist.as_str()), ("Título", "Alguém"));
        assert_eq!(
            (t.number, t.year, t.bits, t.rate),
            (3, Some(2021), Some(24), 96_000)
        );
        assert_eq!(t.added, 100);

        // A second scan keeps the date, and shows the cached entry was used.
        let mut cached = t.clone();
        cached.title = "do cache".into();
        let (again, _) = run(vec![Arc::new(cached)], 200);
        assert_eq!((again[0].title.as_str(), again[0].added), ("do cache", 100));
    }

    /// A folder with the files `a.wav` to `d.wav`, two of them in a folder inside, and their scan.
    fn four_files(name: &str) -> (PathBuf, Vec<Arc<Track>>) {
        let dir = temp(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("x")).unwrap();
        for (i, file) in ["a", "b", "x/c", "x/d"].iter().enumerate() {
            let path = dir.join(format!("{file}.wav"));
            write_wav(&path, &noise(2000 + 200 * i, 16), 44_100, 2, 16);
        }
        let (tracks, unreadable) = run(WalkDir::new, &dir, &[]);
        assert_eq!((tracks.len(), unreadable.len()), (4, 0));
        (dir, tracks.into_iter().map(Arc::new).collect())
    }

    fn run<I>(
        walk: impl Fn(PathBuf) -> I,
        dir: &Path,
        known: &[Arc<Track>],
    ) -> (Vec<Track>, Vec<(PathBuf, String)>)
    where
        I: IntoIterator<Item = walkdir::Result<DirEntry>>,
        I::IntoIter: 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let walk = |folder: &Path| Box::new(walk(folder.to_path_buf()).into_iter()) as Walk;
        scan_with(walk, &[dir.to_path_buf()], known.to_vec(), 7, &tx);
        match rx.try_iter().last() {
            Some(ScanEvent::Done { tracks, unreadable }) => (tracks, unreadable),
            _ => panic!("the scan did not finish"),
        }
    }

    fn names(tracks: &[Track]) -> Vec<&str> {
        let mut names: Vec<&str> = tracks.iter().map(|t| &*t.title).collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn a_drive_lost_in_the_middle_of_a_scan_keeps_its_tracks() {
        let (dir, known) = four_files("lost");
        let away = temp("lost-away");
        let _ = std::fs::remove_dir_all(&away);
        // The listing ends after two entries, without any error, and then the folder is gone.
        let walk = |folder: PathBuf| {
            let mut first: Vec<_> = WalkDir::new(&folder).into_iter().take(2).collect();
            std::fs::rename(&folder, &away).unwrap();
            first.truncate(2);
            first
        };
        let (tracks, unreadable) = run(walk, &dir, &known);
        assert_eq!(names(&tracks), ["a", "b", "c", "d"]);
        assert!(unreadable.is_empty());
    }

    #[test]
    fn a_folder_that_cannot_be_listed_loses_only_what_was_deleted() {
        let (dir, known) = four_files("denied");
        std::fs::remove_file(dir.join("x/c.wav")).unwrap();
        std::fs::rename(dir.join("a.wav"), dir.join("A.wav")).unwrap();
        // An error in place of the folder `x`, as when Windows refuses to open it.
        let walk = |folder: PathBuf| {
            let inside = folder.join("x");
            let error = WalkDir::new(folder.join("nothing here")).into_iter();
            (WalkDir::new(folder).into_iter())
                .filter(move |e| !e.as_ref().is_ok_and(|e| e.path().starts_with(&inside)))
                .chain(error)
        };
        let (tracks, _) = run(walk, &dir, &known);
        assert_eq!(names(&tracks), ["A", "b", "d"]);

        // When everything could be listed, what is missing was deleted.
        std::fs::remove_dir_all(dir.join("x")).unwrap();
        let (tracks, _) = run(WalkDir::new, &dir, &known);
        assert_eq!(names(&tracks), ["A", "b"]);
    }

    #[test]
    fn a_file_in_use_stays_and_is_read_again_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, known) = four_files("in-use");
        let path = dir.join("a.wav");
        write_wav(&path, &noise(9000, 16), 48_000, 2, 16);
        let alone = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let (tracks, unreadable) = run(WalkDir::new, &dir, &known);
        assert_eq!(tracks.len(), 4);
        assert!(tracks.contains(&known[0]), "it has its old date and size");
        let reason = "O arquivo está sendo usado por outro programa".to_string();
        assert_eq!(unreadable, [(path, reason)]);
        drop(alone);
        let known: Vec<_> = tracks.into_iter().map(Arc::new).collect();
        let (tracks, unreadable) = run(WalkDir::new, &dir, &known);
        assert!(tracks.iter().any(|t| t.title == "a" && t.rate == 48_000));
        assert!(unreadable.is_empty());
    }

    #[test]
    fn a_crash_in_one_file_is_only_an_unreadable_file() {
        let odd: Result<Track, Unread> = guarded(|| panic!("strange tags"));
        assert_eq!(odd, Err(DAMAGED));
    }

    /// The sound of a track from a place on.
    pub fn sound_of(id: &TrackId, from: f64) -> Vec<i32> {
        use crate::source::{LocalFiles, MusicSource};
        let media = LocalFiles.open(id).unwrap();
        let mut source = crate::decode::Source::open(media, from).unwrap();
        let (mut all, mut block) = (Vec::new(), Vec::new());
        while source.next(&mut block).unwrap().is_some() {
            all.extend_from_slice(&block);
        }
        all
    }

    #[test]
    fn an_album_in_one_file_becomes_its_tracks() {
        let dir = temp("one file");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wav = temp("one-file.wav");
        let music = noise(44_100 * 2 * 7 / 2, 16);
        write_wav(&wav, &music, 44_100, 2, 16);
        let flac = dir.join("Noite.flac");
        if !ffmpeg(&["-i", wav.to_str().unwrap(), flac.to_str().unwrap()]) {
            return;
        }
        std::fs::write(dir.join("Noite.cue"), crate::cue::tests::SHEET).unwrap();
        let plain = vec![0x69; 4704 * 2 * 8];
        let disc = crate::sacd::tests::disc("library", &plain, 3, false);
        std::fs::rename(&disc, dir.join("Azul.iso")).unwrap();
        std::fs::write(dir.join("linux.iso"), [0; 64]).unwrap();

        let (tracks, unreadable) = run(WalkDir::new, &dir, &[]);
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert_eq!(names(&tracks), ["Canção", "Dois", "Faixa 03", "Um", "Um"]);
        let mut cut: Vec<&Track> = tracks.iter().filter(|t| t.album == "Noite").collect();
        cut.sort_by_key(|t| t.number);
        // One after the other they are the file, sample by sample.
        let all: Vec<i32> = cut.iter().flat_map(|t| sound_of(&t.id, 0.0)).collect();
        assert!(all == music);
        let late = sound_of(&cut[1].id, 0.5);
        let at = (85 * 588 + 22_050) * 2;
        assert!(late == music[at..150 * 588 * 2]);
        assert!(sound_of(&cut[1].id, 30.0).is_empty());

        // Nothing changed: the same again. Without the sheet it is one track.
        let known: Vec<_> = tracks.iter().cloned().map(Arc::new).collect();
        assert_eq!(run(WalkDir::new, &dir, &known).0, tracks);
        let lib = Library::new(tracks);
        assert_eq!(lib.albums.len(), 2);
        std::fs::remove_file(dir.join("Noite.cue")).unwrap();
        let (tracks, _) = run(WalkDir::new, &dir, &known);
        let whole = tracks.iter().find(|t| t.codec == "FLAC").unwrap();
        assert_eq!(whole.id, TrackId::local(&flac));
        assert_eq!(tracks.len(), 3);
    }

    /// A sound file titled "Com capa", with a cover larger than lofty takes by default. Returns the
    /// cover.
    pub fn with_huge_cover(path: &Path) -> Vec<u8> {
        use lofty::config::WriteOptions;
        use lofty::picture::{MimeType, Picture, PictureType};
        use lofty::tag::{Tag, TagType};
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_wav(path, &noise(2000, 16), 44_100, 2, 16);
        let image = vec![7; 20 * 1024 * 1024];
        let picture = Picture::unchecked(image.clone())
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Jpeg)
            .build();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Com capa".into());
        tag.push_picture(picture);
        let path = path.to_path_buf();
        // On a thread of its own, so the thread of the test keeps the usual limit.
        std::thread::spawn(move || {
            allow_large_covers();
            tag.save_to_path(&path, WriteOptions::default()).unwrap();
        })
        .join()
        .unwrap();
        image
    }

    #[test]
    fn a_file_with_a_huge_cover_is_read() {
        use crate::source::{LocalFiles, MusicSource};
        let dir = temp("huge-cover");
        let path = dir.join("a.wav");
        let image = with_huge_cover(&path);
        let (tracks, unreadable) = run(WalkDir::new, &dir, &[]);
        assert_eq!(names(&tracks), ["Com capa"]);
        assert!(unreadable.is_empty());
        // As the server for phones asks, from a thread that never read tags before.
        let cover = std::thread::spawn(move || LocalFiles.cover(&TrackId::local(&path)));
        assert!(cover.join().unwrap() == Some(image));
    }

    #[test]
    fn a_moved_file_is_known_by_what_it_is() {
        let at = |path: &str, title: &str, size| Track {
            id: TrackId::new(path),
            title: title.into(),
            seconds: 200.5,
            size,
            ..Default::default()
        };
        let id = TrackId::new;
        let old: Vec<Arc<Track>> = [
            at("C:/a", "Maré", 9),
            at("C:/b", "Sol", 8),
            at("C:/c", "Lua", 7),
        ]
        .map(Arc::new)
        .into();
        // Moved, deleted and left in place.
        let new = [
            at("D:/a", "Maré", 9),
            at("C:/c", "Lua", 7),
            at("D:/z", "Sol", 5),
        ];
        assert_eq!(
            relink(&old, &new),
            HashMap::from([(id("C:/a"), id("D:/a"))])
        );
        // Ambiguous: two new files could be the old one, or two old ones the new file.
        let new = [at("D:/a", "Maré", 9), at("E:/a", "Maré", 9)];
        assert!(relink(&old, &new).is_empty());
        let twice = [at("C:/a", "Maré", 9), at("C:/a (1)", "Maré", 9)].map(Arc::new);
        assert!(relink(&twice, &[at("D:/a", "Maré", 9)]).is_empty());
        // Copied: the first one is still there, so nothing has to follow.
        let new = [
            at("C:/a", "Maré", 9),
            at("D:/a", "Maré", 9),
            at("C:/b", "Sol", 8),
            at("C:/c", "Lua", 7),
        ];
        assert!(relink(&old, &new).is_empty());
        // And when the first one is deleted later, the copy takes its place.
        let both = new.clone().map(Arc::new);
        assert_eq!(
            relink(&both, &new[1..]),
            HashMap::from([(id("C:/a"), id("D:/a"))])
        );
    }

    #[test]
    fn an_unplugged_drive_keeps_its_tracks() {
        let (tx, rx) = std::sync::mpsc::channel();
        let t = Arc::new(track("A", "B", 1, "C"));
        scan(
            &["C:/m/A/B-missing".into(), "C:/m/A/B".into()],
            vec![t],
            0,
            &tx,
        );
        match rx.try_iter().last() {
            Some(ScanEvent::Done { tracks, .. }) => assert_eq!(tracks.len(), 1),
            _ => panic!("the scan did not finish"),
        }
    }
}
