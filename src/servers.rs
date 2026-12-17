//! The music servers of the listener: Subsonic and Navidrome, Jellyfin, WebDAV and, on the phone,
//! network folders. Their tracks join the library, are read as they play, and the list of them is
//! kept for when the server is away. Passwords go to `vault.rs`, never to a file. How each kind of
//! server is spoken to is in `reach.rs`.

use crate::blocks::{BlockFile, PLAY, TAGS};
use crate::library::{self, Track};
use crate::reach::{self, AGAIN, SILENT, plays, quality};
use crate::source::{Media, MusicSource, SERVER, TrackId};
use crate::{files, vault};
use anyhow::{Result, anyhow, bail};
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{Relaxed, SeqCst};
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use symphonia::core::io::MediaSource;

const FILE: &str = "servers.json";
/// Read again at the start of the app when the list is older than this, in seconds.
const OLD: u64 = 6 * 3600;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Subsonic,
    Jellyfin,
    WebDav,
    Smb,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Subsonic, Kind::Jellyfin, Kind::WebDav, Kind::Smb];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Subsonic => "Navidrome / Subsonic",
            Kind::Jellyfin => "Jellyfin",
            Kind::WebDav => "WebDAV",
            Kind::Smb => "Pasta de rede (SMB)",
        }
    }

    /// An address to show in the empty field.
    pub fn example(self) -> &'static str {
        match self {
            Kind::Subsonic => "http://192.168.0.10:4533",
            Kind::Jellyfin => "http://192.168.0.10:8096",
            Kind::WebDav => "https://nuvem.com/dav/Musicas",
            Kind::Smb => "192.168.0.10/Musicas",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    /// Made of the rest, so that it is the same on every device and when it is added again.
    pub id: String,
    pub kind: Kind,
    pub address: String,
    pub user: String,
}

impl Server {
    pub fn new(kind: Kind, address: &str, user: &str) -> Result<Server> {
        let (address, user) = (clean(kind, address)?, user.trim().to_string());
        let all = format!("{kind:?}|{address}|{user}");
        let id = format!("{:x}", md5::compute(all))[..8].to_string();
        Ok(Server {
            id,
            kind,
            address,
            user,
        })
    }

    /// The address without what everyone knows.
    pub fn label(&self) -> String {
        let bare = (self.address.split_once("://")).map_or(&*self.address, |a| a.1);
        bare.to_string()
    }

    /// The password would travel in the clear, and farther than the house.
    pub fn is_exposed(&self) -> bool {
        let Some(rest) = self.address.strip_prefix("http://") else {
            return false;
        };
        let host = rest.split(['/', ':']).next().unwrap_or_default();
        let near = ["192.168.", "10.", "127.", "169.254.", "100."];
        let private = near.iter().any(|n| host.starts_with(n))
            || (host.strip_prefix("172."))
                .and_then(|r| r.split('.').next()?.parse::<u8>().ok())
                .is_some_and(|n| (16..32).contains(&n));
        !private && host.contains('.') && !host.ends_with(".local")
    }

    fn secret(&self) -> String {
        format!("server-{}", self.id)
    }

    pub fn track(&self, file: &str) -> TrackId {
        TrackId::new(format!("{SERVER}{}:{file}", self.id))
    }
}

fn clean(kind: Kind, address: &str) -> Result<String> {
    let address = address.trim().replace('\\', "/");
    let address = address.trim_end_matches('/');
    if kind == Kind::Smb {
        let path = address.strip_prefix("smb:").unwrap_or(address);
        let path = path.trim_start_matches('/');
        if path.split('/').filter(|p| !p.is_empty()).count() < 2 {
            bail!("Escreva o computador e a pasta, como 192.168.0.10/Musicas");
        }
        return Ok(path.to_string());
    }
    let whole = match address.split_once("://") {
        Some(("http" | "https", _)) => address.to_string(),
        Some(_) => bail!("O endereço precisa começar com http:// ou https://"),
        None => format!("http://{address}"),
    };
    let host = whole.split("://").nth(1).unwrap_or_default();
    let host = host.split('/').next().unwrap_or_default();
    if host.is_empty() || host.contains(char::is_whitespace) {
        bail!("Confira o endereço do servidor");
    }
    Ok(whole.replace(' ', "%20"))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub track: Track,
    /// What the server calls its cover, empty when it is in the file.
    pub cover: String,
    pub ext: String,
}

