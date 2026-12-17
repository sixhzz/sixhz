//! The library as the folders its files are in. The phone knows where its own files are; those of
//! the PC come with the folder inside the music folders, see `remote.rs`.

use crate::library::{Library, Track, fold};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub struct Folder {
    pub name: String,
    /// The folders it is in, as the listener reads them.
    pub place: String,
    /// Inside it, by name, as indexes of [`Folders::all`].
    pub folders: Vec<usize>,
    /// The files right in it.
    pub tracks: Vec<Arc<Track>>,
    /// All the tracks, also those of the folders inside.
    pub count: usize,
}

#[derive(Default)]
pub struct Folders {
    lib: Arc<Library>,
    all: Vec<Folder>,
    /// The first folder where there is something to choose.
    pub top: usize,
}

/// The folders a track is in, from the outside in.
fn path(track: &Track) -> Vec<String> {
    let parts = |text: &str| -> Vec<String> {
        let parts = text.split(['/', '\\']).filter(|p| !p.is_empty());
        parts.map(str::to_string).collect()
    };
    let Some(file) = track.id.file() else {
        return parts(&track.folder);
    };
    let folder = file.parent().unwrap_or(file).to_string_lossy();
    if let Some(inside) = folder.strip_prefix("/storage/emulated/0") {
        return [vec!["Celular".to_string()], parts(inside)].concat();
    }
    let mut all = parts(&folder);
    if folder.starts_with("/storage/") && all.len() > 1 {
        all.remove(0);
        all[0] = "Cartão de memória".into();
    }
    all
}

/// "2" before "10", as people count.
fn natural(name: &str) -> Vec<(String, u64)> {
    let mut parts: Vec<(String, u64)> = vec![Default::default()];
    let mut digits = false;
    for c in fold(name).chars() {
        match c.to_digit(10) {
            Some(d) => {
                let last = parts.last_mut().expect("never empty");
                last.1 = last.1.saturating_mul(10).saturating_add(u64::from(d));
                digits = true;
            }
            None => {
                if digits {
                    parts.push((String::new(), 0));
                    digits = false;
                }
                parts.last_mut().expect("never empty").0.push(c);
            }
        }
    }
    parts
}

impl Folders {
    pub fn new(lib: Arc<Library>) -> Folders {
        let mut all = vec![Folder::default()];
        let mut known: HashMap<(usize, String), usize> = HashMap::new();
        for track in lib.everything() {
            let mut at = 0;
            all[0].count += 1;
            for name in path(&track) {
                let next = *known.entry((at, name.clone())).or_insert_with(|| {
                    let place = match &*all[at].name {
                        "" => String::new(),
                        parent if all[at].place.is_empty() => parent.to_string(),
                        parent => format!("{} › {parent}", all[at].place),
                    };
                    all.push(Folder {
                        name,
                        place,
                        ..Default::default()
                    });
                    let new = all.len() - 1;
                    all[at].folders.push(new);
                    new
                });
                at = next;
                all[at].count += 1;
            }
            all[at].tracks.push(track);
        }
        let names: Vec<Vec<(String, u64)>> = all.iter().map(|f| natural(&f.name)).collect();
        for folder in &mut all {
            folder.folders.sort_by(|a, b| names[*a].cmp(&names[*b]));
            // By the name of the file, as in a file manager; those of the PC come without it.
            folder.tracks.sort_by_cached_key(|t| {
                let file = t.id.file().and_then(|p| p.file_name());
                let file = file.map(|f| f.to_string_lossy().into_owned());
                let album = if file.is_some() { "" } else { &*t.album };
                let place = if file.is_some() {
                    (0, 0)
                } else {
                    (t.disc, t.number)
                };
                (
                    fold(album),
                    place,
                    natural(file.as_ref().unwrap_or(&t.title)),
                )
            });
        }
        let mut top = 0;
        while let ([only], true) = (&*all[top].folders, all[top].tracks.is_empty()) {
            top = *only;
        }
        Folders { lib, all, top }
    }

    pub fn is_of(&self, lib: &Arc<Library>) -> bool {
        Arc::ptr_eq(&self.lib, lib) && !self.all.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&Folder> {
        self.all.get(i)
    }

    /// Everything in a folder: the folders inside first, as they are listed, then its own files.
    pub fn tracks(&self, i: usize) -> Vec<Arc<Track>> {
        let mut tracks = Vec::new();
        self.collect(i, &mut tracks);
        tracks
    }

    fn collect(&self, i: usize, into: &mut Vec<Arc<Track>>) {
        if let Some(folder) = self.all.get(i) {
            for &inside in &folder.folders {
                self.collect(inside, into);
            }
            into.extend(folder.tracks.iter().cloned());
        }
    }
}
