//! "Organizar músicas novas": music files left loose in a music folder go to
//! `<folder>\<Artist>\<Album>\<Artist> - <Title>.<ext>`, and copies of songs already in the library
//! go to the Recycle Bin once the listener confirms. Nothing is overwritten, nothing leaves the
//! music folders, and the last run can be undone.

use crate::app::App;
use crate::library::{self, Library, Track, artist_key, fold};
use crate::pages::note;
use crate::theme::theme;
use crate::widgets::*;
use eframe::egui::{self, Context, Id, Label, RichText, ScrollArea, Ui};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, ErrorKind};
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, UNIX_EPOCH};

/// The undo record of the last run, in the data folder.
pub const RECORD: &str = "organize-undo.json";
const RECORD_VERSION: u32 = 1;
/// Two copies of one song may be cut a little differently.
const SAME_LENGTH: f64 = 2.0;
const NO_TAGS: &str = "Sem nome de artista ou de álbum nas etiquetas";
const UNREADABLE: &str = "O sixhz não conseguiu ler o arquivo";
const LINK: &str = "A pasta do artista é um atalho para outro lugar";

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

/// One file to move.
#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub from: PathBuf,
    pub to: PathBuf,
    size: u64,
    modified: u64,
}

/// A loose file that is a song already in the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Repeat {
    pub file: PathBuf,
    pub copy_of: PathBuf,
    size: u64,
    modified: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub roots: Vec<PathBuf>,
    pub moves: Vec<Move>,
    pub repeats: Vec<Repeat>,
    /// Loose files that stay where they are, and why.
    pub left: Vec<(PathBuf, &'static str)>,
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.repeats.is_empty() && self.left.is_empty()
    }

    fn loose(&self) -> impl Iterator<Item = &PathBuf> {
        (self.moves.iter().map(|m| &m.from))
            .chain(self.repeats.iter().map(|r| &r.file))
            .chain(self.left.iter().map(|l| &l.0))
    }
}

/// What is in one music folder already: its artist folders and their album folders, by key.
#[derive(Default)]
pub struct Root {
    pub path: PathBuf,
    artists: HashMap<String, String>,
    albums: HashMap<(String, String), String>,
}

impl Root {
    fn read(path: &Path) -> Root {
        let mut root = Root {
            path: path.to_path_buf(),
            ..Default::default()
        };
        for (artist, dir) in folders(path) {
            for (album, _) in folders(&dir) {
                root.albums
                    .insert((artist_key(&artist), fold(&album)), album);
            }
            root.artists.insert(artist_key(&artist), artist);
        }
        root
    }
}

/// The folders in a folder. Links and junctions are left out: they may lead out of it.
fn folders(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    (entries.flatten())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .collect()
}

fn seconds(meta: &std::fs::Metadata) -> u64 {
    (meta.modified().ok())
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn is_music(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    ext.is_some_and(|e| library::EXTENSIONS.contains(&e.as_str()))
}

/// Reads the loose files of each music folder with the library's reader and plans where they go.
pub fn find(roots: &[PathBuf], known: Vec<Arc<Track>>) -> Plan {
    library::allow_large_covers();
    let roots: Vec<Root> = roots.iter().map(|r| Root::read(r)).collect();
    let (mut loose, mut left) = (Vec::new(), Vec::new());
    for root in &roots {
        let Ok(entries) = std::fs::read_dir(&root.path) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            // A link is not followed.
            let meta = std::fs::symlink_metadata(&path);
            let Some(meta) = meta.ok().filter(|m| m.is_file() && is_music(&path)) else {
                continue;
            };
            // The sheet of an album kept in one file would be left behind.
            let album = |t: &Arc<Track>| t.id.part().is_some() && t.id.file() == Some(&path);
            if known.iter().any(album) {
                continue;
            }
            match library::guarded(|| library::read(&path)) {
                Ok(mut t) => {
                    t.size = meta.len();
                    t.modified = seconds(&meta);
                    loose.push(t);
                }
                Err(_) => left.push((path, UNREADABLE)),
            }
        }
    }
    let is_loose = |t: &Track| {
        let parent = t.id.file().and_then(Path::parent);
        roots.iter().any(|r| parent == Some(&r.path))
    };
    let known = (known.iter())
        .filter(|t| !is_loose(t))
        .map(|t| Track::clone(t))
        .collect();
    let taken = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let mut plan = make_plan(&roots, known, loose, &taken);
    plan.left.extend(left);
    plan
}

/// A loose track and whose it is.
struct New {
    track: Arc<Track>,
    root: usize,
    main: String,
}

