//! Music of the paired PC copied to the phone, to listen to away from its network. A thread copies
//! one file after the other, goes on from where it was when the Wi-Fi comes back, and keeps in
//! `downloads.json` which track of the PC each file is. The copies are in the app's own folder, so
//! Android asks for no permission; they go with the app when it is uninstalled.

use crate::bridge;
use crate::client::{self, Missing, PcFiles};
use crate::files;
use crate::library::Track;
use crate::source::TrackId;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use symphonia::core::io::MediaSource;

/// The folder with the copies, as the page of the folders shows it.
pub const FOLDER: &str = "Baixadas do PC";
const FILE: &str = "downloads.json";
/// Before the PC is asked again when it does not answer.
const RETRY: Duration = Duration::from_secs(10);
/// The longest name of a file or a folder, in bytes. Android takes 255.
const LONGEST: usize = 180;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// The file of each track, by its token on the PC, from the folder with the copies on.
    files: HashMap<String, PathBuf>,
    /// Still to be copied, the next one first.
    waiting: VecDeque<Track>,
}

#[derive(Default)]
struct Inner {
    saved: Saved,
    /// Of the file being copied: its token, and the bytes that are here.
    now: Option<String>,
    bytes: u64,
    /// Copied since the last time that nothing was left.
    done: usize,
    failed: usize,
    /// Why it waits for the PC.
    stuck: Option<String>,
    working: bool,
    /// The file being copied is not wanted any more.
    stop: bool,
    /// What the listener should know, once.
    note: Option<String>,
    version: u64,
}

/// What the screens show of it.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Progress {
    pub title: String,
    /// Files copied, and all there are in this round.
    pub done: usize,
    pub all: usize,
    /// Of the bytes of the round, from 0 to 1.
    pub part: f32,
    pub stuck: Option<String>,
}

pub struct Downloads {
    dir: PathBuf,
    data: PathBuf,
    pc: PcFiles,
    /// The list could not be read: it is left alone, and nothing new is copied.
    protected: bool,
    inner: Mutex<Inner>,
    wake: Condvar,
}

enum Trouble {
    /// The PC does not have the file any more.
    Gone,
    Stopped,
    Full,
    /// The PC does not answer, or the connection fell.
    Away(String),
}

