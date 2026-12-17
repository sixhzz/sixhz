//! The shared queue: friends on the same network add music from the browser of their phones.
//!
//! A small server of its own, on the PC and on the phone, for as long as the listener leaves it on.
//! It is not the remote control: whoever opens its link can look for music and add it to the end of
//! the queue, and nothing else. They cannot skip, pause, change the volume, take music out or get
//! the files. The link has a key that is made anew each time, and only the local network is
//! answered.

use crate::library::{Library, Track};
use crate::source::TrackId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("party.html");
/// Any free port when these are taken.
const PORTS: [u16; 3] = [crate::link::PORT + 10, crate::link::PORT + 11, 0];
const LONGEST: usize = 8 * 1024;
const CONNECTIONS: usize = 24;
const PATIENCE: Duration = Duration::from_secs(10);
const FOUND: usize = 40;
const COMING: usize = 30;
/// How many songs each guest may add, and in how long.
const ADDS: usize = 15;
const DURING: Duration = Duration::from_secs(10 * 60);
const NAME: usize = 24;

#[derive(Clone, Default, PartialEq, Serialize)]
pub struct Song {
    pub title: String,
    pub artist: String,
    /// The guest who added it; empty for the owner of the queue.
    pub by: String,
}

/// What the guests see of the queue.
#[derive(Clone, Default, PartialEq, Serialize)]
pub struct State {
    pub now: Option<Song>,
    pub next: Vec<Song>,
    /// How many come after those.
    pub more: usize,
}

type Add = Box<dyn Fn(Arc<Track>, &str) + Send + Sync>;
type Cover = Box<dyn Fn(&Track) -> Option<Vec<u8>> + Send + Sync>;

struct Shared {
    key: String,
    stop: AtomicBool,
    active: AtomicUsize,
    libs: Mutex<Vec<Arc<Library>>>,
    /// Makes the names of the tracks, which say nothing of the files.
    hasher: RandomState,
    /// The tracks that were found for someone.
    told: Mutex<HashMap<u64, Arc<Track>>>,
    state: Mutex<State>,
    guests: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    /// Who added what, the newest last.
    added: Mutex<Vec<(TrackId, String)>>,
    seen: Mutex<HashMap<IpAddr, Instant>>,
    add: Add,
    cover: Cover,
}

pub struct Party {
    shared: Arc<Shared>,
    pub port: u16,
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

impl Party {
    /// `add` puts a track at the end of the queue, and `cover` gives a small JPEG. Both are called
    /// on other threads.
    pub fn start(
        address: Ipv4Addr,
        key: String,
        add: impl Fn(Arc<Track>, &str) + Send + Sync + 'static,
        cover: impl Fn(&Track) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> std::io::Result<Party> {
        let mut bound = TcpListener::bind((address, PORTS[0]));
        for port in &PORTS[1..] {
            bound = bound.or_else(|_| TcpListener::bind((address, *port)));
        }
        let listener = bound?;
        // Otherwise it would wait for a guest forever and could not stop.
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            key,
            stop: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            libs: Mutex::default(),
            hasher: RandomState::new(),
            told: Mutex::default(),
            state: Mutex::default(),
            guests: Mutex::default(),
            added: Mutex::default(),
            seen: Mutex::default(),
            add: Box::new(add),
            cover: Box::new(cover),
        });
        let s = shared.clone();
        std::thread::Builder::new()
            .name("party".into())
            .spawn(move || listen(&listener, &s))?;
        Ok(Party { shared, port })
    }

    /// The link of the QR code, for whoever reaches this device at `address`.
    pub fn link(&self, address: &str) -> String {
        format!("http://{address}:{}/?k={}", self.port, self.shared.key)
    }

    /// Where the guests look for music.
    pub fn follow(&self, libs: &[&Arc<Library>]) {
        let mut now = lock(&self.shared.libs);
        let same = now.len() == libs.len() && now.iter().zip(libs).all(|(a, b)| Arc::ptr_eq(a, b));
        if !same {
            *now = libs.iter().map(|l| (*l).clone()).collect();
        }
    }

