//! Saves settings, favourites, playlists and the library index as JSON in the user's data folder.

use crate::eq::{Equalizer, Preset};
use crate::files::aside;
pub use crate::files::{DYNAMICS_FILE, LOUDNESS_FILE, SOUNDS_FILE, load_at, replace};
use crate::library::Track;
use crate::listens::Listen;
use crate::onward::AtEnd;
use crate::output::Aim;
use crate::queue::SavedQueue;
use crate::sound;
use crate::source::TrackId;
use crate::window::Place;
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SETTINGS: &str = "settings.json";
/// One backup of the settings for each day they changed.
const BACKUPS: usize = 10;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folders: Vec<PathBuf>,
    /// The basic mode: only the simplest functions are shown and run. What the others are set to
    /// stays here for the advanced mode.
    pub basic: bool,
    pub device: Option<String>,
    /// The most the volume may be on each output, by its id, in percent.
    pub limits: BTreeMap<String, u8>,
    /// The volume of each ASIO driver that was used, by its id.
    pub asio_volumes: BTreeMap<String, f32>,
    pub exclusive: bool,
    /// The rate of exclusive mode in Hz, `None` for each file's own.
    pub out_rate: Option<u32>,
    /// The highest rate to double the one of the file up to, instead of that.
    pub upsampling: Option<u32>,
    /// How DSD goes to the DAC, and whether it is made as loud as other music in PCM.
    pub dsd: crate::dsd::Way,
    pub dsd_level: bool,
    pub volume: f32,
    pub equalizer: Equalizer,
    /// Each output keeps an equalizer of its own, by its id.
    pub own_equalizers: bool,
    pub equalizers: BTreeMap<String, Equalizer>,
    /// The filter for other rates, the dither, the loudness and the speakers.
    pub shaping: crate::shape::Shaping,
    /// The speed and the reverb.
    pub effect: crate::effect::Effect,
    /// The keys that work in any program.
    pub hotkeys: crate::hotkeys::Saved,
    /// Turns the music down while someone talks in the voice chat.
    pub game: crate::game::Saved,
    /// The impulse that corrects the room or the headphones.
    pub room: crate::room::Choice,
    /// The equalizers with a name, made here or on the phone.
    pub presets: Vec<Preset>,
    /// Evens out the loudness of tracks.
    pub leveling: crate::loudness::Leveling,
    /// What an older version knew: whether the music goes on when the queue ends.
    pub autoplay: bool,
    /// What happens when the queue ends, `None` until it is chosen. See [`Settings::ending`].
    pub at_end: Option<AtEnd>,
    /// For how many seconds a track comes in over the end of the one before, 0 for none.
    pub crossfade: u8,
    /// Loose files found by a scan go to their artist's folder without asking.
    pub organize_alone: bool,
    /// A level meter beside the volume.
    pub meter: bool,
    /// Asks lrclib.net for the lyrics the files do not have.
    pub online_lyrics: bool,
    /// The internet may be asked about the artist or the album that is open.
    pub online_about: bool,
    /// How files were converted the last time, and the folder they went to.
    pub convert: crate::convert::Choice,
    pub convert_to: Option<PathBuf>,
    /// Control from a phone on the local network.
    pub remote: crate::remote::Saved,
    /// Show what is playing on the user's Discord profile.
    pub discord: crate::discord::Saved,
    /// The id of one in `theme.rs`.
    pub theme: String,
    /// Of the whole interface, 1.0 is the usual size.
    pub zoom: f32,
    pub window: Place,
    /// Apart from `window`, which keeps the full window to go back to.
    pub mini: crate::mini::MiniPlace,
    pub favorites: Vec<TrackId>,
    /// From 1 to 5 stars.
    pub ratings: BTreeMap<TrackId, u8>,
    /// The number the phones know these lists by. See `sync.rs`.
    pub book: u64,
    pub playlists: Vec<Playlist>,
    /// The rules of the playlists that make themselves as the listener chose.
    pub rules: Vec<crate::rules::Own>,
    /// Most recent first.
    pub history: Vec<TrackId>,
    /// What a newer version of the app saved, kept for when it is used again.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Settings {
    pub fn ending(&self) -> AtEnd {
        let before = if self.autoplay {
            AtEnd::Next
        } else {
            AtEnd::Stop
        };
        match self.at_end.unwrap_or(before) {
            // What is alike is not measured in the basic mode.
            AtEnd::Similar if self.basic => AtEnd::Next,
            chosen => chosen,
        }
    }

    /// Follows files that were moved. True when something changed.
    pub fn relink(&mut self, moved: &HashMap<TrackId, TrackId>) -> bool {
        let mut changed = false;
        let mut follow = |ids: &mut Vec<TrackId>| {
            let mut here = false;
            for id in ids.iter_mut() {
                if let Some(new) = moved.get(id) {
                    id.clone_from(new);
                    here = true;
                }
            }
            changed |= here;
            here
        };
        for playlist in &mut self.playlists {
            follow(&mut playlist.tracks);
        }
        // These two have each track once, and the new place may be there already.
        for ids in [&mut self.favorites, &mut self.history] {
            if follow(ids) {
                let mut seen = HashSet::new();
                ids.retain(|id| seen.insert(id.clone()));
            }
        }
        let rated: Vec<TrackId> = (self.ratings.keys().filter(|id| moved.contains_key(id)))
            .cloned()
            .collect();
        for id in rated {
            if let Some(stars) = self.ratings.remove(&id) {
                self.ratings.entry(moved[&id].clone()).or_insert(stars);
                changed = true;
            }
        }
        changed
    }
}