impl Downloads {
    /// `own` is the folder that Android gives the app, and `data` the one of the settings.
    pub fn open(own: &Path, data: &Path, pc: PcFiles) -> Arc<Downloads> {
        let (mut saved, protected): (Saved, bool) = files::load_at(data, FILE);
        let dir = own.join(FOLDER);
        saved.files.retain(|_, path| dir.join(path).is_file());
        let all = Arc::new(Downloads {
            dir,
            data: data.to_path_buf(),
            pc,
            protected,
            inner: Mutex::new(Inner {
                saved,
                ..Default::default()
            }),
            wake: Condvar::new(),
        });
        all.tell_copies(&all.lock());
        all.go_on();
        all
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Changes with every file that comes or goes.
    pub fn version(&self) -> u64 {
        self.lock().version
    }

    pub fn working(&self) -> bool {
        self.lock().working
    }

    pub fn take_note(&self) -> Option<String> {
        self.lock().note.take()
    }

    /// The tokens of the tracks that are here, and of those that wait.
    pub fn tokens(&self) -> (HashSet<String>, HashSet<String>) {
        let inner = self.lock();
        let here = inner.saved.files.keys().cloned().collect();
        let waiting = inner.saved.waiting.iter().filter_map(|t| token(&t.id));
        (here, waiting.map(str::to_string).collect())
    }

    /// The token of the track whose copy is this file.
    pub fn token_of(&self, id: &TrackId) -> Option<String> {
        if let Some(token) = token(id) {
            return Some(token.to_string());
        }
        let path = id.path()?.strip_prefix(&self.dir).ok()?;
        let inner = self.lock();
        let found = inner.saved.files.iter().find(|(_, p)| p.as_path() == path);
        found.map(|(token, _)| token.clone())
    }

    /// How many files there are and the bytes they take.
    pub fn size(&self) -> (usize, u64) {
        let paths: Vec<PathBuf> = self.lock().saved.files.values().cloned().collect();
        let size = |p: &PathBuf| fs::metadata(self.dir.join(p)).map_or(0, |m| m.len());
        (paths.len(), paths.iter().map(size).sum())
    }

    pub fn progress(&self) -> Option<Progress> {
        let inner = self.lock();
        let next = inner.saved.waiting.front()?;
        if !inner.working {
            return None;
        }
        let left: u64 = inner.saved.waiting.iter().map(|t| t.size).sum();
        let here = inner.bytes.min(next.size);
        let done = inner.done as f32;
        // The sizes of those that are done are not kept: each counts as one of the rest.
        let each = left as f32 / inner.saved.waiting.len() as f32;
        let whole = left as f32 + done * each;
        Some(Progress {
            title: next.title.clone(),
            done: inner.done,
            all: inner.done + inner.saved.waiting.len(),
            part: ((done * each + here as f32) / whole.max(1.0)).clamp(0.0, 1.0),
            stuck: inner.stuck.clone(),
        })
    }

    /// Copies these too. Those that are here or wait already are skipped.
    pub fn add(self: &Arc<Self>, tracks: impl IntoIterator<Item = Track>) -> Result<usize> {
        if self.protected {
            return Err(anyhow!(
                "{FILE} não pôde ser lido e foi mantido como estava"
            ));
        }
        let mut inner = self.lock();
        let before = inner.saved.waiting.len();
        let mut inside = false;
        let mut known: HashSet<String> = inner.saved.files.keys().cloned().collect();
        let waiting = inner.saved.waiting.iter().filter_map(|t| token(&t.id));
        known.extend(waiting.map(str::to_string));
        for track in tracks {
            // Its file has the whole album.
            if track.inside {
                inside = true;
                continue;
            }
            if token(&track.id).is_some_and(|t| known.insert(t.to_string())) {
                inner.saved.waiting.push_back(track);
            }
        }
        let new = inner.saved.waiting.len() - before;
        if new == 0 && inside {
            return Err(anyhow!(
                "Faixas de um álbum em arquivo único tocam do PC, mas não podem ser baixadas"
            ));
        }
        self.save(&inner)?;
        drop(inner);
        self.go_on();
        Ok(new)
    }

    /// Nothing more is copied. What is here stays.
    pub fn cancel(&self) {
        let mut inner = self.lock();
        inner.saved.waiting.clear();
        inner.stop = true;
        inner.version += 1;
        let _ = self.save(&inner);
        self.wake.notify_all();
    }

    /// Deletes the copies of these tracks; they are still on the PC.
    pub fn remove(&self, tokens: &HashSet<String>) {
        let mut inner = self.lock();
        inner.stop |= inner.now.as_ref().is_some_and(|n| tokens.contains(n));
        (inner.saved.waiting).retain(|t| token(&t.id).is_none_or(|t| !tokens.contains(t)));
        for token in tokens {
            let Some(path) = inner.saved.files.remove(token) else {
                continue;
            };
            let path = self.dir.join(path);
            let _ = fs::remove_file(&path);
            self.tidy(path.parent());
        }
        inner.version += 1;
        let _ = self.save(&inner);
        self.tell_copies(&inner);
        self.wake.notify_all();
    }

    /// Takes away the folders of an album and an artist without music.
    fn tidy(&self, folder: Option<&Path>) {
        let Some(album) = folder.filter(|f| *f != self.dir && f.starts_with(&self.dir)) else {
            return;
        };
        let cover = album.join("cover.jpg");
        let only = |entry: io::Result<fs::DirEntry>| entry.is_ok_and(|e| e.path() == cover);
        if fs::read_dir(album).is_ok_and(|mut all| all.all(only)) {
            let _ = fs::remove_file(&cover);
            // Only empty folders go.
            let _ = fs::remove_dir(album);
            let _ = album.parent().map(fs::remove_dir);
        }
    }

    fn save(&self, inner: &Inner) -> Result<()> {
        anyhow::ensure!(!self.protected, "{FILE} está protegido");
        crate::store::save(&self.data, FILE, &inner.saved)
    }

    /// The player reads the copy of a track of the PC when there is one.
    fn tell_copies(&self, inner: &Inner) {
        let copies = (inner.saved.files.iter())
            .map(|(token, path)| (token.clone(), self.dir.join(path)))
            .collect();
        *self.pc.1.write().unwrap_or_else(|e| e.into_inner()) = copies;
    }

    /// Starts the thread, when there is something to copy and it does not run.
    pub fn go_on(self: &Arc<Self>) {
        let mut inner = self.lock();
        if inner.working || inner.saved.waiting.is_empty() || self.protected {
            return;
        }
        (inner.working, inner.done, inner.failed) = (true, 0, 0);
        let all = self.clone();
        let started = std::thread::Builder::new()
            .name("downloads".into())
            .spawn(move || all.work());
        inner.working = started.is_ok();
    }

    fn work(&self) {
        while let Some(track) = self.next() {
            let result = self.fetch(&track);
            let mut inner = self.lock();
            inner.now = None;
            inner.bytes = 0;
            inner.stuck = None;
            let stopped = std::mem::take(&mut inner.stop);
            let first = inner
                .saved
                .waiting
                .front()
                .is_some_and(|t| t.id == track.id);
            match result {
                Ok(path) if !stopped => {
                    if first {
                        inner.saved.waiting.pop_front();
                    }
                    let token = token(&track.id).unwrap_or_default().to_string();
                    inner.saved.files.insert(token, path);
                    inner.done += 1;
                    inner.version += 1;
                    self.tell_copies(&inner);
                }
                Ok(path) => {
                    let path = self.dir.join(path);
                    let _ = fs::remove_file(&path);
                    self.tidy(path.parent());
                }
                Err(Trouble::Stopped) => {}
                Err(Trouble::Gone) => {
                    if first {
                        inner.saved.waiting.pop_front();
                    }
                    inner.failed += 1;
                    inner.version += 1;
                }
                Err(Trouble::Full) => {
                    inner.saved.waiting.clear();
                    inner.note = Some("O celular ficou sem espaço, e a cópia parou.".into());
                }
                Err(Trouble::Away(why)) => {
                    inner.stuck = Some(why);
                    drop(inner);
                    bridge::repaint();
                    let wait = self.wake.wait_timeout(self.lock(), RETRY);
                    drop(wait);
                    continue;
                }
            }
            if let Err(e) = self.save(&inner) {
                crate::log::write(&format!("could not save {FILE}: {e}"));
            }
            drop(inner);
            bridge::repaint();
        }
        bridge::downloading(None);
        bridge::repaint();
    }

    /// The next one to copy, or none, and then the thread ends.
    fn next(&self) -> Option<Track> {
        let mut inner = self.lock();
        inner.stop = false;
        let Some(track) = inner.saved.waiting.front().cloned() else {
            inner.working = false;
            let (done, failed) = (inner.done, inner.failed);
            let lost = match failed {
                0 => String::new(),
                1 => " Uma não está mais no PC.".into(),
                n => format!(" {n} não estão mais no PC."),
            };
            if done + failed > 0 && inner.note.is_none() {
                let what = match done {
                    1 => "Uma música baixada do PC.".to_string(),
                    n => format!("{n} músicas baixadas do PC."),
                };
                inner.note = Some(what + &lost);
            }
            inner.version += 1;
            return None;
        };
        inner.now = token(&track.id).map(str::to_string);
        let all = inner.done + inner.saved.waiting.len();
        let done = inner.done;
        drop(inner);
        bridge::downloading(Some((&track.title, done, all)));
        Some(track)
    }

    /// Copies one file and gives where it is, from the folder with the copies on.
    fn fetch(&self, track: &Track) -> Result<PathBuf, Trouble> {
        let away = |e: anyhow::Error| match e.is::<Missing>() {
            true => Trouble::Gone,
            false => Trouble::Away(e.to_string()),
        };
        let disk = |e: io::Error| match e.kind() {
            io::ErrorKind::StorageFull => Trouble::Full,
            _ => Trouble::Away(format!("não foi possível gravar no celular: {e}")),
        };
        let token = token(&track.id).ok_or(Trouble::Gone)?;
        let pc = self.pc.pc().ok_or_else(|| {
            let text = "o celular não está ligado a um PC";
            Trouble::Away(text.into())
        })?;
        let mut from = pc.file(token).map_err(away)?;
        let length = from.byte_len().unwrap_or(0);
        fs::create_dir_all(&self.dir).map_err(disk)?;
        let part = self.dir.join(format!("{token}.parte"));
        let mut to = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part)
            .map_err(disk)?;
        let mut here = to.metadata().map_or(0, |m| m.len());
        if here > length {
            to.set_len(0).map_err(disk)?;
            here = 0;
        }
        from.seek(SeekFrom::Start(here)).map_err(disk)?;
        let mut buffer = vec![0; 256 * 1024];
        while here < length {
            {
                let mut inner = self.lock();
                inner.bytes = here;
                if inner.stop {
                    drop(inner);
                    let _ = fs::remove_file(&part);
                    return Err(Trouble::Stopped);
                }
            }
            let n = match from.read(&mut buffer) {
                Ok(0) => return Err(Trouble::Away("a conexão com o PC caiu".into())),
                Ok(n) => n,
                Err(e) => return Err(Trouble::Away(format!("a conexão com o PC caiu: {e}"))),
            };
            to.write_all(&buffer[..n]).map_err(disk)?;
            here += n as u64;
        }
        to.sync_all().map_err(disk)?;
        drop(to);
        let placed = self.place(track, &part).map_err(|e| {
            let text = format!("não foi possível gravar no celular: {e}");
            Trouble::Away(text)
        })?;
        if let Some(album) = self.dir.join(&placed).parent()
            && !album.join("cover.jpg").exists()
            && let Some(cover) = pc.cover(token)
        {
            let _ = fs::write(album.join("cover.jpg"), cover);
        }
        Ok(placed)
    }