/// One kind of server.
pub trait Reach: Send + Sync {
    /// Every track. `known` is what was there the last time.
    fn list(&self, known: &[Entry], said: &dyn Fn(usize)) -> Result<Vec<Entry>>;
    fn open(&self, file: &str, size: u64, ext: &str) -> Result<Box<dyn MediaSource>>;
    fn cover(&self, file: &str, size: u64, cover: &str) -> Option<Vec<u8>>;
}

/// Something in a folder of a server.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub modified: u64,
}

/// A server that only has files in folders. Paths are from the folder of the listener on, with `/`.
pub trait Tree: Send + Sync {
    fn list(&self, folder: &str) -> Result<Vec<Item>>;
    fn open(&self, path: &str, size: u64, block: usize) -> Result<BlockFile>;
}

/// The library of a server of files, from their tags.
pub struct Files {
    pub server: Server,
    pub tree: Box<dyn Tree>,
}

fn ext_of(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(String::new(), |n| n.1.to_lowercase())
}

/// The name of an image that is the cover of its folder.
fn is_cover(name: &str) -> bool {
    let name = name.to_lowercase();
    let (stem, ext) = name.rsplit_once('.').unwrap_or_default();
    ["cover", "folder", "front", "album", "capa"].contains(&stem)
        && ["jpg", "jpeg", "png", "webp"].contains(&ext)
}

impl Files {
    /// Every file with music, with the image of its folder.
    fn walk(&self) -> Result<Vec<(String, Item, String)>> {
        let (mut left, mut found) = (vec![(String::new(), 0)], Vec::new());
        while let Some((folder, depth)) = left.pop() {
            let items = match self.tree.list(&folder) {
                Ok(items) => items,
                // One folder that is closed to the listener does not hide the others.
                Err(e) if !folder.is_empty() && e.to_string() != SILENT => continue,
                Err(e) => return Err(e),
            };
            let whole = |name: &str| match folder.as_str() {
                "" => name.to_string(),
                folder => format!("{folder}/{name}"),
            };
            let image = items.iter().find(|i| !i.folder && is_cover(&i.name));
            let image = image.map_or(String::new(), |i| whole(&i.name));
            for item in items.into_iter().filter(|i| !i.name.starts_with('.')) {
                let path = whole(&item.name);
                if item.folder {
                    if depth < 24 {
                        left.push((path, depth + 1));
                    }
                } else if item.size > 0 && plays(&ext_of(&item.name)) {
                    found.push((path, item, image.clone()));
                }
            }
        }
        Ok(found)
    }

    fn read(&self, path: &str, item: &Item, image: &str) -> Entry {
        let stem = (item.name.rsplit_once('.')).map_or(&*item.name, |n| n.0);
        let ext = ext_of(&item.name);
        let folder = path.rsplit_once('/').map_or("", |p| p.0);
        let said = || {
            let mut file = self.tree.open(path, item.size, TAGS).ok()?;
            library::guarded(|| Ok(describe(&mut file, &ext, stem).ok()))
                .ok()
                .flatten()
        };
        let said = said();
        // What failed is read again next time.
        let modified = if said.is_some() { item.modified } else { 0 };
        let mut track = said.unwrap_or_else(|| {
            let mut track = Track {
                title: stem.into(),
                artist: "Artista desconhecido".into(),
                album_artist: "Artista desconhecido".into(),
                album: folder.rsplit('/').next().unwrap_or_default().into(),
                disc: 1,
                ..Default::default()
            };
            quality(&mut track, &ext, 0, 0, 0);
            track
        });
        track.id = self.server.track(path);
        (track.size, track.modified, track.added) = (item.size, modified, now());
        track.folder = format!("{}/{folder}", self.server.label());
        Entry {
            track,
            cover: image.into(),
            ext,
        }
    }
}

type Tagged = (lofty::file::TaggedFile, Option<crate::dsd::Head>);