    /// Shows the guests the queue as it is now: what plays and what comes after it.
    pub fn publish<'a>(&self, queue: impl ExactSizeIterator<Item = &'a Track>) {
        let added = lock(&self.shared.added);
        let mut all = queue.map(|t| Song {
            title: t.title.clone(),
            artist: t.artist.clone(),
            by: (added.iter().rev())
                .find(|a| a.0 == t.id)
                .map_or_else(String::new, |a| a.1.clone()),
        });
        let now = all.next();
        let next: Vec<Song> = all.by_ref().take(COMING).collect();
        let state = State {
            now,
            next,
            more: all.len(),
        };
        drop(all);
        drop(added);
        *lock(&self.shared.state) = state;
    }

    /// How many phones have the page open.
    pub fn guests(&self) -> usize {
        let seen = lock(&self.shared.seen);
        let here = |t: &&Instant| t.elapsed() < Duration::from_secs(30);
        seen.values().filter(here).count()
    }
}

impl Drop for Party {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
    }
}

fn listen(listener: &TcpListener, shared: &Arc<Shared>) {
    while !shared.stop.load(SeqCst) {
        let Ok((stream, peer)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        if !is_near(peer.ip()) || shared.active.load(SeqCst) >= CONNECTIONS {
            continue;
        }
        let place = Place(shared.clone());
        shared.active.fetch_add(1, SeqCst);
        let _ = std::thread::Builder::new()
            .name("party guest".into())
            .spawn(move || serve(stream, peer, &place.0));
    }
}

/// Gives back its place when the connection ends, even if its thread never started.
struct Place(Arc<Shared>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, SeqCst);
    }
}

/// This device and its local network, never the internet.
fn is_near(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_loopback() || a.is_private() || a.is_link_local(),
        IpAddr::V6(a) => a.to_ipv4_mapped().is_some_and(|a| is_near(a.into())) || a.is_loopback(),
    }
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    /// A web page of someone else cannot send this header here.
    own: bool,
    body: Vec<u8>,
}

/// Reads one request. None when it is not one, or takes too long.
fn read(stream: &mut TcpStream) -> Option<Request> {
    let until = Instant::now() + PATIENCE;
    let mut all = Vec::new();
    let mut part = [0; 2048];
    let mut more = |all: &mut Vec<u8>| {
        let left = until.checked_duration_since(Instant::now())?;
        stream
            .set_read_timeout(Some(left.max(Duration::from_millis(1))))
            .ok()?;
        let n = stream.read(&mut part).ok().filter(|n| *n > 0)?;
        all.extend_from_slice(&part[..n]);
        (all.len() <= LONGEST).then_some(())
    };
    let end = loop {
        if let Some(i) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        more(&mut all)?;
    };
    let head = std::str::from_utf8(&all[..end]).ok()?.to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?);
    let header = |name: &str| {
        let mut all = head.split("\r\n").skip(1).filter_map(|l| l.split_once(':'));
        all.find(|h| h.0.eq_ignore_ascii_case(name))
            .map(|h| h.1.trim())
    };
    let length: usize = header("content-length").map_or(Some(0), |v| v.parse().ok())?;
    if length > LONGEST || header("transfer-encoding").is_some() {
        return None;
    }
    while all.len() < end + length {
        more(&mut all)?;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    Some(Request {
        method,
        path: path.to_string(),
        query: (query.split('&'))
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (k.to_string(), unescape(v)))
            .collect(),
        own: header("x-sixhz") == Some("1"),
        body: all[end..end + length].to_vec(),
    })
}

fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match code {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Answer(u16, &'static str, Vec<u8>);

fn json(value: &impl Serialize) -> Answer {
    let body = serde_json::to_vec(value).unwrap_or_default();
    Answer(200, "application/json", body)
}

fn words(status: u16, text: &str) -> Answer {
    Answer(status, "text/plain; charset=utf-8", text.into())
}

fn serve(mut stream: TcpStream, peer: SocketAddr, shared: &Shared) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(PATIENCE));
    let Some(request) = read(&mut stream) else {
        return;
    };
    let Answer(status, kind, body) = answer(&request, peer.ip(), shared);
    let reason = if status == 200 { "OK" } else { "Refused" };
    let cache = match kind {
        "image/jpeg" => "private, max-age=3600",
        _ => "no-store",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: {cache}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; \
         script-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

/// Every byte is compared, so the time taken never tells how much of it matched.
fn same(given: &str, key: &str) -> bool {
    let different = |d, (a, b)| d | (a ^ b);
    let sum = given.bytes().zip(key.bytes()).fold(0, different);
    given.len() == key.len() && std::hint::black_box(sum) == 0
}

#[derive(Serialize)]
struct Found<'a> {
    id: String,
    title: &'a str,
    artist: &'a str,
    album: &'a str,
}

#[derive(Deserialize)]
struct Wanted {
    id: String,
    #[serde(default)]
    name: String,
}

fn answer(request: &Request, peer: IpAddr, shared: &Shared) -> Answer {
    let given = request.query.get("k").map_or("", String::as_str);
    if !same(given, &shared.key) {
        return words(403, "Escaneie o codigo de quem esta tocando a musica.");
    }
    let track = |id: &str| {
        let name = u64::from_str_radix(id, 16).ok()?;
        lock(&shared.told).get(&name).cloned()
    };
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => Answer(200, "text/html; charset=utf-8", PAGE.into()),
        ("GET", "/state") => {
            lock(&shared.seen).insert(peer, Instant::now());
            json(&*lock(&shared.state))
        }
        ("GET", "/search") => search(request, shared),
        ("GET", path) if path.starts_with("/cover/") => {
            let cover = track(&path[7..]).and_then(|t| (shared.cover)(&t));
            cover.map_or_else(|| words(404, ""), |jpeg| Answer(200, "image/jpeg", jpeg))
        }
        ("POST", "/add") if request.own => {
            let wanted = serde_json::from_slice::<Wanted>(&request.body).ok();
            let Some((track, name)) = wanted.and_then(|w| Some((track(&w.id)?, w.name))) else {
                return words(404, "Essa música não está mais aqui. Procure de novo.");
            };
            add(track, &name, peer, shared)
        }
        _ => words(404, ""),
    }
}

fn search(request: &Request, shared: &Shared) -> Answer {
    let query = request.query.get("q").map_or("", |q| q.trim());
    if query.is_empty() {
        return json(&[(); 0]);
    }
    let libs = lock(&shared.libs).clone();
    let mut tracks: Vec<Arc<Track>> = Vec::new();
    for lib in &libs {
        // The same song may be on the phone and on the PC.
        let new = (lib.search_tracks(query).into_iter()).filter(|t| {
            let same = |o: &Arc<Track>| (&o.title, &o.artist) == (&t.title, &t.artist);
            !tracks.iter().any(same)
        });
        let new: Vec<_> = new.take(FOUND - tracks.len()).collect();
        tracks.extend(new);
    }
    let mut told = lock(&shared.told);
    let found: Vec<Found> = (tracks.iter())
        .map(|t| {
            let name = shared.hasher.hash_one(&t.id);
            told.insert(name, t.clone());
            Found {
                id: format!("{name:016x}"),
                title: &t.title,
                artist: &t.artist,
                album: &t.album,
            }
        })
        .collect();
    json(&found)
}

/// One line without anything odd, as it is shown to everyone.
fn clean(name: &str) -> String {
    let plain = name.chars().filter(|c| !c.is_control());
    let name: String = plain.take(NAME).collect();
    match name.trim() {
        "" => "Um convidado".into(),
        name => name.into(),
    }
}

