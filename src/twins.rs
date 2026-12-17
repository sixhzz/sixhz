//! The same song in more than one file: other formats, other folders. Finds them and keeps what the
//! listener marks; nothing leaves its place here. The PC and the phone are built from this file.

use crate::library::{Grade, Track, fold};
use crate::source::TrackId;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// Two files of one recording differ by less than this, in seconds, also after a lossy encoder.
const CLOSE: f64 = 2.0;

/// The files of one song, the best first.
pub struct Group {
    pub files: Vec<Arc<Track>>,
    /// Whether each one stays. At least one always does.
    pub keep: Vec<bool>,
    /// All on the same album, so that only one is needed. On different ones the repeat may be
    /// wanted, as in a collection: nothing is marked to go there.
    pub same_album: bool,
}

impl Group {
    /// Marks a file to stay or to go. The last one that stays cannot go.
    pub fn toggle(&mut self, i: usize) {
        let stay = self.keep.iter().filter(|k| **k).count();
        if !self.keep[i] {
            self.keep[i] = true;
        } else if stay > 1 {
            self.keep[i] = false;
        }
    }

    fn going(&self) -> impl Iterator<Item = &Arc<Track>> {
        let marked = self.files.iter().zip(&self.keep);
        marked.filter(|(_, keep)| !**keep).map(|(t, _)| t)
    }
}

/// What leaves when the listener says so.
#[derive(Default)]
pub struct Going {
    pub files: Vec<PathBuf>,
    pub bytes: u64,
    /// The file that takes the place of each one, in the playlists and the rest.
    pub instead: HashMap<TrackId, TrackId>,
}

/// What is marked to go in `groups`, without the file `playing` now.
pub fn going(groups: &[Group], playing: Option<&TrackId>) -> Going {
    let mut going = Going::default();
    for group in groups {
        let stays = group.files.iter().zip(&group.keep).find(|(_, keep)| **keep);
        let Some((stays, _)) = stays else {
            continue;
        };
        for t in group.going().filter(|t| Some(&t.id) != playing) {
            if let Some(path) = t.id.path() {
                going.files.push(path.to_path_buf());
                going.bytes += t.size;
                going.instead.insert(t.id.clone(), stays.id.clone());
            }
        }
    }
    going
}

/// The better file first: hi-res, then lossless, then lossy, and in each by the numbers.
fn worth(t: &Track) -> (u8, u32, u32, u32, u64) {
    let grade = match t.grade() {
        Grade::HiRes => 2,
        Grade::Lossless => 1,
        Grade::Lossy => 0,
    };
    (grade, t.bits.unwrap_or(0), t.rate, t.kbps, t.size)
}

fn names(t: &Track) -> HashSet<String> {
    [&t.artist, &t.album_artist]
        .iter()
        .flat_map(|line| line.split([',', ';', '/', '&']))
        .map(fold)
        .filter(|n| !n.is_empty())
        .collect()
}

fn same(a: &Track, b: &Track) -> bool {
    // "Intro" twice on one album is two songs.
    let two_places = fold(&a.album) == fold(&b.album)
        && a.number > 0
        && b.number > 0
        && (a.disc, a.number) != (b.disc, b.number);
    (a.seconds - b.seconds).abs() <= CLOSE && !two_places && !names(a).is_disjoint(&names(b))
}

/// The songs that are there more than once. `files` are all of them, also the copies that the
/// library does not list.
pub fn find(files: &[Arc<Track>]) -> Vec<Group> {
    let mut titles: HashMap<String, Vec<&Arc<Track>>> = HashMap::new();
    for t in files.iter().filter(|t| t.id.path().is_some()) {
        titles.entry(fold(&t.title)).or_default().push(t);
    }
    let mut groups = Vec::new();
    for mut tracks in titles.into_values().filter(|t| t.len() > 1) {
        tracks.sort_by_key(|t| (Reverse(worth(t)), t.id.clone()));
        while !tracks.is_empty() {
            let first = tracks[0].clone();
            let (alike, rest): (Vec<_>, Vec<_>) = tracks.into_iter().partition(|t| same(&first, t));
            tracks = rest;
            if alike.len() > 1 {
                let files: Vec<Arc<Track>> = alike.into_iter().cloned().collect();
                let same_album = (files.iter()).all(|t| fold(&t.album) == fold(&first.album));
                groups.push(Group {
                    keep: (0..files.len()).map(|i| i == 0 || !same_album).collect(),
                    files,
                    same_album,
                });
            }
        }
    }
    groups.sort_by_cached_key(|g| {
        let t = &g.files[0];
        (!g.same_album, fold(&t.album_artist), fold(&t.title))
    });
    groups
}

/// "1,2 GB", as the listener reads sizes.
pub fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    let text = if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    };
    text.replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, title: &str, album: &str, number: u32, seconds: f64) -> Track {
        Track {
            id: TrackId::new(format!("C:\\m\\{name}")),
            title: title.into(),
            artist: "Ana, Bia".into(),
            album_artist: "Ana".into(),
            album: album.into(),
            disc: 1,
            number,
            seconds,
            rate: 44_100,
            bits: name.ends_with("flac").then_some(16),
            kbps: 320,
            size: 5_000_000,
            ..Default::default()
        }
    }

    #[test]
    fn the_same_song_is_found_and_the_best_file_stays() {
        let files: Vec<Arc<Track>> = [
            file("a.mp3", "Sol", "Céu", 1, 200.0),
            file("a.flac", "Sol", "Céu", 1, 200.4),
            file("b/a.flac", "sol", "Coletânea", 7, 201.0),
            file("live.flac", "Sol", "Ao vivo", 1, 260.0),
            file("i1.flac", "Intro", "Céu", 2, 30.0),
            file("i2.flac", "Intro", "Céu", 9, 30.0),
            file("l.mp3", "Lua", "Céu", 3, 100.0),
            file("l.flac", "Lua", "Céu", 3, 100.0),
        ]
        .map(Arc::new)
        .into();
        let mut groups = find(&files);
        assert_eq!(groups.len(), 2);
        let names = |g: &Group| -> Vec<String> {
            let name = |t: &Arc<Track>| t.id.as_str().to_string();
            g.files.iter().map(name).collect()
        };
        assert_eq!(names(&groups[0]), ["C:\\m\\l.flac", "C:\\m\\l.mp3"]);
        assert_eq!(groups[0].keep, [true, false]);
        // One of them is on another album: the listener says what goes.
        assert_eq!(groups[1].files.len(), 3);
        assert_eq!(groups[1].keep, [true; 3]);

        let gone = going(&groups, None);
        assert_eq!(gone.files, [PathBuf::from("C:\\m\\l.mp3")]);
        assert_eq!(gone.bytes, 5_000_000);
        assert_eq!(gone.instead[&files[6].id], files[7].id);
        // What plays now stays.
        assert!(going(&groups, Some(&files[6].id)).files.is_empty());

        groups[0].toggle(0);
        assert_eq!(groups[0].keep, [true, false], "the last one stays");
        groups[0].toggle(1);
        groups[0].toggle(0);
        assert_eq!(going(&groups, None).instead[&files[7].id], files[6].id);
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!(size(1_250_000_000), "1,2 GB");
        assert_eq!(size(42_300_000), "42 MB");
        assert_eq!(size(4_250_000), "4,2 MB");
    }
}
