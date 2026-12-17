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

    /// The file behind a local track.
    pub fn path(&self) -> Option<&Path> {
        let path = Path::new(&self.0);
        path.is_absolute().then_some(path)
    }
}

/// Encoded audio, ready for the decoder.
pub struct Media {
    pub stream: Box<dyn MediaSource>,
    /// A hint such as `flac`.
    pub extension: Option<String>,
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
        id.path().is_some()
    }

    fn open(&self, id: &TrackId) -> Result<Media> {
        let path = id.path().ok_or_else(|| anyhow!("caminho inválido"))?;
        let file = File::open(path).context("não foi possível abrir o arquivo")?;
        Ok(Media {
            stream: Box::new(file),
            extension: path.extension().map(|e| e.to_string_lossy().into_owned()),
        })
    }

    fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        let track = id.path()?;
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