/// Plans with what is known: the library, the folders and which names are taken.
pub fn make_plan(
    roots: &[Root],
    known: Vec<Track>,
    loose: Vec<Track>,
    taken: &dyn Fn(&Path) -> bool,
) -> Plan {
    let mut plan = Plan {
        roots: roots.iter().map(|r| r.path.clone()).collect(),
        ..Default::default()
    };
    // The names with a comma that are one artist are those the library already knows: a loose
    // line such as "Ana, Bia" would otherwise count as one.
    let lib = Library::new(known);
    let root_of = |p: &Path| roots.iter().position(|r| p.starts_with(&r.path));
    let mut new = Vec::new();
    for t in loose.into_iter().map(Arc::new) {
        let Some(path) = t.id.path() else {
            continue;
        };
        // The reader's word for a file without an artist.
        if t.album.trim().is_empty() || t.artist == "Artista desconhecido" {
            plan.left.push((path.to_path_buf(), NO_TAGS));
            continue;
        }
        let Some(root) = path
            .parent()
            .and_then(|p| roots.iter().position(|r| r.path == p))
        else {
            continue;
        };
        let line = match t.album_artist.trim() {
            "" => &t.artist,
            _ => &t.album_artist,
        };
        let main = lib.first_name(line).to_string();
        new.push(New {
            track: t,
            root,
            main,
        });
    }
    let known = lib.files();
    // In an artist folder, the folder tells whose the song is.
    let main_of = |t: &Track| {
        let path = t.id.path()?;
        let artist = path.parent()?.parent()?;
        let root = root_of(path)?;
        (artist.parent()? == roots[root].path)
            .then(|| artist.file_name()?.to_str().map(str::to_string))
            .flatten()
    };
    one_artist_per_album(&lib, roots, &known, &main_of, &mut new);
    let artists = spellings(
        &new,
        |n| (n.root, artist_key(&clean(&n.main))),
        |n| clean(&n.main),
    );
    let artist = |n: &New| {
        let key = artist_key(&clean(&n.main));
        (roots[n.root].artists.get(&key))
            .unwrap_or(&artists[&(n.root, key)])
            .clone()
    };
    let album_key = |n: &New| (n.root, artist_key(&artist(n)), fold(&clean(&n.track.album)));
    let albums = spellings(&new, album_key, |n| clean(&n.track.album));
    let mut same: HashMap<(String, String), Vec<&Arc<Track>>> = HashMap::new();
    for t in known.iter().filter(|t| t.id.path().is_some()) {
        same.entry((fold(&t.album), fold(&t.title)))
            .or_default()
            .push(t);
    }
    let mut used = HashSet::new();
    for n in &new {
        let t = &n.track;
        let path = t.id.path().unwrap_or(Path::new("")).to_path_buf();
        let main = artist_key(&n.main);
        let copy = (same.get(&(fold(&t.album), fold(&t.title)))).and_then(|list| {
            list.iter().find(|k| {
                let by = |name: &str| artist_key(name) == main;
                (main_of(k).is_some_and(|f| by(&f)) || by(lib.first_name(&k.album_artist)))
                    && (k.seconds - t.seconds).abs() <= SAME_LENGTH
            })
        });
        if let Some(k) = copy {
            plan.repeats.push(Repeat {
                file: path,
                copy_of: k.id.path().unwrap_or(Path::new("")).to_path_buf(),
                size: t.size,
                modified: t.modified,
            });
            continue;
        }
        let (root, artist) = (&roots[n.root].path, artist(n));
        let (at, k, album) = album_key(n);
        let album = (roots[n.root].albums.get(&(k.clone(), album.clone())))
            .unwrap_or(&albums[&(at, k, album)]);
        let dir = root.join(&artist).join(album);
        if !inside(root, &dir) {
            plan.left.push((path, LINK));
            continue;
        }
        let to = free_name(&dir, &artist, t, &path, &used, taken);
        used.insert(to.to_string_lossy().to_lowercase());
        plan.moves.push(Move {
            from: path,
            to,
            size: t.size,
            modified: t.modified,
        });
    }
    // By folder; within one, in the order the names were given.
    plan.moves
        .sort_by_cached_key(|m| m.to.parent().map(|p| fold(&p.to_string_lossy())));
    plan
}

/// "Artist - Title.ext", or with " (2)" and on when that is taken: nothing is written over.
fn free_name(
    dir: &Path,
    artist: &str,
    t: &Track,
    from: &Path,
    used: &HashSet<String>,
    taken: &dyn Fn(&Path) -> bool,
) -> PathBuf {
    let ext = from.extension().map(|e| e.to_string_lossy().into_owned());
    let ext = ext.unwrap_or_default();
    (1..)
        .map(|n| {
            let name = match n {
                1 => format!("{artist} - {}", t.title),
                n => format!("{artist} - {} ({n})", t.title),
            };
            dir.join(format!("{}.{ext}", clean(&name)))
        })
        .find(|to| !used.contains(&to.to_string_lossy().to_lowercase()) && !taken(to))
        .unwrap_or_default()
}

/// The most used spelling for each key.
fn spellings<K: std::hash::Hash + Eq>(
    new: &[New],
    key: impl Fn(&New) -> K,
    name: impl Fn(&New) -> String,
) -> HashMap<K, String> {
    let mut uses: HashMap<K, BTreeMap<String, usize>> = HashMap::new();
    for n in new {
        *uses.entry(key(n)).or_default().entry(name(n)).or_default() += 1;
    }
    (uses.into_iter())
        .filter_map(|(k, names)| {
            let best = (names.into_iter())
                .max_by_key(|(name, uses)| (*uses, name.starts_with(char::is_uppercase)))?;
            Some((k, best.0))
        })
        .collect()
}

/// A track of an album, its main artist, and which loose one it is, if any.
type Member<'a> = (&'a Track, String, Option<usize>);

/// An album spread over several main artists goes to the one who is on all its tracks and already
/// has a folder. Without such an artist its tracks are kept apart.
fn one_artist_per_album(
    lib: &Library,
    roots: &[Root],
    known: &[Arc<Track>],
    main_of: &dyn Fn(&Track) -> Option<String>,
    new: &mut [New],
) {
    let root_of = |p: &Path| roots.iter().position(|r| p.starts_with(&r.path));
    // Each album's tracks with their main artist, and the loose one they are, if any.
    let mut groups: HashMap<(usize, String), Vec<Member>> = HashMap::new();
    for t in known {
        let (Some(root), Some(main)) = (t.id.path().and_then(root_of), main_of(t)) else {
            continue;
        };
        groups
            .entry((root, fold(&t.album)))
            .or_default()
            .push((t, main, None));
    }
    for (i, n) in new.iter().enumerate() {
        groups
            .entry((n.root, fold(&n.track.album)))
            .or_default()
            .push((&n.track, n.main.clone(), Some(i)));
    }
    let mut chosen = Vec::new();
    for ((root, _), group) in &groups {
        let mut mains: Vec<&String> = Vec::new();
        for (_, main, _) in group {
            if !mains.iter().any(|m| artist_key(m) == artist_key(main)) {
                mains.push(main);
            }
        }
        if mains.len() < 2 || group.iter().all(|g| g.2.is_none()) {
            continue;
        }
        let on_all = |m: &&String| {
            group.iter().all(|(t, main, _)| {
                let people = lib.people_of(&t.album_artist).into_iter();
                let mut people = people.chain(lib.people_of(&t.artist));
                artist_key(main) == artist_key(m) || people.any(|p| artist_key(&p) == artist_key(m))
            })
        };
        let has_folder = |m: &&String| roots[*root].artists.contains_key(&artist_key(&clean(m)));
        if let Some(best) = mains.into_iter().filter(on_all).find(has_folder) {
            chosen.extend(group.iter().filter_map(|g| Some((g.2?, best.clone()))));
        }
    }
    for (i, main) in chosen {
        new[i].main = main;
    }
}

