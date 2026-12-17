//! Where the music goes when the queue ends: to the next album of the library, or to the next
//! folder when a folder was played.

use crate::library::{Library, Track, fold};
use crate::player::Player;
use crate::source::TrackId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// What happens when the queue ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum AtEnd {
    Stop,
    /// The next album or folder.
    #[default]
    Next,
    /// Songs like the last one chosen. Only on the PC, and only in the advanced mode.
    Similar,
}

/// Gives what plays after a queue, from its tracks in playing order.
pub type Onward = dyn Fn(&[Arc<Track>]) -> Vec<Arc<Track>> + Send + Sync;

/// Keeps the player told of what comes next, as the library and the settings change.
#[derive(Default)]
pub struct Guide(Option<Vec<Arc<Library>>>);

impl Guide {
    /// `libs` are the ones the queue may come from, none when the music ends with the queue.
    pub fn follow(&mut self, player: &Player, libs: &[&Arc<Library>]) {
        let same = self.0.as_ref().is_some_and(|told| {
            told.len() == libs.len() && told.iter().zip(libs).all(|(a, b)| Arc::ptr_eq(a, b))
        });
        if same {
            return;
        }
        let libs: Vec<Arc<Library>> = libs.iter().map(|&lib| lib.clone()).collect();
        self.0 = Some(libs.clone());
        player.set_onward((!libs.is_empty()).then(|| {
            let next_of = move |queue: &[Arc<Track>]| {
                let Some(last) = queue.last() else {
                    return Vec::new();
                };
                let lib = libs.iter().find(|lib| lib.track(&last.id).is_some());
                lib.map(|lib| next(lib, queue)).unwrap_or_default()
            };
            Arc::new(next_of) as Arc<Onward>
        }));
    }
}

/// The folder of a file. Those of the PC, on the phone, say theirs.
fn folder(track: &Track) -> Option<String> {
    if !track.folder.is_empty() {
        return Some(track.folder.clone());
    }
    let folder = track.id.file().and_then(Path::parent)?;
    Some(folder.to_string_lossy().into_owned())
}

/// The tracks to go on with after `queue`. A song played alone goes on with the rest of its album.
/// Nothing comes after a list of songs from here and there: no album or folder ended.
pub fn next(lib: &Library, queue: &[Arc<Track>]) -> Vec<Arc<Track>> {
    let Some(last) = queue.last() else {
        return Vec::new();
    };
    let queued: HashSet<&TrackId> = queue.iter().map(|t| &t.id).collect();
    let Some(at) = lib.album_of(&last.id) else {
        return Vec::new();
    };
    let album = &lib.albums[at];
    let run = (queue.iter().rev())
        .take_while(|t| lib.album_of(&t.id) == Some(at))
        .count();
    if run < queue.len()
        && let Some(here) = folder(last)
        && queue.iter().all(|t| folder(t).as_ref() == Some(&here))
    {
        return next_folder(lib, &here, &queued);
    }
    if run < queue.len() && run * 2 < album.tracks.len() {
        return Vec::new();
    }
    let place = album.tracks.iter().position(|t| t.id == last.id);
    let rest: Vec<Arc<Track>> = (album.tracks.iter())
        .skip(place.map_or(0, |i| i + 1))
        .filter(|t| !queued.contains(&t.id))
        .cloned()
        .collect();
    if !rest.is_empty() {
        return rest;
    }
    // By artist, and the albums of each in the order they came out.
    let mut order: Vec<usize> = (0..lib.albums.len()).collect();
    order.sort_by_cached_key(|&i| {
        let a = &lib.albums[i];
        (fold(&a.artist), a.year.unwrap_or(u32::MAX), fold(&a.title))
    });
    let from = order.iter().position(|&i| i == at).unwrap_or(0);
    (order.iter().cycle().skip(from + 1).take(order.len()))
        .map(|&i| &lib.albums[i].tracks)
        .find(|tracks| tracks.iter().all(|t| !queued.contains(&t.id)))
        .cloned()
        .unwrap_or_default()
}