    /// Gives the whole file its name.
    fn place(&self, track: &Track, part: &Path) -> Result<PathBuf> {
        let mut head = [0; 12];
        let n = File::open(part)?.read(&mut head)?;
        let extension = extension(&head[..n], &track.codec);
        let artist = match &*track.album_artist {
            "" => &track.artist,
            name => name,
        };
        let album = match &*track.album {
            "" => "Sem álbum",
            name => name,
        };
        let folder = PathBuf::from(name(artist)).join(name(album));
        fs::create_dir_all(self.dir.join(&folder))?;
        let number = match (track.disc, track.number) {
            (_, 0) => String::new(),
            (0 | 1, n) => format!("{n:02} "),
            (disc, n) => format!("{disc}-{n:02} "),
        };
        let stem = name(&format!("{number}{}", track.title));
        for i in 1..100 {
            let copy = match i {
                1 => format!("{stem}.{extension}"),
                i => format!("{stem} ({i}).{extension}"),
            };
            let path = folder.join(copy);
            let whole = self.dir.join(&path);
            if !whole.exists() {
                fs::rename(part, &whole).context("o arquivo não pôde mudar de nome")?;
                return Ok(path);
            }
        }
        Err(anyhow!("há cópias demais com o mesmo nome"))
    }
}

fn token(id: &TrackId) -> Option<&str> {
    client::token(id)
}