fn tagged<S: Read + Seek>(file: &mut S, ext: &str, pictures: bool) -> Result<Tagged> {
    library::allow_large_covers();
    let options = ParseOptions::new().read_cover_art(pictures);
    if matches!(ext, "dsf" | "dff") {
        let head = crate::dsd::Head::read(file)?;
        return Ok((crate::dsd::tags_in(&head, file, options)?, Some(head)));
    }
    let probe = lofty::probe::Probe::new(io::BufReader::new(file)).options(options);
    Ok((probe.guess_file_type()?.read()?, None))
}

/// What the tags of a file that is being read say.
fn describe<S: Read + Seek>(file: &mut S, ext: &str, stem: &str) -> Result<Track> {
    let (said, head) = tagged(file, ext, false)?;
    let mut track = library::describe(&said, stem);
    if let Some(head) = head {
        (track.rate, track.bits) = (head.rate, Some(1));
        (track.seconds, track.kbps) = (head.seconds(), head.kbps());
        track.codec = crate::dsd::name(head.rate);
    }
    Ok(track)
}

impl Reach for Files {
    fn list(&self, known: &[Entry], said: &dyn Fn(usize)) -> Result<Vec<Entry>> {
        let known: HashMap<&TrackId, &Entry> = known.iter().map(|e| (&e.track.id, e)).collect();
        let files = self.walk()?;
        let next = AtomicUsize::new(0);
        let found = Mutex::new(Vec::with_capacity(files.len()));
        let work = || {
            while let Some((path, item, image)) = files.get(next.fetch_add(1, Relaxed)) {
                let same = |e: &&&Entry| {
                    let was = (e.track.size, e.track.modified);
                    was == (item.size, item.modified) && item.modified > 0
                };
                let entry = match known.get(&self.server.track(path)).filter(same) {
                    Some(old) => Entry {
                        cover: image.clone(),
                        ..Entry::clone(old)
                    },
                    None => self.read(path, item, image),
                };
                lock(&found).push(entry);
            }
        };
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4).map(|_| scope.spawn(work)).collect();
            while !threads.iter().all(|t| t.is_finished()) {
                said(lock(&found).len());
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
        for e in &mut found {
            if let Some(old) = known.get(&e.track.id) {
                e.track.added = old.track.added;
            }
        }
        found.sort_by(|a, b| a.track.id.cmp(&b.track.id));
        Ok(found)
    }

    fn open(&self, file: &str, size: u64, _: &str) -> Result<Box<dyn MediaSource>> {
        Ok(Box::new(self.tree.open(file, size, PLAY)?))
    }

    fn cover(&self, file: &str, size: u64, cover: &str) -> Option<Vec<u8>> {
        let inside = || {
            let mut open = self.tree.open(file, size, PLAY).ok()?;
            let said = library::guarded(|| Ok(tagged(&mut open, &ext_of(file), true).ok()));
            let (said, _) = said.ok()??;
            let mut all = said.tags().iter().flat_map(|t| t.pictures());
            all.next().map(|p| p.data().to_vec())
        };
        let beside = || {
            let (folder, name) = cover.rsplit_once('/').unwrap_or(("", cover));
            let items = self.tree.list(folder).ok()?;
            let item = items.iter().find(|i| i.name == name && i.size < 32 << 20)?;
            let mut bytes = Vec::new();
            let mut open = self.tree.open(cover, item.size, PLAY).ok()?;
            open.read_to_end(&mut bytes).ok()?;
            Some(bytes)
        };
        inside().or_else(|| if cover.is_empty() { None } else { beside() })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Held {
    server: Server,
    entries: Vec<Entry>,
    /// When the list was read, in Unix seconds.
    read: u64,
}

/// How a server is, for the screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Ready(usize),
    Reading(usize),
    /// Its tracks stay, as they were.
    Failed(String),
}

/// The cover, the kind of file and the size.
type Known = (String, String, u64);

#[derive(Clone)]
struct Place {
    reach: Option<Arc<dyn Reach>>,
    tracks: Arc<HashMap<String, Known>>,
}

#[derive(Default)]
struct State {
    dir: PathBuf,
    held: Mutex<Vec<Held>>,
    places: Mutex<HashMap<String, Place>>,
    status: Mutex<HashMap<String, Status>>,
    /// Whether a server is being added, or why that failed.
    adding: Mutex<Option<Result<(), String>>>,
    version: AtomicU64,
    wake: Option<Box<dyn Fn() + Send + Sync>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

/// The servers, for the screens and, as a [`MusicSource`], for the player.
#[derive(Clone, Default)]
pub struct Servers(Arc<State>);

impl Servers {
    pub fn open(dir: &Path, wake: impl Fn() + Send + Sync + 'static) -> Servers {
        let (held, _) = files::load_at::<Vec<Held>>(dir, FILE);
        let servers = Servers(Arc::new(State {
            dir: dir.into(),
            wake: Some(Box::new(wake)),
            ..State::default()
        }));
        for h in held {
            servers.put(h, None);
        }
        servers
    }

