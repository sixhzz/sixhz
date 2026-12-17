//! Where music comes from. The player and the interface only know track ids; a [`MusicSource`]
//! turns an id into audio and a cover. Local files are the only source of audio for now.

use anyhow::{Context, Result, anyhow};
use lofty::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use symphonia::core::io::MediaSource;

/// Names a track for good: playlists, favourites and history are saved with it. A local track is
/// its full path; another source uses a prefix of its own, such as `service:123`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TrackId(String);

impl TrackId {
    pub fn new(id: impl Into<String>) -> TrackId {
        TrackId(id.into())
    }

    pub fn local(path: &Path) -> TrackId {
        TrackId(path.to_string_lossy().into_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A track that is only a part of a file, such as an album kept whole.
    pub fn part_of(path: &Path, part: Part) -> TrackId {
        TrackId(format!("{}|{part}", path.to_string_lossy()))
    }

    /// The name without the part, and the part.
    fn cut(&self) -> (&str, Option<Part>) {
        let cut = self.0.rsplit_once('|');
        match cut.and_then(|(name, part)| Some((name, part.parse().ok()?))) {
            Some((name, part)) => (name, Some(part)),
            None => (&self.0, None),
        }
    }

    /// The file of a local track that is all of it. What changes, moves or deletes files goes by
    /// this one, so that it never touches a file with other tracks inside.
    pub fn path(&self) -> Option<&Path> {
        self.file().filter(|_| self.part().is_none())
    }

    /// The file that a local track is in, with others or alone.
    pub fn file(&self) -> Option<&Path> {
        let path = Path::new(self.cut().0);
        path.is_absolute().then_some(path)
    }

    pub fn part(&self) -> Option<Part> {
        self.cut().1
    }

    /// Of a streaming service: see `streaming.rs`.
    pub fn is_streamed(&self) -> bool {
        self.0.starts_with(crate::qobuz::TRACK) || self.0.starts_with(crate::tidal::TRACK)
    }

    /// On a music server of the listener: see `servers.rs`.
    pub fn is_server(&self) -> bool {
        self.0.starts_with(SERVER)
    }
}

/// Ids of tracks of servers start with this, then the server and the name it gives the track.
pub const SERVER: &str = "server:";

/// Where a track is in a file with a whole album, in frames of a CD: 75 a second.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Part {
    pub number: u32,
    pub start: u32,
    /// `None` for the end of the file.
    pub end: Option<u32>,
}

impl std::fmt::Display for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}-", self.number, self.start)?;
        self.end.map_or(Ok(()), |end| write!(f, "{end}"))
    }
}

impl std::str::FromStr for Part {
    type Err = ();

    fn from_str(text: &str) -> Result<Part, ()> {
        let number = |t: &str| t.parse::<u32>().map_err(drop);
        let (name, span) = text.split_once(':').ok_or(())?;
        let (start, end) = span.split_once('-').ok_or(())?;
        Ok(Part {
            number: number(name)?,
            start: number(start)?,
            end: match end {
                "" => None,
                end => Some(number(end)?),
            },
        })
    }
}

/// Encoded audio, ready for the decoder.
pub struct Media {
    pub stream: Box<dyn MediaSource>,
    /// A hint such as `flac`.
    pub extension: Option<String>,
    /// The track is only this part of the stream.
    pub part: Option<Part>,
}

/// Called from worker threads, so an implementation may block on a disk or a network.
pub trait MusicSource: Send + Sync {
    fn owns(&self, id: &TrackId) -> bool;
    fn open(&self, id: &TrackId) -> Result<Media>;
    /// The bytes of an image file.
    fn cover(&self, id: &TrackId) -> Option<Vec<u8>>;
}

#[derive(Clone)]
pub struct Sources(Arc<Vec<Box<dyn MusicSource>>>);

impl Sources {
    pub fn new(list: Vec<Box<dyn MusicSource>>) -> Sources {
        Sources(Arc::new(list))
    }

    fn of(&self, id: &TrackId) -> Option<&dyn MusicSource> {
        self.0.iter().find(|s| s.owns(id)).map(|s| &**s)
    }

    pub fn open(&self, id: &TrackId) -> Result<Media> {
        self.of(id)
            .ok_or_else(|| anyhow!("a origem desta faixa não está disponível"))?
            .open(id)
    }

    pub fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        self.of(id)?.cover(id)
    }
}

pub struct LocalFiles;

impl MusicSource for LocalFiles {
    fn owns(&self, id: &TrackId) -> bool {
        id.file().is_some()
    }

    fn open(&self, id: &TrackId) -> Result<Media> {
        let path = id.file().ok_or_else(|| anyhow!("caminho inválido"))?;
        let file = File::open(path).context("não foi possível abrir o arquivo")?;
        Ok(Media {
            stream: Box::new(file),
            extension: path.extension().map(|e| e.to_string_lossy().into_owned()),
            part: id.part(),
        })
    }

    fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        let track = id.file()?;
        embedded(track).or_else(|| beside(track))
    }
}

fn embedded(track: &Path) -> Option<Vec<u8>> {
    // Covers are read on the threads of the window and of the server for phones.
    crate::library::allow_large_covers();
    let file = crate::dsd::tags(track, Default::default()).ok()?;
    file.tags()
        .iter()
        .flat_map(|t| t.pictures())
        .next()
        .map(|p| p.data().to_vec())
}

/// Looks for the usual image names in the album folder.
fn beside(track: &Path) -> Option<Vec<u8>> {
    let dir = track.parent()?;
    ["cover", "folder", "front", "album", "capa"]
        .iter()
        .flat_map(|name| {
            ["jpg", "jpeg", "png", "webp"].map(|ext| dir.join(format!("{name}.{ext}")))
        })
        .find_map(|p| std::fs::read(p).ok())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A source that is not a disk, to prove the player does not care.
    pub struct Memory(pub Vec<u8>);

    impl MusicSource for Memory {
        fn owns(&self, id: &TrackId) -> bool {
            id.as_str().starts_with("memory:")
        }

        fn open(&self, _: &TrackId) -> Result<Media> {
            Ok(Media {
                stream: Box::new(std::io::Cursor::new(self.0.clone())),
                extension: None,
                part: None,
            })
        }

        fn cover(&self, _: &TrackId) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn ids_go_to_the_right_source() {
        let sources = Sources::new(vec![Box::new(LocalFiles), Box::new(Memory(vec![1]))]);
        assert!(sources.open(&TrackId::new("memory:1")).is_ok());
        assert!(sources.open(&TrackId::new("other:1")).is_err());
        let file = TrackId::local(Path::new("C:/m/a.flac"));
        assert!(LocalFiles.owns(&file));
        assert!(!LocalFiles.owns(&TrackId::new("memory:1")));
    }
}
