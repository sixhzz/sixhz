//! The saved files both apps share, in the same JSON: written whole in one step, set aside when
//! damaged, and the listens one line each. The settings around them are in each app's `store`.

use crate::listens::Listen;
use serde::de::DeserializeOwned;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The measures, which their own thread reads.
pub const SOUNDS_FILE: &str = "sounds.json";
pub const DYNAMICS_FILE: &str = "dr.json";
pub const ORIGIN_FILE: &str = "origin.json";
pub const LOUDNESS_FILE: &str = "loudness.json";
pub const LISTENS_FILE: &str = "listens.jsonl";

/// A file or folder name Windows accepts, close to the original: "?" and ":" become their
/// full-width forms, which look almost the same.
pub fn clean(name: &str) -> String {
    let swapped: String = (name.chars())
        .map(|c| match c {
            '?' => '？',
            ':' => '：',
            '<' | '>' | '"' | '/' | '\\' | '|' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let spaced = swapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = spaced.trim_end_matches(['.', ' ']);
    match name {
        "" => "_".into(),
        n if reserved(n) => format!("_{n}"),
        n => n.into(),
    }
}

/// CON, NUL, COM1 and the like are devices to Windows, also with an extension.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end().to_ascii_uppercase();
    let numbered =
        |prefix| stem.len() == 4 && stem.starts_with(prefix) && stem.as_bytes()[3].is_ascii_digit();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
}

/// Where a damaged file goes, next to earlier ones, so that nothing is ever lost.
pub fn aside(dir: &Path, name: &str) -> Option<PathBuf> {
    (0..100)
        .map(|i| dir.join(format!("{name}.bad{i}")))
        .find(|p| !p.exists())
}

/// Reads a saved file, also away from the interface. True with it when the file must be left
/// alone: it could not be read, or it is damaged and could not be set aside.
pub fn load_at<T: DeserializeOwned + Default>(dir: &Path, name: &str) -> (T, bool) {
    let bytes = match std::fs::read(dir.join(name)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return (T::default(), false),
        Err(e) => {
            crate::log::write(&format!("could not read {name}: {e}"));
            return (T::default(), true);
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => (value, false),
        Err(e) => {
            crate::log::write(&format!("{name} is damaged: {e}"));
            let path = dir.join(name);
            let moved = aside(dir, name).is_some_and(|p| std::fs::rename(&path, p).is_ok());
            (T::default(), !moved)
        }
    }
}

/// Replacing in one step means a crash never leaves half a file.
pub fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension("json.new");
    let mut file = File::create(&temp)?;
    file.write_all(bytes)?;
    // Otherwise, if the PC turns off, the new name may be on disk before what is in the file.
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)
}

/// One line per listen, so adding one never rewrites years of them. Damaged lines are skipped.
pub fn listens(dir: &Path) -> Vec<Listen> {
    listens_after(dir, LISTENS_FILE, 0, usize::MAX).0
}

/// At most `most` of the listens in the file `name` after its first `from` bytes, and the bytes
/// read so far. A line that is still being written is left for the next time.
pub fn listens_after(dir: &Path, name: &str, from: u64, most: usize) -> (Vec<Listen>, u64) {
    let mut bytes = Vec::new();
    let read = File::open(dir.join(name)).and_then(|mut file| {
        file.seek(SeekFrom::Start(from))?;
        file.read_to_end(&mut bytes)
    });
    if read.is_err() {
        return (Vec::new(), from);
    }
    let (mut listens, mut end) = (Vec::new(), from);
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        if listens.len() == most || (from > 0 && !line.ends_with(b"\n")) {
            break;
        }
        end += line.len() as u64;
        listens.extend(serde_json::from_slice::<Listen>(line).ok());
    }
    (listens, end)
}

pub fn add_listens(dir: &Path, listens: &[Listen]) -> anyhow::Result<()> {
    add_listens_to(dir, LISTENS_FILE, listens)
}

pub fn add_listens_to(dir: &Path, name: &str, listens: &[Listen]) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?;
    let mut text = Vec::new();
    // A line cut short, by the PC turning off, must not swallow the next one.
    let mut last = *b"\n";
    if file.seek(SeekFrom::End(-1)).is_ok() {
        file.read_exact(&mut last)?;
    }
    let end = file.seek(SeekFrom::End(0))?;
    if last != *b"\n" {
        text.push(b'\n');
    }
    for listen in listens {
        serde_json::to_writer(&mut text, listen)?;
        text.push(b'\n');
    }
    let written = file.write_all(&text).and_then(|()| file.sync_all());
    if written.is_err() {
        // They will be added again, and what did get written would count twice.
        file.set_len(end)?;
    }
    Ok(written?)
}