fn add(track: Arc<Track>, name: &str, peer: IpAddr, shared: &Shared) -> Answer {
    {
        let mut guests = lock(&shared.guests);
        let times = guests.entry(peer).or_default();
        times.retain(|t| t.elapsed() < DURING);
        if times.len() >= ADDS {
            let text = "Você já adicionou bastante música. Espere um pouco para pedir mais.";
            return words(429, text);
        }
        times.push(Instant::now());
    }
    let name = clean(name);
    {
        let mut added = lock(&shared.added);
        added.push((track.id.clone(), name.clone()));
        let extra = added.len().saturating_sub(500);
        added.drain(..extra);
    }
    (shared.add)(track, &name);
    words(200, "ok")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn ask(port: u16, text: &str) -> (u16, String) {
        let mut to = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        to.write_all(text.as_bytes()).unwrap();
        let mut all = Vec::new();
        to.read_to_end(&mut all).unwrap();
        let all = String::from_utf8_lossy(&all).into_owned();
        let (head, body) = all.split_once("\r\n\r\n").unwrap_or_default();
        let status = head.get(9..12).and_then(|s| s.parse().ok()).unwrap_or(0);
        (status, body.to_string())
    }

    #[test]
    fn guests_only_look_and_add() {
        let track = |i: u32, title: &str| Track {
            id: TrackId::new(format!("C:/secret/{i}.flac")),
            title: title.into(),
            artist: "Elis Regina".into(),
            album: "Elis".into(),
            ..Track::default()
        };
        let lib = Arc::new(Library::new(vec![
            track(1, "Águas"),
            track(2, "Casa no Campo"),
        ]));
        let (tx, added) = mpsc::channel();
        let tell = move |t: Arc<Track>, by: &str| tx.send((t.title.clone(), by.into())).unwrap();
        let party = Party::start(Ipv4Addr::LOCALHOST, "abc123".into(), tell, |_| {
            Some(b"jpeg".to_vec())
        });
        let party = party.unwrap();
        party.follow(&[&lib]);
        party.publish(lib.tracks.iter().map(|t| &**t));
        let get = |path: &str| {
            ask(
                party.port,
                &format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n"),
            )
        };
        assert_eq!(get("/?k=wrong").0, 403);
        assert_eq!(get("/state").0, 403);
        assert!(get("/?k=abc123").1.contains("<!doctype html>"));
        let state = get("/state?k=abc123").1;
        assert!(state.contains(r#""now":{"title":"#) && !state.contains("secret"));
        assert_eq!(party.guests(), 1);
        let found = get("/search?k=abc123&q=casa+elis").1;
        assert!(found.contains("Casa no Campo") && !found.contains("secret"));
        let id = &found[found.find(r#""id":""#).unwrap() + 6..][..16];
        assert_eq!(get(&format!("/cover/{id}?k=abc123")), (200, "jpeg".into()));
        // Nothing else is there, and a page of another site cannot add.
        assert_eq!(get("/api/state?k=abc123").0, 404);
        let body = format!(r#"{{"id":"{id}","name":"Ana\n"}}"#);
        let post = |extra: &str| {
            let n = body.len();
            let head =
                format!("POST /add?k=abc123 HTTP/1.1\r\nHost: x\r\n{extra}Content-Length: {n}");
            ask(party.port, &format!("{head}\r\n\r\n{body}"))
        };
        assert_eq!(post("").0, 404);
        assert_eq!(post("X-Sixhz: 1\r\n"), (200, "ok".into()));
        assert_eq!(
            added.recv().unwrap(),
            ("Casa no Campo".to_string(), "Ana".to_string())
        );
        party.publish(lib.tracks.iter().map(|t| &**t));
        assert!(get("/state?k=abc123").1.contains(r#""by":"Ana""#));
        // Not without end.
        let mut all: Vec<u16> = (0..ADDS).map(|_| post("X-Sixhz: 1\r\n").0).collect();
        let last = all.pop();
        assert_eq!(last, Some(429));
        assert_eq!(clean(" \u{7} "), "Um convidado");
        assert!(!is_near("8.8.8.8".parse().unwrap()));
        assert!(party.link("192.168.0.2").contains("/?k=abc123"));
    }
}
