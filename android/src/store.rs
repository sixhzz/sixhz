//! Saves the phone's settings, libraries, queue and measures as JSON in the app's own folder, in
//! the formats of the Windows app where the two have the same things.

use crate::client::Pc;
use crate::eq::Equalizer;
pub use crate::files::{DYNAMICS_FILE, LOUDNESS_FILE, SOUNDS_FILE, load_at, replace};
use crate::library::Track;
use crate::loudness::Leveling;
use crate::onward::AtEnd;
use crate::outs::{Chosen, Rate};
use crate::queue::SavedQueue;
use crate::tuning::Preset;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SETTINGS: &str = "settings.json";
const LIBRARY: &str = "library.json";
/// The PC's library as it was last read, so that its tracks in the queue come back without it.
const PC_LIBRARY: &str = "pc-library.json";
const QUEUE: &str = "queue.json";
const PLACE: &str = "queue-place.json";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The basic mode: only the simplest functions are shown and run. What the others are set to
    /// stays here for the advanced mode.
    pub basic: bool,
    /// The most the volume may be on each output.
    pub limits: crate::limits::Limits,
    pub equalizer: Equalizer,
    /// Each output keeps an equalizer of its own, by [`Chosen::key`].
    pub own_equalizers: bool,
    pub equalizers: BTreeMap<String, Equalizer>,
    /// The filter for other rates, the dither and the loudness.
    pub shaping: crate::shape::Shaping,
    /// The speed and the reverb.
    pub effect: crate::effect::Effect,
    /// The impulse that corrects the room or the headphones.
    pub room: crate::room::Choice,
    /// The equalizers the listener gave a name.
    pub presets: Vec<Preset>,
    /// Evens out the loudness of tracks.
    pub leveling: Leveling,
    /// What happens when the queue ends.
    pub at_end: AtEnd,
    /// For how many seconds a track comes in over the end of the one before, 0 for none.
    pub crossfade: u8,
    /// Where the sound goes, and the rate it is handed over at.
    pub output: Chosen,
    pub rate: Rate,
    /// How DSD goes to a DAC driven directly, and whether it stays as quiet as it was recorded
    /// when it becomes PCM.
    pub dsd: crate::dsd::Way,
    pub dsd_quiet: bool,
    /// The equalizer and its presets are kept the same on the PC too.
    pub sync_sound: bool,
    /// The words of songs may be asked of lrclib.net.
    pub online_lyrics: bool,
    /// The internet may be asked about the artist or the album that is open.
    pub online_about: bool,
    /// How files were converted the last time.
    pub convert: crate::convert::Choice,
    /// The id of one in `theme.rs`.
    pub theme: String,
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

/// Where in the queue the music is. Written every few seconds while it plays, apart from the queue
/// itself, which may name thousands of tracks and is written only when it changes.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Place {
    /// Of the queue it belongs to.
    seal: u64,
    current: Option<usize>,
    position: f64,
}

/// FNV-1a over the tracks and their order, the same in every version of the app.
fn seal(queue: &SavedQueue) -> u64 {
    let bytes = (queue.tracks.iter()).flat_map(|(id, ord)| {
        let end = [0xff].into_iter().chain(ord.to_le_bytes());
        id.as_str().bytes().chain(end)
    });
    bytes.fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Saves `new`, writing only what is not the same in `old`, which is already there.
pub fn save_queue(dir: &Path, new: &SavedQueue, old: &SavedQueue) -> anyhow::Result<()> {
    let same = new.tracks == old.tracks
        && new.auto == old.auto
        && (new.shuffle, new.repeat) == (old.shuffle, old.repeat);
    if !same {
        save(dir, QUEUE, new)?;
    }
    let place = Place {
        seal: seal(new),
        current: new.current,
        position: new.position,
    };
    save(dir, PLACE, &place)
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
        let mut queue: SavedQueue = self.load(QUEUE);
        // An older version wrote no place: then the one in the queue counts.
        let (place, _): (Place, bool) = load_at(&self.dir, PLACE);
        if place.seal == seal(&queue) {
            (queue.current, queue.position) = (place.current, place.position);
        }
        queue
    }

    pub fn save_loudness(&self, saved: &crate::loudness::Saved) -> anyhow::Result<()> {
        self.save(LOUDNESS_FILE, saved)
    }
}