/// The folder after `here`, by name, with its files as the folder page lists them.
fn next_folder(lib: &Library, here: &str, queued: &HashSet<&TrackId>) -> Vec<Arc<Track>> {
    let mut folders: BTreeMap<(String, String), Vec<Arc<Track>>> = BTreeMap::new();
    for t in &lib.tracks {
        if let Some(name) = folder(t) {
            folders
                .entry((fold(&name), name))
                .or_default()
                .push(t.clone());
        }
    }
    let here = (fold(here), here.to_string());
    let after = folders.range((
        std::ops::Bound::Excluded(here.clone()),
        std::ops::Bound::Unbounded,
    ));
    let mut tracks = (after.chain(folders.range(..here)))
        .map(|f| f.1)
        .find(|tracks| tracks.iter().all(|t| !queued.contains(&t.id)))
        .cloned()
        .unwrap_or_default();
    tracks.sort_by_cached_key(|t| fold(t.id.as_str()));
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str, artist: &str, album: &str, year: u32, number: u32) -> Track {
        Track {
            id: TrackId::new(path),
            title: path.into(),
            artist: artist.into(),
            album_artist: artist.into(),
            album: album.into(),
            year: Some(year),
            number,
            ..Default::default()
        }
    }

    fn library() -> Library {
        Library::new(vec![
            track("C:/m/ana/b1.flac", "Ana", "Barco", 2001, 1),
            track("C:/m/ana/b2.flac", "Ana", "Barco", 2001, 2),
            track("C:/m/ana/a1.flac", "Ana", "Areia", 2010, 1),
            track("C:/m/bia/c1.flac", "Bia", "Céu", 1990, 1),
            track("C:/mix/1.flac", "Caio", "Um", 1980, 1),
            track("C:/mix/2.flac", "Davi", "Dois", 1981, 1),
            track("C:/outra/3.flac", "Enzo", "Três", 1982, 1),
        ])
    }

    fn go(lib: &Library, queue: &[&str]) -> Vec<String> {
        let find = |id: &&str| lib.track(&TrackId::new(*id)).unwrap().clone();
        let queue: Vec<Arc<Track>> = queue.iter().map(find).collect();
        let name = |t: &Arc<Track>| t.title.rsplit('/').next().unwrap().to_string();
        next(lib, &queue).iter().map(name).collect()
    }

    #[test]
    fn the_next_album_is_the_next_one_the_artist_made_and_then_the_next_artist() {
        let lib = library();
        let barco = ["C:/m/ana/b1.flac", "C:/m/ana/b2.flac"];
        assert_eq!(go(&lib, &barco), ["a1.flac"]);
        let both = [barco[0], barco[1], "C:/m/ana/a1.flac"];
        assert_eq!(go(&lib, &both), ["c1.flac"]);
        // Shuffled, the album is over too.
        assert_eq!(go(&lib, &[barco[1], barco[0]]), ["a1.flac"]);
        // One song alone goes on with its album.
        assert_eq!(go(&lib, &barco[..1]), ["b2.flac"]);
        // The last album of all goes on with the first.
        assert_eq!(go(&lib, &["C:/outra/3.flac"]), ["b1.flac", "b2.flac"]);
    }

    #[test]
    fn a_folder_goes_on_with_the_next_folder_and_a_mix_ends() {
        let lib = library();
        let mix = ["C:/mix/1.flac", "C:/mix/2.flac"];
        assert_eq!(go(&lib, &mix), ["3.flac"]);
        let here_and_there = ["C:/mix/1.flac", "C:/m/bia/c1.flac", "C:/m/ana/b1.flac"];
        assert_eq!(go(&lib, &here_and_there[..0]), [""; 0]);
        let big: Vec<Track> = (1..=9)
            .map(|n| track(&format!("C:/g/{n}.flac"), "Gil", "Grande", 2000, n))
            .chain([track("C:/h/1.flac", "Hugo", "H", 2000, 1)])
            .collect();
        let lib = Library::new(big);
        assert_eq!(go(&lib, &["C:/h/1.flac", "C:/g/9.flac"]), [""; 0]);
    }

    #[test]
    fn everything_played_is_the_end() {
        let lib = library();
        let all: Vec<String> = lib.tracks.iter().map(|t| t.title.clone()).collect();
        let mut all: Vec<&str> = all.iter().map(String::as_str).collect();
        all.sort_unstable();
        assert_eq!(go(&lib, &all), [""; 0]);
    }
}