/// Whether this file is a copy of one of the PC. Its tags are those of the PC, which changes them.
pub fn is_copy(track: &Track) -> bool {
    let path = track.id.path();
    path.is_some_and(|p| p.components().any(|c| c.as_os_str() == FOLDER))
}

/// A name that a file or a folder may have on the phone and on a memory card.
fn name(text: &str) -> String {
    let plain: String = (text.chars())
        .map(|c| match c {
            '<' | '>' | '"' | '/' | '\\' | '|' | '*' | '?' | ':' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let mut name = plain.trim().trim_matches('.').trim().to_string();
    while name.len() > LONGEST {
        name.pop();
    }
    match name.trim_end() {
        "" => "_".into(),
        name => name.into(),
    }
}

/// What kind of file begins like this.
fn extension(head: &[u8], codec: &str) -> &'static str {
    match head {
        [b'f', b'L', b'a', b'C', ..] => "flac",
        [b'R', b'I', b'F', b'F', ..] => "wav",
        [b'F', b'O', b'R', b'M', ..] => "aiff",
        [b'O', b'g', b'g', b'S', ..] => "ogg",
        [b'c', b'a', b'f', b'f', ..] => "caf",
        [b'D', b'S', b'D', b' ', ..] => "dsf",
        [b'F', b'R', b'M', b'8', ..] => "dff",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "m4a",
        // An ID3 tag comes before several kinds.
        _ => match codec {
            "FLAC" => "flac",
            "AAC" => "aac",
            "WAV" => "wav",
            "AIFF" => "aiff",
            _ => "mp3",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fit_any_disk_and_the_kind_comes_from_the_file() {
        assert_eq!(name("AC/DC: Live?"), "AC_DC_ Live_");
        assert_eq!(name(" ... "), "_");
        assert_eq!(name("R.E.M."), "R.E.M");
        assert!(name(&"é".repeat(300)).len() <= LONGEST);
        assert_eq!(extension(b"fLaC\0\0", "MP3"), "flac");
        assert_eq!(extension(b"\0\0\0\x20ftypM4A ", "AAC"), "m4a");
        assert_eq!(extension(b"ID3\x04", "FLAC"), "flac");
        assert_eq!(extension(b"ID3\x04", "MP3"), "mp3");
        assert_eq!(extension(b"", ""), "mp3");
    }
}