/// Whether `path` is in `root` without passing through a link or junction, which could lead out.
fn inside(root: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    let mut at = root.to_path_buf();
    for part in rest.components() {
        let Component::Normal(name) = part else {
            return false;
        };
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            // Junctions count as links too.
            Ok(meta) if meta.file_type().is_symlink() => return false,
            Ok(_) => {}
            // What is not there yet leads nowhere.
            Err(e) if e.kind() == ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    true
}

/// Moves a file within one drive, failing when the new name is taken: `std::fs::rename` would
/// write over it.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (from, to) = (wide(from), wide(to));
    match unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Past the old length limit only the `\\?\` form of a path works.
fn wide(path: &Path) -> Vec<u16> {
    let text = path.as_os_str();
    let long = text.len() >= 248 && !text.to_string_lossy().starts_with(r"\\");
    let prefix = if long { r"\\?\" } else { "" };
    (prefix.encode_utf16())
        .chain(text.encode_wide())
        .chain([0])
        .collect()
}

/// Where unwanted copies go. Tests use their own, never the real Recycle Bin.
pub trait Bin: Send + Sync {
    fn recycle(&self, files: &[PathBuf]) -> io::Result<()>;
}

/// The Windows Recycle Bin, from where the listener can restore the files.
pub struct RecycleBin;

impl Bin for RecycleBin {
    fn recycle(&self, files: &[PathBuf]) -> io::Result<()> {
        use windows_sys::Win32::UI::Shell::*;
        let mut from: Vec<u16> = Vec::new();
        for f in files {
            from.extend(f.as_os_str().encode_wide());
            from.push(0);
        }
        from.push(0);
        // A drive without a Recycle Bin would delete them for good: Windows asks first.
        let flags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING;
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: from.as_ptr(),
            fFlags: flags as u16,
            ..Default::default()
        };
        let code = unsafe { SHFileOperationW(&mut op) };
        if code != 0 || op.fAnyOperationsAborted != 0 {
            return Err(io::Error::other(format!("SHFileOperation {code:#x}")));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pair {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// What a run did, to undo it. Written before the first move, so a crash leaves it too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub version: u32,
    pub roots: Vec<PathBuf>,
    pub moves: Vec<Pair>,
    pub recycled: Vec<PathBuf>,
    /// The folders the run made, removed again when empty.
    pub folders: Vec<PathBuf>,
}

fn save(path: &Path, record: &Record) -> io::Result<()> {
    let part = path.with_extension("json.part");
    std::fs::write(
        &part,
        serde_json::to_vec_pretty(record).map_err(io::Error::other)?,
    )?;
    std::fs::rename(part, path)
}

fn load(path: &Path) -> Option<Record> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

fn unchanged(path: &Path, size: u64, modified: u64) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && m.len() == size && seconds(&m) == modified)
}

/// The music folder a loose file is in.
fn root_of_loose<'a>(roots: &'a [PathBuf], file: &Path) -> Option<&'a PathBuf> {
    let root = roots.iter().find(|r| file.parent() == Some(r.as_path()))?;
    inside(root, file).then_some(root)
}

/// Moves the files and recycles the repeats when asked. On the first failure everything moved
/// is put back and nothing is recycled.
pub fn apply(plan: &Plan, recycle: bool, bin: &dyn Bin, record: &Path) -> Result<Record, String> {
    let mut rec = Record {
        version: RECORD_VERSION,
        roots: plan.roots.clone(),
        moves: (plan.moves.iter())
            .map(|m| Pair {
                from: m.from.clone(),
                to: m.to.clone(),
            })
            .collect(),
        ..Default::default()
    };
    save(record, &rec).map_err(|_| "Não foi possível guardar como desfazer".to_string())?;
    let mut done = Vec::new();
    let mut failed = None;
    for m in &plan.moves {
        match move_one(&plan.roots, m, &mut rec.folders) {
            Ok(()) => done.push(m),
            Err(why) => {
                failed = Some(format!("“{}” {why}", name_of(&m.from)));
                break;
            }
        }
    }
    if failed.is_none() && recycle && !plan.repeats.is_empty() {
        failed = recycle_repeats(plan, bin).err();
        rec.recycled = (plan.repeats.iter())
            .filter(|r| std::fs::symlink_metadata(&r.file).is_err())
            .map(|r| r.file.clone())
            .collect();
    }
    if let Some(why) = failed {
        let back = put_back(&done, &rec.folders);
        let _ = std::fs::remove_file(record);
        let mut text = match back {
            true => format!("Nada foi mudado: {why}."),
            false => format!("{why}. Alguns arquivos não voltaram para o lugar."),
        };
        if !rec.recycled.is_empty() {
            text += " Algumas repetidas já estavam na Lixeira.";
        }
        return Err(text);
    }
    save(record, &rec).map_err(|_| "Não foi possível guardar como desfazer".to_string())?;
    Ok(rec)
}

fn move_one(roots: &[PathBuf], m: &Move, made: &mut Vec<PathBuf>) -> Result<(), String> {
    let outside = "não está numa pasta de música";
    let root = root_of_loose(roots, &m.from).ok_or(outside)?;
    if !inside(root, &m.to) {
        return Err(LINK.to_lowercase());
    }
    if !unchanged(&m.from, m.size, m.modified) {
        return Err("mudou desde a revisão".into());
    }
    let dir = m.to.parent().ok_or(outside)?;
    let mut at = root.clone();
    for part in dir.strip_prefix(root).map_err(|_| outside)?.components() {
        at.push(part);
        match std::fs::create_dir(&at) {
            Ok(()) => made.push(at.clone()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return Err("não pôde ganhar uma pasta nova".into()),
        }
    }
    rename_new(&m.from, &m.to).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => "já tem um arquivo com o mesmo nome no destino".into(),
        _ => format!("não pôde ser movido ({e})"),
    })
}

fn recycle_repeats(plan: &Plan, bin: &dyn Bin) -> Result<(), String> {
    for r in &plan.repeats {
        if root_of_loose(&plan.roots, &r.file).is_none() {
            return Err(format!(
                "“{}” não está numa pasta de música",
                name_of(&r.file)
            ));
        }
        if !unchanged(&r.file, r.size, r.modified) {
            return Err(format!("“{}” mudou desde a revisão", name_of(&r.file)));
        }
    }
    let files: Vec<PathBuf> = plan.repeats.iter().map(|r| r.file.clone()).collect();
    bin.recycle(&files)
        .map_err(|e| format!("as repetidas não foram para a Lixeira ({e})"))
}

/// Undoes moves, newest first, then removes the folders they made if empty. True when all went back.
fn put_back(done: &[&Move], made: &[PathBuf]) -> bool {
    let back = done
        .iter()
        .rev()
        .all(|m| rename_new(&m.to, &m.from).is_ok());
    for dir in made.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
    back
}

#[derive(Debug, Default, PartialEq)]
pub struct Undone {
    /// The files now back in their old place.
    pub back: Vec<PathBuf>,
    /// Those that could not go back.
    pub stuck: usize,
}

/// Puts the files of the last run back. Repeats stay in the Recycle Bin.
pub fn undo(record: &Path) -> Result<Undone, String> {
    let rec = load(record).ok_or("O registro da última organização não pôde ser lido")?;
    if rec.version > RECORD_VERSION {
        return Err("A última organização foi feita por uma versão mais nova do sixhz".into());
    }
    let mut undone = Undone::default();
    let exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    for pair in rec.moves.iter().rev() {
        // Not moved before a crash, or already back.
        if !exists(&pair.to) && exists(&pair.from) {
            continue;
        }
        let root = rec
            .roots
            .iter()
            .find(|r| pair.from.parent() == Some(r.as_path()));
        let safe = root.is_some_and(|r| inside(r, &pair.to) && inside(r, &pair.from));
        if safe && rename_new(&pair.to, &pair.from).is_ok() {
            undone.back.push(pair.from.clone());
        } else {
            undone.stuck += 1;
        }
    }
    for dir in rec.folders.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
    let _ = std::fs::remove_file(record);
    Ok(undone)
}

/// What the window shows.
pub enum Window {
    Working(&'static str),
    Review(Plan),
    Done(String, bool),
    Failed(String),
}

enum Finished {
    Planned(Plan, bool),
    Applied(Result<Record, String>, bool),
    Undone(Result<Undone, String>),
}

pub struct Organizer {
    pub bin: Arc<dyn Bin>,
    job: Option<Receiver<Finished>>,
    pub window: Option<Window>,
    /// Loose files an automatic run has seen, so it does not take them again.
    seen: HashSet<PathBuf>,
    was_scanning: bool,
    /// Repeats an automatic run left in place for the listener to review.
    pub waiting: usize,
    /// Whether the last run can be undone, once looked up.
    undoable: Option<bool>,
}

impl Default for Organizer {
    fn default() -> Self {
        Organizer {
            bin: Arc::new(RecycleBin),
            job: None,
            window: None,
            seen: HashSet::new(),
            was_scanning: false,
            waiting: 0,
            undoable: None,
        }
    }
}

impl Organizer {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn bin(&self) -> Arc<dyn Bin> {
        self.bin.clone()
    }

    fn run(&mut self, ctx: &Context, work: impl FnOnce() -> Finished + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        self.job = Some(rx);
    }
}

fn record_path(app: &App) -> PathBuf {
    app.data_folder().join(RECORD)
}

pub fn plan_now(app: &mut App, ctx: &Context, auto: bool) {
    if app.organizer.busy() {
        return;
    }
    let (roots, known) = (app.settings.folders.clone(), app.lib.files());
    if !auto {
        app.organizer.window = Some(Window::Working("Procurando músicas soltas…"));
    }
    (app.organizer).run(ctx, move || Finished::Planned(find(&roots, known), auto));
}

fn start_apply(app: &mut App, ctx: &Context, plan: Plan, auto: bool) {
    let (bin, record) = (app.organizer.bin.clone(), record_path(app));
    if !auto {
        app.organizer.window = Some(Window::Working("Organizando…"));
    }
    (app.organizer).run(ctx, move || {
        Finished::Applied(apply(&plan, !auto, &*bin, &record), auto)
    });
}

fn start_undo(app: &mut App, ctx: &Context) {
    let record = record_path(app);
    if app.organizer.window.is_some() {
        app.organizer.window = Some(Window::Working("Desfazendo…"));
    }
    (app.organizer).run(ctx, move || Finished::Undone(undo(&record)));
}

const IN_BIN: &str = "As repetidas continuam na Lixeira: para trazê-las de volta, abra a Lixeira \
                      do Windows e escolha Restaurar.";

/// Takes what the background work finished, and starts an automatic run after a scan.
pub fn tick(app: &mut App, ctx: &Context) {
    let scanning = app.scanning();
    let ended = std::mem::replace(&mut app.organizer.was_scanning, scanning) && !scanning;
    let wanted = app.settings.organize_alone && !app.settings.basic;
    if ended && wanted && !app.organizer.busy() && has_new_loose(app) {
        plan_now(app, ctx, true);
    }
    let Some(rx) = &app.organizer.job else {
        return;
    };
    let finished = match rx.try_recv() {
        Ok(f) => f,
        Err(mpsc::TryRecvError::Empty) => return,
        Err(mpsc::TryRecvError::Disconnected) => {
            app.organizer.job = None;
            app.organizer.window = Some(Window::Failed("A organização parou no meio.".into()));
            return;
        }
    };
    app.organizer.job = None;
    match finished {
        Finished::Planned(plan, true) => {
            app.organizer.seen.extend(plan.loose().cloned());
            app.organizer.waiting = plan.repeats.len();
            if !plan.moves.is_empty() {
                start_apply(app, ctx, plan, true);
            }
        }
        Finished::Planned(plan, false) if plan.is_empty() => {
            app.organizer.window = None;
            app.notify("Não há músicas soltas para organizar");
        }
        Finished::Planned(plan, false) => app.organizer.window = Some(Window::Review(plan)),
        Finished::Applied(Ok(rec), auto) => {
            app.organizer.undoable = Some(true);
            app.start_scan();
            let moved = count(rec.moves.len(), "música nova foi", "músicas novas foram");
            if auto {
                app.notify(format!("{moved} para as pastas de artistas"));
            } else {
                app.organizer.waiting = 0;
                app.organizer.window = Some(Window::Done(applied(&rec), true));
            }
        }
        Finished::Applied(Err(why), auto) => {
            app.organizer.undoable = None;
            if auto {
                app.notify(format!(
                    "As músicas novas não foram organizadas. {}",
                    plain(&why)
                ));
            } else {
                app.organizer.window = Some(Window::Failed(why));
            }
        }
        Finished::Undone(result) => {
            app.organizer.undoable = Some(false);
            let text = match result {
                Ok(undone) => {
                    app.start_scan();
                    let mut text = count(
                        undone.back.len(),
                        "música voltou para onde estava.",
                        "músicas voltaram para onde estavam.",
                    );
                    if undone.stuck > 0 {
                        text += &format!(" {} não.", count(undone.stuck, "ficou", "ficaram"));
                    }
                    app.organizer.seen.extend(undone.back);
                    format!("{text} {IN_BIN}")
                }
                Err(why) => why,
            };
            match app.organizer.window {
                Some(_) => app.organizer.window = Some(Window::Done(text, false)),
                None => app.notify(text),
            }
        }
    }
    ctx.request_repaint();
}

/// Loose files in the library that no automatic run has seen yet.
fn has_new_loose(app: &App) -> bool {
    let roots = &app.settings.folders;
    let seen = &app.organizer.seen;
    (app.lib.files().iter())
        .filter_map(|t| t.id.path())
        .any(|p| p.parent().is_some_and(|d| roots.iter().any(|r| r == d)) && !seen.contains(p))
}

fn applied(rec: &Record) -> String {
    let mut text = count(
        rec.moves.len(),
        "música foi para a pasta do artista",
        "músicas foram para pastas de artistas",
    );
    if !rec.recycled.is_empty() {
        let bin = count(
            rec.recycled.len(),
            "repetida foi para a Lixeira",
            "repetidas foram para a Lixeira",
        );
        text = format!("{text}, {bin}");
    }
    text + "."
}

/// "12 vão para pastas de artistas, 3 repetidas vão para a Lixeira".
pub fn summary(plan: &Plan) -> String {
    let parts = [
        (
            plan.moves.len(),
            "vai para a pasta do artista",
            "vão para pastas de artistas",
        ),
        (
            plan.repeats.len(),
            "repetida vai para a Lixeira",
            "repetidas vão para a Lixeira",
        ),
        (plan.left.len(), "fica onde está", "ficam onde estão"),
    ];
    (parts.into_iter())
        .filter(|p| p.0 > 0)
        .map(|(n, one, many)| count(n, one, many))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The moves by artist, then album, with the new file names.
fn by_artist(plan: &Plan) -> Vec<(String, Albums)> {
    let mut artists: BTreeMap<(String, String), Albums> = BTreeMap::new();
    for m in &plan.moves {
        let album_dir = m.to.parent().unwrap_or(&m.to);
        let album = name_of(album_dir);
        let artist = name_of(album_dir.parent().unwrap_or(album_dir));
        (artists.entry((fold(&artist), artist)).or_default())
            .entry(album)
            .or_default()
            .push(name_of(&m.to));
    }
    (artists.into_iter())
        .map(|((_, artist), albums)| (artist, albums))
        .collect()
}

/// Album folders and the file names in each.
type Albums = BTreeMap<String, Vec<String>>;

/// Where a file is, from its music folder on.
fn within(roots: &[PathBuf], path: &Path) -> String {
    let rest = roots.iter().find_map(|r| path.strip_prefix(r).ok());
    rest.unwrap_or(path).display().to_string()
}

/// The review window, and what it shows while working and after.
pub fn window(app: &mut App, ctx: &Context) {
    let Some(shown) = app.organizer.window.take() else {
        return;
    };
    let width = (ctx.content_rect().width() - 96.0).clamp(300.0, 560.0);
    let height = (ctx.content_rect().height() - 300.0).clamp(120.0, 440.0);
    let mut keep = true;
    let mut chose = None;
    let modal = egui::Modal::new(Id::unique("organize")).show(ctx, |ui| {
        ui.set_width(width);
        ui.label(RichText::new("Organizar músicas novas").font(serif(22.0)));
        ui.add_space(6.0);
        match &shown {
            Window::Working(what) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0).color(theme().accent));
                    ui.label(RichText::new(*what).color(theme().muted));
                });
            }
            Window::Review(plan) => {
                ui.label(RichText::new(summary(plan)).font(bold(15.0)));
                ui.add_space(8.0);
                ScrollArea::vertical()
                    .max_height(height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| review_list(ui, plan));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let some = !plan.moves.is_empty() || !plan.repeats.is_empty();
                    let go = ui.add_enabled_ui(some, |ui| primary_button(ui, "", "Organizar"));
                    if go.inner.clicked() {
                        chose = Some(true);
                    }
                    if secondary_button(ui, "", "Cancelar").clicked() {
                        keep = false;
                    }
                });
            }
            Window::Done(text, undo) => {
                ui.add(Label::new(text.as_str()).wrap());
                if *undo {
                    note(
                        ui,
                        "Desfazer põe as músicas de volta onde estavam. As repetidas ficam na \
                         Lixeira: para trazê-las de volta, abra a Lixeira do Windows e escolha \
                         Restaurar.",
                    );
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if primary_button(ui, "", "Fechar").clicked() {
                        keep = false;
                    }
                    if *undo && secondary_button(ui, "", "Desfazer").clicked() {
                        chose = Some(false);
                    }
                });
            }
            Window::Failed(why) => {
                ui.add(Label::new(plain(why)).wrap());
                ui.add_space(10.0);
                keep = !secondary_button(ui, "", "Fechar").clicked();
            }
        }
    });
    let working = matches!(shown, Window::Working(_));
    match chose {
        Some(true) => {
            if let Window::Review(plan) = shown {
                start_apply(app, ctx, plan, false);
            }
        }
        Some(false) => {
            app.organizer.window = Some(shown);
            start_undo(app, ctx);
        }
        None if keep && (working || !modal.should_close()) => app.organizer.window = Some(shown),
        None => {}
    }
}

/// The interface's fonts have no full-width "？" and "：": their look-alikes are shown instead.
fn plain(text: &str) -> String {
    text.replace('？', "?").replace('：', ":")
}

fn review_list(ui: &mut Ui, plan: &Plan) {
    ui.spacing_mut().item_spacing.y = 3.0;
    for (artist, albums) in by_artist(plan) {
        ui.label(RichText::new(plain(&artist)).font(bold(14.0)));
        for (album, files) in albums {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(
                    RichText::new(icon::ALBUM)
                        .font(glyph(12.0))
                        .color(theme().muted),
                );
                ui.label(RichText::new(plain(&album)).color(theme().muted));
            });
            for file in files {
                ui.horizontal(|ui| {
                    ui.add_space(32.0);
                    ui.add(Label::new(plain(&file)).truncate());
                });
            }
        }
        ui.add_space(6.0);
    }
    if !plan.repeats.is_empty() {
        ui.add_space(6.0);
        ui.label(RichText::new("Repetidas").font(bold(14.0)));
        note(
            ui,
            "Já estão na biblioteca. Da Lixeira, podem ser restauradas.",
        );
        for r in &plan.repeats {
            ui.add(Label::new(plain(&name_of(&r.file))).truncate());
            let same = plain(&format!("Igual a {}", within(&plan.roots, &r.copy_of)));
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.add(Label::new(RichText::new(same).color(theme().muted)).truncate());
            });
        }
    }
    if !plan.left.is_empty() {
        ui.add_space(10.0);
        ui.label(RichText::new("Ficam onde estão").font(bold(14.0)));
        for (file, why) in &plan.left {
            ui.add(Label::new(plain(&name_of(file))).truncate());
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(RichText::new(*why).color(theme().muted));
            });
        }
    }
}

/// The section of the settings page.
pub fn settings(app: &mut App, ui: &mut Ui) {
    ui.add_space(24.0);
    ui.label(RichText::new("Organizar músicas novas").font(bold(16.0)));
    note(
        ui,
        "Músicas soltas direto numa pasta de música vão para Artista\\Álbum\\Artista - Título. \
         As repetidas vão para a Lixeira só depois que você confirmar.",
    );
    ui.add_space(4.0);
    if app.organizer.undoable.is_none() {
        app.organizer.undoable = Some(record_path(app).exists());
    }
    let ctx = ui.ctx().clone();
    ui.horizontal(|ui| {
        if app.organizer.busy() {
            ui.add(egui::Spinner::new().size(12.0).color(theme().muted));
            ui.label("Organizando…");
            return;
        }
        let ready = !app.settings.folders.is_empty();
        let now = ui.add_enabled_ui(ready, |ui| {
            secondary_button(ui, icon::FOLDER, "Organizar agora")
        });
        if now.inner.clicked() {
            plan_now(app, &ctx, false);
        }
        if app.organizer.undoable == Some(true)
            && secondary_button(ui, "", "Desfazer a última organização").clicked()
        {
            start_undo(app, &ctx);
        }
    });
    let mut on = app.settings.organize_alone;
    if ui
        .checkbox(&mut on, "Organizar sozinho quando aparecerem músicas novas")
        .clicked()
    {
        app.settings.organize_alone = on;
        app.changed();
    }
    note(ui, "Assim, as repetidas ficam onde estão até você revisar.");
    if app.organizer.waiting > 0 {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let text = count(
                app.organizer.waiting,
                "repetida esperando revisão",
                "repetidas esperando revisão",
            );
            ui.label(RichText::new(text).font(bold(14.0)));
            if secondary_button(ui, "", "Revisar").clicked() {
                plan_now(app, &ctx, false);
            }
        });
    }
    if app.organizer.busy() {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::decode::tests::{noise, temp, write_wav};
    use crate::source::TrackId;
    use lofty::config::WriteOptions;
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};
    use std::sync::Mutex;

    /// A tagged WAV of about `seconds`, its frames told apart by `seed`.
    pub fn song(path: &Path, tags: &[(ItemKey, &str)], seconds: f64, seed: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let frames = (seconds * 8000.0) as usize;
        let mut samples = noise(2 * frames + seed, 16);
        samples.drain(..seed);
        write_wav(path, &samples, 8000, 2, 16);
        let mut tag = Tag::new(TagType::Id3v2);
        for (key, value) in tags {
            tag.insert_text(*key, value.to_string());
        }
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }

    fn tags<'a>(artist: &'a str, album: &'a str, title: &'a str) -> Vec<(ItemKey, &'a str)> {
        vec![
            (ItemKey::TrackArtist, artist),
            (ItemKey::AlbumTitle, album),
            (ItemKey::TrackTitle, title),
        ]
    }

    fn track(path: &str, album_artist: &str, artist: &str, album: &str, title: &str) -> Track {
        Track {
            id: TrackId::new(path),
            album_artist: album_artist.into(),
            artist: artist.into(),
            album: album.into(),
            title: title.into(),
            seconds: 200.0,
            ..Default::default()
        }
    }

    fn root(path: &str, folders: &[(&str, &[&str])]) -> Root {
        let mut root = Root {
            path: PathBuf::from(path),
            ..Default::default()
        };
        for (artist, albums) in folders {
            for album in *albums {
                (root.albums).insert((artist_key(artist), fold(album)), album.to_string());
            }
            root.artists.insert(artist_key(artist), artist.to_string());
        }
        root
    }

    fn targets(plan: &Plan) -> Vec<String> {
        (plan.moves.iter())
            .map(|m| m.to.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn names_are_cleaned_for_windows() {
        assert_eq!(clean("Why? Because: yes"), "Why？ Because： yes");
        assert_eq!(clean("a<b>c\"d/e\\f|g*h"), "a_b_c_d_e_f_g_h");
        assert_eq!(clean("  Fim...  "), "Fim");
        assert_eq!(clean("tab\there"), "tab_here");
        assert_eq!(clean("CON"), "_CON");
        assert_eq!(clean("nul.flac"), "_nul.flac");
        assert_eq!(clean("com7"), "_com7");
        assert_eq!(clean("Console"), "Console");
        assert_eq!(clean(".."), "_");
    }

    #[test]
    fn the_main_artist_keeps_comma_names_and_existing_spellings() {
        let roots = [root(
            "C:/m",
            &[
                ("Beyoncé", &["Lemonade"]),
                ("Ryu, the Runner", &["X"]),
                ("Tyler, The Creator", &["Flower Boy"]),
            ],
        )];
        let own = |artist: &str, album: &str| {
            let path = format!("C:/m/{artist}/{album}/{artist} - A.flac");
            track(&path, artist, artist, album, "A")
        };
        let known = vec![
            own("Beyoncé", "Lemonade"),
            own("Ryu, the Runner", "X"),
            own("Tyler, The Creator", "Flower Boy"),
        ];
        let loose = vec![
            track(
                "C:/m/1.flac",
                "",
                "Tyler, The Creator",
                "Igor",
                "Earfquake?",
            ),
            track("C:/m/2.flac", "", "Ryu, the Runner, Bia", "Novo", "B"),
            track("C:/m/3.flac", "BEYONCE", "BEYONCE", "lemonade", "Sorry"),
            track("C:/m/4.flac", "", "Caio, Bia; Duda", "Duo", "C: parte"),
        ];
        let plan = make_plan(&roots, known, loose, &|_| false);
        assert_eq!(
            targets(&plan),
            [
                "C:/m/Beyoncé/Lemonade/Beyoncé - Sorry.flac",
                "C:/m/Caio/Duo/Caio - C： parte.flac",
                "C:/m/Ryu, the Runner/Novo/Ryu, the Runner - B.flac",
                "C:/m/Tyler, The Creator/Igor/Tyler, The Creator - Earfquake？.flac",
            ]
        );
    }

    #[test]
    fn an_album_of_several_artists_goes_to_the_one_on_every_track_with_a_folder() {
        let roots = [root("C:/m", &[("Ana", &["Junto"])])];
        let known = vec![track(
            "C:/m/Ana/Junto/Ana - Um.flac",
            "Ana",
            "Ana",
            "Junto",
            "Um",
        )];
        let loose = vec![
            track("C:/m/1.flac", "Bia", "Bia, Ana", "Junto", "Dois"),
            // Nobody is on both of these, so they stay apart.
            track("C:/m/2.flac", "Caio", "Caio", "Sozinho", "A"),
            track("C:/m/3.flac", "Duda", "Duda", "Sozinho", "B"),
        ];
        let plan = make_plan(&roots, known, loose, &|_| false);
        assert_eq!(
            targets(&plan),
            [
                "C:/m/Ana/Junto/Ana - Dois.flac",
                "C:/m/Caio/Sozinho/Caio - A.flac",
                "C:/m/Duda/Sozinho/Duda - B.flac",
            ]
        );
    }

    #[test]
    fn a_loose_copy_of_a_library_song_is_a_repeat() {
        let roots = [root("C:/m", &[("Ana", &["Disco"])])];
        let known = vec![track(
            "C:/m/Ana/Disco/Ana - Canção.flac",
            "Ana",
            "Ana",
            "Disco",
            "Canção",
        )];
        let mut close = track("C:/m/1.flac", "ANA", "ANA", "disco", "cancao");
        close.seconds = 201.5;
        let mut longer = track("C:/m/2.flac", "Ana", "Ana", "Disco", "Canção");
        longer.seconds = 230.0;
        let other = track("C:/m/3.flac", "Bia", "Bia", "Disco", "Canção");
        let plan = make_plan(&roots, known, vec![close, longer, other], &|_| false);
        assert_eq!(plan.repeats.len(), 1);
        assert_eq!(plan.repeats[0].file, Path::new("C:/m/1.flac"));
        assert_eq!(
            plan.repeats[0].copy_of,
            Path::new("C:/m/Ana/Disco/Ana - Canção.flac")
        );
        assert_eq!(
            targets(&plan),
            [
                "C:/m/Ana/Disco/Ana - Canção.flac",
                "C:/m/Bia/Disco/Bia - Canção.flac"
            ]
        );
    }

    /// A music folder with one song in place and loose ones: a new one, a repeat, one whose name
    /// is taken, one without tags and one that is not music.
    pub fn library(name: &str) -> PathBuf {
        let music = temp(name);
        let _ = std::fs::remove_dir_all(&music);
        song(
            &music.join("Ana/Disco/Ana - Um.wav"),
            &tags("Ana", "Disco", "Um"),
            1.0,
            0,
        );
        song(
            &music.join("01 x.wav"),
            &tags("ana", "disco", "Dois?"),
            1.5,
            1,
        );
        song(&music.join("02 y.wav"), &tags("Ana", "Disco", "Um"), 1.2, 2);
        song(
            &music.join("03 z.wav"),
            &tags("Ana", "Disco", "Dois?"),
            0.5,
            3,
        );
        song(&music.join("04.wav"), &[], 0.5, 4);
        std::fs::write(music.join("capa.jpg"), b"jpg").unwrap();
        music
    }

    fn known(music: &Path) -> Vec<Arc<Track>> {
        let (tx, rx) = mpsc::channel();
        library::scan(&[music.to_path_buf()], vec![], 1, &tx);
        match rx.try_iter().last() {
            Some(library::ScanEvent::Done { tracks, .. }) => {
                tracks.into_iter().map(Arc::new).collect()
            }
            _ => panic!("the scan did not finish"),
        }
    }

    #[test]
    fn a_plan_for_a_folder_moves_new_songs_and_numbers_clashes() {
        let music = library("organize-plan");
        let plan = find(std::slice::from_ref(&music), known(&music));
        let names: Vec<_> = plan
            .moves
            .iter()
            .map(|m| (name_of(&m.from), m.to.clone()))
            .collect();
        let dir = music.join("Ana").join("Disco");
        assert_eq!(
            names,
            [
                ("01 x.wav".to_string(), dir.join("Ana - Dois？.wav")),
                ("03 z.wav".to_string(), dir.join("Ana - Dois？ (2).wav")),
            ]
        );
        assert_eq!(plan.repeats.len(), 1);
        assert_eq!(plan.repeats[0].file, music.join("02 y.wav"));
        assert_eq!(plan.left, [(music.join("04.wav"), NO_TAGS)]);
        assert_eq!(
            summary(&plan),
            "2 vão para pastas de artistas, 1 repetida vai para a Lixeira, 1 fica onde está"
        );
    }

    /// Puts the files in a folder of its own instead of the Recycle Bin.
    pub struct FakeBin(pub PathBuf, pub Mutex<usize>);

    impl Bin for FakeBin {
        fn recycle(&self, files: &[PathBuf]) -> io::Result<()> {
            std::fs::create_dir_all(&self.0)?;
            for f in files {
                std::fs::rename(f, self.0.join(f.file_name().unwrap()))?;
            }
            *self.1.lock().unwrap() += files.len();
            Ok(())
        }
    }

    struct BrokenBin;

    impl Bin for BrokenBin {
        fn recycle(&self, _: &[PathBuf]) -> io::Result<()> {
            Err(io::Error::other("no"))
        }
    }

    fn everything(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = walkdir::WalkDir::new(dir)
            .into_iter()
            .flatten()
            .map(|e| {
                e.path()
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        all.sort();
        all
    }

    #[test]
    fn organizing_and_undoing_put_everything_back() {
        let music = library("organize-apply");
        let before = everything(&music);
        let plan = find(std::slice::from_ref(&music), known(&music));
        let record = temp("organize-apply-record.json");
        let bin = FakeBin(temp("organize-apply-bin"), Mutex::new(0));
        let rec = apply(&plan, true, &bin, &record).unwrap();
        assert_eq!(
            (rec.moves.len(), rec.recycled.len(), *bin.1.lock().unwrap()),
            (2, 1, 1)
        );
        assert!(music.join("Ana/Disco/Ana - Dois？ (2).wav").is_file());
        assert!(!music.join("01 x.wav").exists() && !music.join("02 y.wav").exists());
        assert_eq!(load(&record).unwrap(), rec);

        let undone = undo(&record).unwrap();
        assert_eq!((undone.back.len(), undone.stuck), (2, 0));
        let mut expected = before;
        expected.retain(|p| p != "02 y.wav");
        assert_eq!(everything(&music), expected);
        assert!(!record.exists());
    }

    #[test]
    fn a_failure_puts_back_what_was_moved() {
        let music = library("organize-fail");
        let plan = find(std::slice::from_ref(&music), known(&music));
        let before = everything(&music);
        let record = temp("organize-fail-record.json");
        // The second file changes after the review.
        std::fs::OpenOptions::new()
            .append(true)
            .open(music.join("03 z.wav"))
            .and_then(|mut f| io::Write::write_all(&mut f, b"x"))
            .unwrap();
        let why = apply(&plan, true, &BrokenBin, &record).unwrap_err();
        assert_eq!(why, "Nada foi mudado: “03 z.wav” mudou desde a revisão.");
        assert_eq!(everything(&music), before);
        assert!(!record.exists());

        // A Recycle Bin that fails undoes the moves too.
        let plan = find(std::slice::from_ref(&music), known(&music));
        let why = apply(&plan, true, &BrokenBin, &record).unwrap_err();
        assert!(why.starts_with("Nada foi mudado: as repetidas"), "{why}");
        assert_eq!(everything(&music), before);
        // Without recycling, the repeats are left alone.
        let rec = apply(&plan, false, &BrokenBin, &record).unwrap();
        assert!(rec.recycled.is_empty() && music.join("02 y.wav").is_file());
    }

    #[test]
    fn nothing_outside_the_music_folder_is_touched() {
        let music = temp("organize-junction");
        let away = temp("organize-junction-away");
        for dir in [&music, &away] {
            let _ = std::fs::remove_dir_all(dir);
            std::fs::create_dir_all(dir).unwrap();
        }
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(music.join("Ana"))
            .arg(&away)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        song(&music.join("1.wav"), &tags("Ana", "Disco", "Um"), 0.5, 0);
        let plan = find(std::slice::from_ref(&music), vec![]);
        assert!(plan.moves.is_empty());
        assert_eq!(plan.left, [(music.join("1.wav"), LINK)]);

        // A plan made by hand that goes through the junction, or starts outside, is refused.
        let meta = std::fs::metadata(music.join("1.wav")).unwrap();
        let (size, modified) = (meta.len(), seconds(&meta));
        let record = temp("organize-junction-record.json");
        for (from, to) in [
            (music.join("1.wav"), music.join("Ana/Disco/Ana - Um.wav")),
            (away.join("1.wav"), music.join("Bia/Bia - Um.wav")),
        ] {
            let bad = Plan {
                roots: vec![music.clone()],
                moves: vec![Move {
                    from,
                    to,
                    size,
                    modified,
                }],
                ..Default::default()
            };
            assert!(apply(&bad, false, &BrokenBin, &record).is_err());
        }
        assert!(music.join("1.wav").is_file());
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
        std::fs::remove_dir(music.join("Ana")).unwrap();
    }

    #[test]
    fn a_name_that_is_taken_is_never_written_over() {
        let dir = temp("organize-taken");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), b"a").unwrap();
        std::fs::write(dir.join("b"), b"b").unwrap();
        let e = rename_new(&dir.join("a"), &dir.join("b")).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(dir.join("b")).unwrap(), b"b");
    }
}