impl Settings {
    /// The output and whether it is an exclusive one. The basic mode has only the ones of
    /// Windows, through its mixer.
    pub fn output(&self) -> (Option<String>, bool) {
        if !self.basic {
            return (self.device.clone(), self.exclusive);
        }
        let device = self.device.clone();
        let of_windows = |id: &String| !id.starts_with(crate::output::ASIO);
        (device.filter(of_windows), false)
    }

    /// The rate for exclusive mode.
    pub fn aim(&self) -> Aim {
        match self.upsampling.filter(|_| !self.basic) {
            Some(most) => Aim::Up(most),
            None => self.out_rate.filter(|_| !self.basic).into(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folders: Vec::new(),
            basic: false,
            device: None,
            limits: BTreeMap::new(),
            asio_volumes: BTreeMap::new(),
            exclusive: false,
            out_rate: None,
            upsampling: None,
            dsd: Default::default(),
            dsd_level: true,
            volume: 1.0,
            equalizer: Equalizer::default(),
            own_equalizers: false,
            equalizers: BTreeMap::new(),
            shaping: Default::default(),
            effect: Default::default(),
            hotkeys: Default::default(),
            game: Default::default(),
            room: Default::default(),
            presets: Vec::new(),
            leveling: Default::default(),
            autoplay: true,
            at_end: None,
            crossfade: 0,
            organize_alone: false,
            meter: false,
            online_lyrics: false,
            online_about: false,
            convert: Default::default(),
            convert_to: None,
            remote: Default::default(),
            discord: Default::default(),
            theme: String::new(),
            zoom: 1.0,
            window: Place::default(),
            mini: Default::default(),
            favorites: Vec::new(),
            ratings: BTreeMap::new(),
            book: 0,
            playlists: Vec::new(),
            rules: Vec::new(),
            history: Vec::new(),
            other: Map::new(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Playlist {
    pub name: String,
    pub tracks: Vec<TrackId>,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// Leaves out only the fields and list entries that have the wrong type.
fn usable_part(mut fields: Map<String, Value>) -> Settings {
    let usable = |name: &str, value: &Value| Settings::deserialize(json!({ name: value })).is_ok();
    fields.retain(|name, value| {
        if !usable(name, value)
            && let Value::Array(items) = value
        {
            items.retain(|item| usable(name, &json!([item])));
        }
        usable(name, value)
    });
    Settings::deserialize(Value::Object(fields)).unwrap_or_default()
}

pub struct Store {
    dir: PathBuf,
    /// Files that exist but could not be read. They are never written over.
    protected: Vec<&'static str>,
    /// What the listener must know about the settings that were loaded.
    notice: Option<String>,
    /// Held while the app runs, so that only one copy uses this folder.
    _lock: Option<File>,
}

impl Store {
    /// `SIXHZ_DATA` points the app at another folder, for testing.
    pub fn test_folder() -> Option<PathBuf> {
        std::env::var_os("SIXHZ_DATA").map(PathBuf::from)
    }

    /// Not in `%APPDATA%`: Windows shows packaged apps, and what they start, a private copy of it.
    /// The app would then have different settings depending on who opened it.
    pub fn folder() -> PathBuf {
        Self::test_folder().unwrap_or_else(|| {
            std::env::home_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(".sixhz")
        })
    }

    /// `Ok(None)` means another copy of the app is using the folder.
    pub fn open(dir: PathBuf) -> std::io::Result<Option<Store>> {
        std::fs::create_dir_all(&dir)?;
        let lock = File::create(dir.join("sixhz.lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Store {
                dir,
                protected: Vec::new(),
                notice: None,
                _lock: Some(lock),
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    #[cfg(test)]
    pub fn at(dir: PathBuf) -> Store {
        Store {
            dir,
            protected: Vec::new(),
            notice: None,
            _lock: None,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// True when something saved could not be read and is being left alone.
    pub fn is_protecting(&self) -> bool {
        !self.protected.is_empty()
    }

    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// `None` when there is no such file or it cannot be read now.
    fn read(&mut self, name: &'static str) -> Option<Vec<u8>> {
        match std::fs::read(self.dir.join(name)) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => {
                crate::log::write(&format!("could not read {name}: {e}"));
                self.protected.push(name);
                None
            }
        }
    }

    /// Where a damaged file goes, next to earlier ones, so playlists are never lost.
    fn aside(&self, name: &str) -> Option<PathBuf> {
        aside(&self.dir, name)
    }

    fn load<T: DeserializeOwned + Default>(&mut self, name: &'static str) -> T {
        let (value, keep) = load_at(&self.dir, name);
        if keep {
            self.protected.push(name);
        }
        value
    }

    fn save<T: Serialize>(&self, name: &str, value: &T) -> anyhow::Result<()> {
        if self.protected.contains(&name) {
            anyhow::bail!("{name} não pôde ser lido e foi mantido como estava");
        }
        std::fs::create_dir_all(&self.dir)?;
        replace(&self.dir.join(name), &serde_json::to_vec(value)?)?;
        Ok(())
    }

    pub fn settings(&mut self) -> Settings {
        let Some(bytes) = self.read(SETTINGS) else {
            return Settings::default();
        };
        let error = match serde_json::from_slice(&bytes) {
            Ok(settings) => return settings,
            Err(e) => e,
        };
        crate::log::write(&format!("{SETTINGS} is damaged: {error}"));
        let (settings, notice) = if let Ok(fields) = serde_json::from_slice(&bytes) {
            let text = "Uma parte dos seus ajustes e playlists estava danificada e ficou de fora. \
                        O resto está como antes.";
            (usable_part(fields), text.to_string())
        } else if let Some((day, settings)) = self.newest_backup() {
            let text = format!(
                "Seus ajustes e playlists estavam danificados e foram recuperados da cópia de {}. \
                 O que você mudou desde então pode faltar.",
                day.format("%d/%m/%Y")
            );
            (settings, text)
        } else {
            let text = "Seus ajustes e playlists estavam danificados e não havia uma cópia para \
                        recuperar. Escolha de novo a pasta das suas músicas nos Ajustes.";
            (Settings::default(), text.to_string())
        };
        self.notice = Some(notice);
        // The damaged file stays in its place until the good one replaces it, so that closing the
        // app now only means doing this again.
        let aside = self.aside(SETTINGS);
        if aside.is_some_and(|p| std::fs::copy(self.dir.join(SETTINGS), p).is_ok()) {
            if let Err(e) = self.save(SETTINGS, &settings) {
                crate::log::write(&format!("could not save the recovered settings: {e}"));
            }
        } else {
            self.protected.push(SETTINGS);
        }
        settings
    }

    pub fn save_settings(&self, s: &Settings) -> anyhow::Result<()> {
        self.save_settings_on(Local::now().date_naive(), s)
    }

    fn save_settings_on(&self, today: NaiveDate, s: &Settings) -> anyhow::Result<()> {
        // Without a backup the settings still have to be saved.
        if let Err(e) = self.back_up(today) {
            crate::log::write(&format!("could not back up the settings: {e}"));
        }
        self.save(SETTINGS, s)
    }

    /// Keeps the settings as they were before the first change of the day.
    fn back_up(&self, today: NaiveDate) -> std::io::Result<()> {
        let dir = self.dir.join("backup");
        let copy = dir.join(format!("settings-{today}.json"));
        if copy.exists() {
            return Ok(());
        }
        let bytes = match std::fs::read(self.dir.join(SETTINGS)) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            read => read?,
        };
        if serde_json::from_slice::<Settings>(&bytes).is_err() {
            return Ok(());
        }
        std::fs::create_dir_all(&dir)?;
        replace(&copy, &bytes)?;
        for (_, old) in self.backups().into_iter().skip(BACKUPS) {
            std::fs::remove_file(old)?;
        }
        Ok(())
    }

    /// Newest first.
    fn backups(&self) -> Vec<(NaiveDate, PathBuf)> {
        let files = std::fs::read_dir(self.dir.join("backup"));
        let mut all: Vec<(NaiveDate, PathBuf)> = (files.into_iter().flatten().flatten())
            .filter_map(|file| {
                let name = file.file_name().into_string().ok()?;
                let day = name.strip_prefix("settings-")?.strip_suffix(".json")?;
                Some((day.parse().ok()?, file.path()))
            })
            .collect();
        all.sort_unstable_by(|a, b| b.cmp(a));
        all
    }

    fn newest_backup(&self) -> Option<(NaiveDate, Settings)> {
        self.backups().into_iter().find_map(|(day, path)| {
            let bytes = std::fs::read(path).ok()?;
            Some((day, serde_json::from_slice(&bytes).ok()?))
        })
    }

    pub fn tracks(&mut self) -> Vec<Track> {
        self.load("library.json")
    }

    pub fn queue(&mut self) -> SavedQueue {
        self.load("queue.json")
    }

    pub fn save_queue(&self, queue: &SavedQueue) -> anyhow::Result<()> {
        self.save("queue.json", queue)
    }

    pub fn save_sounds(&self, sounds: &sound::Saved) -> anyhow::Result<()> {
        self.save(SOUNDS_FILE, sounds)
    }

    pub fn save_loudness(&self, saved: &crate::loudness::Saved) -> anyhow::Result<()> {
        self.save(LOUDNESS_FILE, saved)
    }

    pub fn save_dynamics(&self, saved: &crate::dr::Saved) -> anyhow::Result<()> {
        self.save(DYNAMICS_FILE, saved)
    }

    pub fn save_origins(&self, saved: &crate::origin::Saved) -> anyhow::Result<()> {
        self.save(crate::files::ORIGIN_FILE, saved)
    }

    pub fn verified(&mut self) -> crate::verify::Saved {
        self.load("verified.json")
    }

    pub fn save_verified(&self, saved: &crate::verify::Saved) -> anyhow::Result<()> {
        self.save("verified.json", saved)
    }

    pub fn listens(&self) -> Vec<Listen> {
        crate::files::listens(&self.dir)
    }

    pub fn add_listens(&self, listens: &[Listen]) -> anyhow::Result<()> {
        crate::files::add_listens(&self.dir, listens)
    }

    pub fn save_tracks(&self, tracks: &[Arc<Track>]) -> anyhow::Result<()> {
        let plain: Vec<&Track> = tracks.iter().map(|t| &**t).collect();
        self.save("library.json", &plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::temp;

    #[test]
    fn settings_survive_a_round_trip_and_a_damaged_file_is_kept() {
        let mut store = Store::at(temp("store"));
        let mut s = Settings::default();
        s.playlists.push(Playlist {
            name: "Viagem".into(),
            tracks: vec![TrackId::new("C:/a.flac")],
            ..Default::default()
        });
        s.volume = 0.5;
        store.save_settings(&s).unwrap();
        let back = store.settings();
        assert_eq!(back.playlists[0].name, "Viagem");
        assert_eq!(back.volume, 0.5);

        std::fs::write(store.dir.join("settings.json"), b"{ damaged").unwrap();
        assert!(store.settings().playlists.is_empty());
        assert!(store.dir.join("settings.json.bad0").exists());
        assert!(!store.is_protecting());
    }

    fn fresh(name: &str) -> Store {
        let dir = temp(name);
        let _ = std::fs::remove_dir_all(&dir);
        Store::at(dir)
    }

    fn with_playlist(name: &str) -> Settings {
        Settings {
            playlists: vec![Playlist {
                name: name.into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, n).unwrap()
    }

    #[test]
    fn the_settings_of_the_last_ten_days_are_kept() {
        let store = fresh("rotation");
        for n in 1..=14 {
            for part in ["manhã", "noite"] {
                let s = with_playlist(&format!("{part} {n}"));
                store.save_settings_on(day(n), &s).unwrap();
            }
        }
        let backups = store.backups();
        let days: Vec<NaiveDate> = backups.iter().map(|b| b.0).collect();
        assert_eq!(days, (5..=14).rev().map(day).collect::<Vec<_>>());
        // Each has what there was before that day began.
        let (newest, s) = store.newest_backup().unwrap();
        assert_eq!((newest, &*s.playlists[0].name), (day(14), "noite 13"));

        // A damaged file is never a backup.
        std::fs::write(store.dir.join(SETTINGS), b"{ damaged").unwrap();
        store.save_settings_on(day(15), &s).unwrap();
        assert_eq!(store.backups()[0].0, day(14));
    }

    #[test]
    fn damaged_settings_come_back_from_the_newest_good_backup() {
        let mut store = fresh("recover");
        for n in 1..=3 {
            let s = with_playlist(&format!("dia {n}"));
            store.save_settings_on(day(n), &s).unwrap();
        }
        std::fs::write(store.dir.join("backup/settings-2026-03-03.json"), [0; 64]).unwrap();
        std::fs::write(store.dir.join(SETTINGS), [0; 64]).unwrap();
        assert_eq!(store.settings().playlists[0].name, "dia 1");
        assert!(store.take_notice().unwrap().contains("02/03/2026"));
        assert_eq!(
            std::fs::read(store.dir.join("settings.json.bad0")).unwrap(),
            [0; 64]
        );
        // It was put in place at once: the next start has nothing to recover.
        assert_eq!(store.settings().playlists[0].name, "dia 1");
        assert_eq!(store.take_notice(), None);

        let mut store = fresh("no-backup");
        std::fs::create_dir_all(&store.dir).unwrap();
        std::fs::write(store.dir.join(SETTINGS), b"").unwrap();
        assert!(store.settings().playlists.is_empty());
        assert!(store.take_notice().unwrap().contains("não havia uma cópia"));
    }

    #[test]
    fn one_wrong_field_does_not_cost_the_rest() {
        let mut store = fresh("wrong-type");
        std::fs::create_dir_all(&store.dir).unwrap();
        let text = r#"{"volume": "alto", "theme": "neon", "favorites": ["C:/a.flac", 7],
            "playlists": [{"name": "Viagem", "tracks": ["C:/a.flac"]}, {"name": 3}], "novo": 1}"#;
        std::fs::write(store.dir.join(SETTINGS), text).unwrap();
        let s = store.settings();
        assert_eq!((s.volume, &*s.theme), (1.0, "neon"));
        assert_eq!(s.favorites, [TrackId::new("C:/a.flac")]);
        assert_eq!((s.playlists.len(), &*s.playlists[0].name), (1, "Viagem"));
        assert_eq!(s.other["novo"], 1);
        assert!(store.take_notice().is_some());
        assert!(store.dir.join("settings.json.bad0").exists());
    }

    #[test]
    fn what_a_newer_version_saved_is_kept() {
        let mut store = fresh("newer");
        std::fs::create_dir_all(&store.dir).unwrap();
        let text = r#"{"volume": 0.5, "novo": {"a": [1, 2]},
            "playlists": [{"name": "Viagem", "tracks": [], "capa": "azul"}]}"#;
        std::fs::write(store.dir.join(SETTINGS), text).unwrap();
        let s = store.settings();
        assert_eq!(store.take_notice(), None);
        store.save_settings(&s).unwrap();
        let saved = std::fs::read(store.dir.join(SETTINGS)).unwrap();
        let saved: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(saved["novo"], json!({"a": [1, 2]}));
        assert_eq!(saved["playlists"][0]["capa"], "azul");
        assert_eq!(saved["volume"], 0.5);
    }

    #[test]
    fn lists_follow_files_that_moved() {
        let id = TrackId::new;
        let mut s = with_playlist("Viagem");
        s.playlists[0].tracks = vec![id("a"), id("b"), id("a")];
        s.favorites = vec![id("a"), id("novo a"), id("b")];
        s.history = vec![id("b"), id("a")];
        assert!(!s.relink(&HashMap::from([(id("c"), id("novo c"))])));
        assert!(s.relink(&HashMap::from([(id("a"), id("novo a"))])));
        let expected = [id("novo a"), id("b"), id("novo a")];
        assert_eq!(s.playlists[0].tracks, expected);
        assert_eq!(s.favorites, [id("novo a"), id("b")]);
        assert_eq!(s.history, [id("b"), id("novo a")]);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_written_over() {
        let mut store = Store::at(temp("unreadable"));
        // A folder in the file's place: it exists, and reading it fails.
        let path = store.dir.join("settings.json");
        std::fs::create_dir_all(&path).unwrap();
        assert!(store.settings().folders.is_empty());
        assert!(store.is_protecting());
        assert!(store.save_settings(&Settings::default()).is_err());
        assert!(path.is_dir());
        // The other file is not affected.
        assert!(store.save_tracks(&[]).is_ok());
    }

    #[test]
    fn listens_are_added_and_survive_a_cut_line() {
        let store = Store::at(temp("listens"));
        let _ = std::fs::remove_dir_all(&store.dir);
        assert!(store.listens().is_empty());
        let named = |title: &str| Listen {
            title: title.into(),
            heard: 61.5,
            ..Default::default()
        };
        store.add_listens(&[named("Maré"), named("Sol")]).unwrap();
        let path = store.dir.join("listens.jsonl");
        let mut text = std::fs::read(&path).unwrap();
        text.extend_from_slice(b"{\"at\":12,\"tit");
        std::fs::write(&path, text).unwrap();
        store.add_listens(&[named("Rio")]).unwrap();
        assert_eq!(store.listens(), [named("Maré"), named("Sol"), named("Rio")]);
    }

    #[test]
    fn only_one_copy_uses_a_folder() {
        let dir = temp("single");
        let first = Store::open(dir.clone()).unwrap();
        assert!(first.is_some());
        assert!(Store::open(dir.clone()).unwrap().is_none());
        drop(first);
        assert!(Store::open(dir).unwrap().is_some());
    }
}
