//! Saves the phone's settings, libraries, queue and measures as JSON in the app's own folder, in
//! the formats of the Windows app where the two have the same things.

use crate::client::Pc;
use crate::eq::Equalizer;
pub use crate::files::{DYNAMICS_FILE, LOUDNESS_FILE, SOUNDS_FILE, load_at, replace};
use crate::library::Track;
use crate::loudness::Leveling;
use crate::queue::SavedQueue;
use crate::source::TrackId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SETTINGS: &str = "settings.json";
const LIBRARY: &str = "library.json";
/// The PC's library as it was last read, so that its tracks in the queue come back without it.
const PC_LIBRARY: &str = "pc-library.json";
pub const QUEUE: &str = "queue.json";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub equalizer: Equalizer,
    /// Evens out the loudness of tracks.
    pub leveling: Leveling,
    /// The id of one in `theme.rs`.
    pub theme: String,
    pub favorites: Vec<TrackId>,
    /// The PC the phone paired with.
    pub pc: Option<Pc>,
    /// What a newer version of the app saved, kept for when it is used again.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

pub struct Store {
    dir: PathBuf,
    /// Files that exist but could not be read. They are never written over.
    protected: Vec<&'static str>,
}

/// Writes `value` whole, in one step.
pub fn save<T: Serialize>(dir: &Path, name: &str, value: &T) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    replace(&dir.join(name), &serde_json::to_vec(value)?)?;
    Ok(())
}

impl Store {
    pub fn open(dir: PathBuf) -> Store {
        // A folder that cannot be made shows up when the first save fails.
        let _ = std::fs::create_dir_all(&dir);
        Store {
            dir,
            protected: Vec::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// True when the file could not be read and is being left alone.
    pub fn protects(&self, name: &str) -> bool {
        self.protected.contains(&name)
    }

    fn load<T: DeserializeOwned + Default>(&mut self, name: &'static str) -> T {
        let (value, keep) = load_at(&self.dir, name);
        if keep {
            self.protected.push(name);
        }
        value
    }

    fn save<T: Serialize>(&self, name: &'static str, value: &T) -> anyhow::Result<()> {
        if self.protects(name) {
            anyhow::bail!("{name} não pôde ser lido e foi mantido como estava");
        }
        save(&self.dir, name, value)
    }

    pub fn settings(&mut self) -> Settings {
        self.load(SETTINGS)
    }

    pub fn save_settings(&self, settings: &Settings) -> anyhow::Result<()> {
        self.save(SETTINGS, settings)
    }

    pub fn tracks(&mut self) -> Vec<Track> {
        self.load(LIBRARY)
    }

    pub fn save_tracks(&self, tracks: &[Arc<Track>]) -> anyhow::Result<()> {
        let plain: Vec<&Track> = tracks.iter().map(|t| &**t).collect();
        self.save(LIBRARY, &plain)
    }

    pub fn pc_tracks(&mut self) -> Vec<Track> {
        self.load(PC_LIBRARY)
    }

    pub fn save_pc_tracks(&self, tracks: &[Arc<Track>]) -> anyhow::Result<()> {
        let plain: Vec<&Track> = tracks.iter().map(|t| &**t).collect();
        self.save(PC_LIBRARY, &plain)
    }

    pub fn queue(&mut self) -> SavedQueue {
        self.load(QUEUE)
    }

    pub fn save_loudness(&self, saved: &crate::loudness::Saved) -> anyhow::Result<()> {
        self.save(LOUDNESS_FILE, saved)
    }
}