    /// Reads again the lists that are old.
    pub fn freshen(&self) {
        let old: Vec<String> = (lock(&self.0.held).iter())
            .filter(|h| h.read + OLD < now())
            .map(|h| h.server.id.clone())
            .collect();
        old.iter().for_each(|id| self.refresh(id));
    }

    fn put(&self, held: Held, reach: Option<Arc<dyn Reach>>) {
        let (server, count) = (held.server.clone(), held.entries.len());
        let start = server.track("").as_str().len();
        let tracks = held.entries.iter().map(|e| {
            let file = e.track.id.as_str()[start..].to_string();
            (file, (e.cover.clone(), e.ext.clone(), e.track.size))
        });
        let tracks = Arc::new(tracks.collect());
        let mut places = lock(&self.0.places);
        let before = places.get(&server.id).and_then(|p| p.reach.clone());
        let reach = reach.or(before);
        places.insert(server.id.clone(), Place { reach, tracks });
        drop(places);
        lock(&self.0.status).insert(server.id.clone(), Status::Ready(count));
        let mut all = lock(&self.0.held);
        match all.iter_mut().find(|h| h.server.id == server.id) {
            Some(h) => *h = held,
            None => all.push(held),
        }
        drop(all);
        self.0.version.fetch_add(1, SeqCst);
        self.wake();
    }

    fn wake(&self) {
        if let Some(wake) = &self.0.wake {
            wake();
        }
    }

    fn save(&self) {
        let all = lock(&self.0.held);
        let bytes = serde_json::to_vec(&*all).unwrap_or_default();
        if let Err(e) = files::replace(&self.0.dir.join(FILE), &bytes) {
            crate::log::write(&format!("the list of the servers was not saved: {e}"));
        }
    }

    /// Changes with the tracks.
    pub fn version(&self) -> u64 {
        self.0.version.load(SeqCst)
    }

    pub fn tracks(&self) -> Vec<Track> {
        let all = lock(&self.0.held);
        let entries = all.iter().flat_map(|h| &h.entries);
        entries.map(|e| e.track.clone()).collect()
    }

    pub fn list(&self) -> Vec<(Server, Status)> {
        let status = lock(&self.0.status).clone();
        let all = lock(&self.0.held);
        let of = |s: &Server| status.get(&s.id).cloned().unwrap_or(Status::Ready(0));
        (all.iter())
            .map(|h| (h.server.clone(), of(&h.server)))
            .collect()
    }

    /// `Ok` while a server is being added, and the reason after it failed.
    pub fn adding(&self) -> Option<Result<(), String>> {
        lock(&self.0.adding).clone()
    }

    /// Signs in, reads what the server has, and keeps it only when both worked.
    pub fn add(&self, kind: Kind, address: &str, user: &str, password: String) {
        let mut adding = lock(&self.0.adding);
        if matches!(*adding, Some(Ok(()))) {
            return;
        }
        let server = match Server::new(kind, address, user) {
            Ok(server) => server,
            Err(e) => {
                *adding = Some(Err(e.to_string()));
                return;
            }
        };
        *adding = Some(Ok(()));
        drop(adding);
        let servers = self.clone();
        std::thread::spawn(move || {
            let result = servers.sign_in(server, password);
            *lock(&servers.0.adding) = result.err().map(|e| Err(e.to_string()));
            servers.wake();
        });
    }

    fn sign_in(&self, server: Server, password: String) -> Result<()> {
        let secret = reach::secret(&server, password)?;
        let reach = reach::new(&server, &secret)?;
        let entries = reach.list(&self.known(&server.id), &|_| {})?;
        vault::save(&server.secret(), &secret)
            .map_err(|e| anyhow!("A senha não pôde ser guardada em segurança: {e}"))?;
        let held = Held {
            server,
            entries,
            read: now(),
        };
        self.put(held, Some(reach));
        self.save();
        Ok(())
    }

    fn known(&self, id: &str) -> Vec<Entry> {
        let all = lock(&self.0.held);
        let held = all.iter().find(|h| h.server.id == id);
        held.map_or(Vec::new(), |h| h.entries.clone())
    }

    fn server(&self, id: &str) -> Option<Server> {
        let all = lock(&self.0.held);
        let held = all.iter().find(|h| h.server.id == id);
        held.map(|h| h.server.clone())
    }

    fn reach(&self, id: &str) -> Result<Arc<dyn Reach>> {
        let gone = || anyhow!("o servidor desta faixa foi removido");
        let place = lock(&self.0.places).get(id).cloned().ok_or_else(gone)?;
        if let Some(reach) = place.reach {
            return Ok(reach);
        }
        let server = self.server(id).ok_or_else(gone)?;
        let secret = vault::load(&server.secret()).ok_or_else(|| anyhow!(AGAIN))?;
        let reach = reach::new(&server, &secret)?;
        if let Some(place) = lock(&self.0.places).get_mut(id) {
            place.reach = Some(reach.clone());
        }
        Ok(reach)
    }

    /// Reads again what a server has.
    pub fn refresh(&self, id: &str) {
        let mut status = lock(&self.0.status);
        if matches!(status.get(id), None | Some(Status::Reading(_))) {
            return;
        }
        status.insert(id.into(), Status::Reading(0));
        drop(status);
        let (servers, id) = (self.clone(), id.to_string());
        std::thread::spawn(move || {
            let said = |n: usize| {
                if let Some(status) = lock(&servers.0.status).get_mut(&id) {
                    *status = Status::Reading(n);
                }
                servers.wake();
            };
            let known = servers.known(&id);
            let result = servers.reach(&id).and_then(|r| r.list(&known, &said));
            // It may have been removed meanwhile.
            let Some(server) = servers.server(&id) else {
                return;
            };
            match result {
                Ok(entries) => {
                    let held = Held {
                        server,
                        entries,
                        read: now(),
                    };
                    servers.put(held, None);
                    servers.save();
                }
                Err(e) => {
                    lock(&servers.0.status).insert(id, Status::Failed(e.to_string()));
                    servers.wake();
                }
            }
        });
    }

    /// Forgets a server and its password. Nothing changes on the server.
    pub fn remove(&self, id: &str) {
        let Some(server) = self.server(id) else {
            return;
        };
        lock(&self.0.held).retain(|h| h.server.id != id);
        lock(&self.0.places).remove(id);
        lock(&self.0.status).remove(id);
        if let Err(e) = vault::clear(&server.secret()) {
            crate::log::write(&format!("the password of a server stays in the vault: {e}"));
        }
        self.save();
        self.0.version.fetch_add(1, SeqCst);
    }

    /// The server of a track, its name there, and what is known of it.
    fn find(&self, id: &TrackId) -> Option<(String, String, Known)> {
        let (server, file) = id.as_str().strip_prefix(SERVER)?.split_once(':')?;
        let places = lock(&self.0.places);
        let known = places.get(server)?.tracks.get(file)?.clone();
        Some((server.into(), file.into(), known))
    }
}

impl MusicSource for Servers {
    fn owns(&self, id: &TrackId) -> bool {
        id.is_server()
    }

    fn open(&self, id: &TrackId) -> Result<Media> {
        let gone = || anyhow!("a música não está mais no servidor");
        let (server, file, (_, ext, size)) = self.find(id).ok_or_else(gone)?;
        let stream = self.reach(&server)?.open(&file, size, &ext)?;
        Ok(Media {
            stream,
            extension: plays(&ext).then_some(ext),
            part: None,
        })
    }

    fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        let (server, file, (cover, _, size)) = self.find(id)?;
        self.reach(&server).ok()?.cover(&file, size, &cover)
    }
}

#[cfg(test)]
#[path = "servers_tests.rs"]
mod tests;
