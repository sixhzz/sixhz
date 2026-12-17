//! Control from another device: a small web server on the local network serves a page that any
//! phone, tablet or computer opens in its browser, with nothing to install.
//!
//! The server runs on its own threads and never touches the player. [`tick`] publishes a snapshot
//! when something changed, and runs the commands the server sends back through a channel.
//!
//! The page may also play the music itself, as a Cast speaker would: the player then holds a
//! [`Cast`] whose orders a thread of [`play_on_page`] passes on to the page.
//!
//! The sixhz app for Android pairs with the same code, finds this PC by a broadcast that
//! [`answer_finders`] answers, reads the whole library at once and fetches the files themselves,
//! which it decodes on the phone. It also controls this player, and moves the whole play queue from
//! one to the other. What both sides say is in [`crate::link`].

use crate::app::{Action, App};
use crate::cast::{Cast, Device, Event, Order};
use crate::cast_media::{Fit, Kinds, Piece, Refusal, Shelf};
use crate::library::{Library, Track};
use crate::link;
use crate::onward::AtEnd;
use crate::pages::note;
use crate::qobuz::QobuzCovers;
use crate::queue::{Entry, Repeat, SavedQueue};
use crate::source::{LocalFiles, Sources, TrackId};
use crate::sync::Ask;
use crate::sync_pc::Reply;
use crate::widgets::*;
use eframe::egui::{self, Color32, Context, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("remote.html");
const ICON: &[u8] = include_bytes!("../assets/sixhz.png");
const COOKIE: &str = link::COOKIE;
/// Where the tracks converted for a page are written, in the temporary folder.
const SHELF: &str = "sixhz-listen";
/// The first port tried; the next ones are used when it is taken.
const PORT: u16 = link::PORT;
/// Tests never open the PC to the network.
const OPEN_TO: Ipv4Addr = if cfg!(test) {
    Ipv4Addr::LOCALHOST
} else {
    Ipv4Addr::UNSPECIFIED
};
const MAX_HEAD: usize = 8 * 1024;
const MAX_TARGET: usize = 2048;
const MAX_HEADERS: usize = 40;
const MAX_BODY: usize = 4 * 1024;
/// For a play queue, which only a device with the key may send.
const MAX_QUEUE: usize = 2 * 1024 * 1024;
const MAX_REQUESTS: usize = 1000;
const UPCOMING: usize = 8;
/// A device that asked for nothing in this long no longer counts as connected.
const RECENT: Duration = Duration::from_secs(60);
const LARGE_COVER: u32 = 640;
const SMALL_COVER: u32 = 160;
const KEEP_COVERS: usize = 48;

/// What is kept in the settings.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub on: bool,
    /// 32 hex digits. Whoever has it controls the player, so it is never written to a log.
    pub key: String,
    /// 6 digits typed on a device instead of reading the QR code; it gets the same key.
    pub code: String,
}

type Key = [u8; 16];
type Code = [u8; 6];

/// Wrong codes allowed before each new one makes the next wait.
const FREE_TRIES: u32 = 5;
const FIRST_WAIT: u64 = 30;
const LONGEST_WAIT: u64 = 600;

/// A cover as JPEG, or none when the track has no image.
type Encoded = Option<Arc<Vec<u8>>>;

/// The part that lives in [`App`].
#[derive(Default)]
pub struct Remote {
    server: Option<Server>,
    /// Why the server could not even be started.
    failed: Option<String>,
    /// The settings changed here and must be saved.
    dirty: bool,
    /// The link last drawn as a code, and the code.
    code: Option<(String, Qr)>,
    published: Option<Instant>,
}

/// Runs what the devices asked for and tells them what changed. True when the settings changed.
pub fn tick(app: &mut App, ctx: &Context) -> bool {
    if !app.settings.remote.on {
        if app.remote.server.is_some() {
            let_pages_go(app);
        }
        app.remote.server = None;
        app.remote.failed = None;
    } else if app.remote.server.is_none() && app.remote.failed.is_none() {
        start(app, ctx);
    }
    let commands: Vec<Command> = match &app.remote.server {
        Some(server) => server.commands.try_iter().collect(),
        None => return std::mem::take(&mut app.remote.dirty),
    };
    let ran = !commands.is_empty();
    for command in commands {
        app.remote.dirty |= run(app, command);
    }
    let due = app
        .remote
        .published
        .is_none_or(|t| t.elapsed() >= Duration::from_millis(150));
    if let Some(server) = &app.remote.server
        && (ran || due)
    {
        publish(app, &server.shared);
        // Minimized, the window looks less often; a phone that is watching wants news sooner.
        if server.shared.in_use() && app.player.is_playing() {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
        app.remote.published = Some(Instant::now());
    }
    std::mem::take(&mut app.remote.dirty)
}

fn start(app: &mut App, ctx: &Context) {
    let Some((key, code, made)) = secrets(&mut app.settings.remote) else {
        app.remote.failed = Some("o Windows não gerou um código seguro".into());
        return;
    };
    app.remote.dirty |= made;
    let sources = Sources::new(vec![Box::new(LocalFiles), Box::new(QobuzCovers)]);
    let ports: Vec<u16> = (PORT..PORT + 20).collect();
    let config = Config {
        address: OPEN_TO,
        ports,
        finder: link::PORT,
        key,
        code,
        ctx: Some(ctx.clone()),
        sources,
        limits: LIMITS,
    };
    app.remote.server = Some(Server::start(config));
    app.remote.published = None;
}

/// The key and the code of the settings, made when missing, as in files saved before the code
/// existed. True when they were made. None when the system gave no random bytes.
fn secrets(saved: &mut Saved) -> Option<(Key, Code, bool)> {
    let mut made = false;
    let key = match key_from_hex(&saved.key) {
        Some(key) => key,
        None => {
            let key = random_key()?;
            saved.key = to_hex(&key);
            made = true;
            key
        }
    };
    let code = match code_from_text(&saved.code) {
        Some(code) => code,
        None => {
            let code = random_code()?;
            saved.code = code_text(&code);
            made = true;
            code
        }
    };
    Some((key, code, made))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Play,
    Next,
    Add,
}

#[derive(Debug, PartialEq)]
enum Command {
    Toggle,
    Pause,
    Next,
    Previous,
    Seek(f64),
    Volume(f32),
    Shuffle(bool),
    Repeat(Repeat),
    /// Plays this queue entry.
    Entry(u64),
    /// Takes the queue of the phone over, and plays it or waits there.
    Queue(SavedQueue, bool),
    Favorite,
    /// An album, named by its cover key.
    Album(TrackId, How),
    Track(TrackId, How),
    /// This page plays the music from now on.
    Listen(Page),
    /// The page of this tab gives the music back to this PC.
    Quiet(String),
    /// The phone and this PC make their lists the same. The answer goes back to the connection.
    Sync(Box<Ask>, Reply),
}

/// A browser that asked to play the music itself.
#[derive(Debug, PartialEq)]
struct Page {
    /// Made by the page for itself, different in each tab.
    tab: String,
    name: String,
    peer: IpAddr,
    plays: Kinds,
}

/// True when the settings changed.
fn run(app: &mut App, command: Command) -> bool {
    let player = &mut app.player;
    match command {
        Command::Toggle => player.toggle(),
        Command::Pause => player.pause(),
        Command::Next => player.next(),
        Command::Previous => player.previous(),
        Command::Seek(at) => player.seek(at),
        Command::Volume(v) => {
            player.set_volume(v);
            return true;
        }
        Command::Shuffle(on) => player.set_shuffle(on),
        Command::Repeat(r) => player.set_repeat(r),
        Command::Entry(uid) => {
            if player.entries().iter().any(|e| e.uid == uid) {
                player.play_entry(uid);
            }
        }
        Command::Queue(saved, play) => app.take_over(&saved, play),
        Command::Favorite => return favorite(app),
        Command::Album(id, how) => {
            let lib = app.lib.clone();
            if let Some(i) = lib.album_of(&id) {
                add(app, lib.albums[i].tracks.clone(), 0, how);
            }
        }
        Command::Track(id, how) => {
            let lib = app.lib.clone();
            let Some(track) = lib.track(&id).cloned() else {
                return false;
            };
            // As a search in the app: alone, so similar tracks follow, or with its album.
            match lib.album_of(&id) {
                Some(i) if how == How::Play && app.settings.ending() != AtEnd::Similar => {
                    let tracks = &lib.albums[i].tracks;
                    let at = tracks.iter().position(|t| t.id == id).unwrap_or(0);
                    add(app, tracks.clone(), at, how);
                }
                _ => add(app, vec![track], 0, how),
            }
        }
        Command::Listen(page) => {
            if let Some(server) = &app.remote.server
                && !playing_on(app, &page.tab)
            {
                let cast = page_cast(server.shared.clone(), page);
                app.player.cast_to(cast);
            }
        }
        // As "Voltar a tocar no PC" in the app: the music goes on here if it was playing there.
        Command::Quiet(tab) => {
            if playing_on(app, &tab) {
                app.player.stop_cast();
            }
        }
        Command::Sync(ask, Reply(answer)) => {
            let Some(server) = &app.remote.server else {
                return false;
            };
            let key = *lock(&server.shared.key);
            let token = |id: &TrackId| format!("{:016x}", lasting_token(&key, id));
            let _ = answer.send(app.sync_with_phone(*ask, &token));
        }
    }
    false
}

/// A page that can no longer be reached gives the music back at once.
fn let_pages_go(app: &mut App) {
    if app.player.casting().is_some_and(|d| d.browser) {
        app.player.stop_cast();
    }
}

fn page_id(tab: &str) -> String {
    format!("page:{tab}")
}

fn playing_on(app: &App, tab: &str) -> bool {
    (app.player.casting()).is_some_and(|d| d.id == page_id(tab))
}

fn add(app: &mut App, tracks: Vec<Arc<Track>>, start: usize, how: How) {
    match how {
        How::Play => app.play(tracks, start),
        How::Next => app.player.play_next(tracks),
        How::Add => app.player.enqueue(tracks),
    }
}

fn favorite(app: &mut App) -> bool {
    let Some(entry) = app.player.current() else {
        return false;
    };
    let favorites = &mut app.settings.favorites;
    match favorites.iter().position(|p| *p == entry.track.id) {
        Some(i) => drop(favorites.remove(i)),
        None => favorites.insert(0, entry.track.id.clone()),
    }
    true
}

/// What a device is told, besides the version.
#[derive(Clone, Default, PartialEq, Serialize)]
struct State {
    track: Option<Now>,
    playing: bool,
    /// Seconds into the track when this was true; the page moves it on by itself.
    position: f64,
    volume: f32,
    shuffle: bool,
    repeat: &'static str,
    next: Vec<Upcoming>,
    /// Changes with the play queue, which the phone then reads again.
    queue: u64,
    colors: Colors,
}

#[derive(Clone, Default, PartialEq, Serialize)]
struct Now {
    uid: u64,
    title: String,
    artist: String,
    album: String,
    duration: f64,
    cover: String,
    favorite: bool,
}

#[derive(Clone, Default, PartialEq, Serialize)]
struct Upcoming {
    uid: u64,
    title: String,
    artist: String,
}

/// The theme of the app, so the page looks like it.
#[derive(Clone, Default, PartialEq, Serialize)]
struct Colors {
    light: bool,
    bg: String,
    side: String,
    surface: String,
    line: String,
    text: String,
    muted: String,
    accent: String,
    on_accent: String,
}

fn colors() -> Colors {
    let t = theme();
    let hex = |c: Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
    Colors {
        light: t.light,
        bg: hex(t.bg),
        side: hex(t.side),
        surface: hex(t.surface),
        line: hex(t.line),
        text: hex(t.text),
        muted: hex(t.muted),
        accent: hex(t.accent),
        on_accent: hex(t.on_accent),
    }
}

fn cover_key(lib: &Library, track: &Track) -> TrackId {
    match lib.album_of(&track.id) {
        Some(i) => lib.albums[i].cover_key().clone(),
        None => track.id.clone(),
    }
}

/// The state as the devices see it, and the ids its covers name.
fn snapshot(app: &App, shared: &Shared, entries: &[Entry]) -> (State, Vec<(u64, TrackId)>) {
    let current = app.player.current();
    let at = current
        .as_ref()
        .and_then(|c| entries.iter().position(|e| e.uid == c.uid));
    let next = entries
        .iter()
        .skip(at.map_or(0, |i| i + 1))
        .take(UPCOMING)
        .map(|e| Upcoming {
            uid: e.uid,
            title: e.track.title.clone(),
            artist: e.track.artist.clone(),
        })
        .collect();
    let mut ids = Vec::new();
    let track = current.map(|e| {
        let key = cover_key(&app.lib, &e.track);
        let token = shared.token(&key);
        ids.push((token, key));
        let t = &e.track;
        Now {
            uid: e.uid,
            title: t.title.clone(),
            artist: t.artist.clone(),
            album: t.album.clone(),
            duration: t.seconds.max(0.0),
            cover: shared.cover_url(token, false),
            favorite: app.settings.favorites.contains(&t.id),
        }
    });
    let repeat = match app.player.repeat() {
        Repeat::Off => "off",
        Repeat::All => "all",
        Repeat::One => "one",
    };
    let state = State {
        track,
        playing: app.player.is_playing(),
        position: app.player.position().max(0.0),
        volume: app.player.volume(),
        shuffle: app.player.shuffle(),
        repeat,
        next,
        queue: 0,
        colors: colors(),
    };
    (state, ids)
}

/// Tells the devices, only when something changed or the position is not where they think.
fn publish(app: &App, shared: &Shared) {
    let entries = app.player.entries();
    let (mut state, ids) = snapshot(app, shared, &entries);
    let moved = {
        let news = lock(&shared.news);
        let same = |(a, b): (&Entry, &Entry)| a.uid == b.uid && Arc::ptr_eq(&a.track, &b.track);
        let moved = news.queue.len() != entries.len() || !news.queue.iter().zip(&entries).all(same);
        state.queue = news.state.queue + u64::from(moved);
        let same = State {
            position: news.state.position,
            ..state.clone()
        } == news.state;
        let drift = (news.position() - state.position).abs() > 1.0;
        if same && !drift && Arc::ptr_eq(&news.lib, &app.lib) {
            return;
        }
        moved
    };
    shared.register(ids.iter().cloned());
    let mut news = lock(&shared.news);
    news.version += 1;
    news.state = state;
    news.at = Some(Instant::now());
    news.lib = app.lib.clone();
    news.folders.clone_from(&app.settings.folders);
    if moved {
        news.queue = entries.into();
    }
    news.cover = ids.into_iter().next();
    drop(news);
    shared.changed.notify_all();
}

/// What the page that plays the music must do. A page does each order once, when `n` changes, so
/// that it can also be paused or moved on its own, as from the lock screen of a phone.
#[derive(Clone, Default, PartialEq, Serialize)]
struct Out {
    /// The tab of the page that plays, empty while this PC does.
    tab: String,
    name: String,
    n: u64,
    /// Goes up with each track to load, from `src`.
    track: u64,
    src: String,
    /// Where the track starts, or where the last seek goes.
    at: f64,
    seek: u64,
    play: bool,
    volume: f32,
}

#[derive(Default)]
struct Published {
    version: u64,
    state: State,
    /// When `state.position` was true.
    at: Option<Instant>,
    lib: Arc<Library>,
    /// The music folders.
    folders: Vec<PathBuf>,
    queue: Arc<[Entry]>,
    /// The cover of the current track, which is always known.
    cover: Option<(u64, TrackId)>,
    out: Out,
}

impl Published {
    fn position(&self) -> f64 {
        let moved = match (self.state.playing, self.at) {
            (true, Some(at)) => at.elapsed().as_secs_f64(),
            _ => 0.0,
        };
        let at = self.state.position + moved;
        match &self.state.track {
            Some(t) if t.duration > 0.0 => at.min(t.duration),
            _ => at,
        }
    }

    fn sent(&self) -> Sent {
        let mut state = self.state.clone();
        state.position = self.position();
        Sent {
            v: self.version,
            state,
            out: self.out.clone(),
        }
    }
}

#[derive(Serialize)]
struct Sent {
    v: u64,
    #[serde(flatten)]
    state: State,
    out: Out,
}

#[derive(Clone, Copy)]
struct Limits {
    /// To send a whole request, once it has begun.
    request: Duration,
    /// A connection kept open with nothing asked.
    idle: Duration,
    /// The longest a request for news waits for some.
    poll: Duration,
    write: Duration,
    connections: usize,
    /// A page that plays the music and asks for nothing in this long is gone. One that said it
    /// plays is also given the rest of its track: a locked phone may keep quiet until then.
    listen: Duration,
}

const LIMITS: Limits = Limits {
    request: Duration::from_secs(10),
    idle: Duration::from_secs(30),
    poll: Duration::from_secs(15),
    write: Duration::from_secs(10),
    connections: 24,
    listen: Duration::from_secs(40),
};

struct Config {
    address: Ipv4Addr,
    ports: Vec<u16>,
    /// Where the phone app's broadcasts are answered, over UDP.
    finder: u16,
    key: Key,
    code: Code,
    /// To run commands at once, even when the window has nothing to draw.
    ctx: Option<Context>,
    sources: Sources,
    limits: Limits,
}

/// What the server threads share with each other and with [`Remote`].
struct Shared {
    key: Mutex<Key>,
    code: Mutex<Code>,
    /// The wrong codes, to make guessing slow.
    guard: Mutex<Guard>,
    stop: AtomicBool,
    news: Mutex<Published>,
    changed: Condvar,
    commands: Sender<Command>,
    ctx: Option<Context>,
    sources: Sources,
    hasher: RandomState,
    /// The tracks a request may name, by token. Never a path from the request.
    known: Mutex<HashMap<u64, TrackId>>,
    /// The whole library for the phone app, made again when the library or the key changes.
    catalog: Mutex<Arc<Catalog>>,
    /// The UDP port the broadcasts of the phone app are answered on, once it is open.
    finder: Mutex<Option<u16>>,
    /// Encoded covers, by token and whether small; the newest last.
    covers: Mutex<VecDeque<(u64, bool, Encoded)>>,
    /// Goes up when the covers are read again. It is in their addresses, so that the browsers do
    /// not keep showing the old ones.
    cover_round: AtomicU64,
    /// When each device last asked for something.
    seen: Mutex<HashMap<IpAddr, Instant>>,
    /// The page that plays the music, while one does.
    listener: Mutex<Option<Listener>>,
    active: AtomicUsize,
    /// The port once listening, or why it could not.
    bound: Mutex<Option<Result<u16, String>>>,
    lan: Mutex<Option<Ipv4Addr>>,
    limits: Limits,
}

/// Every track of the library under a token that stays the same while the file and the key do,
/// so that a phone may keep a queue of them. A token says nothing of the path, and a request
/// can name only these files.
#[derive(Default)]
struct Catalog {
    lib: Arc<Library>,
    /// The music folders of the settings.
    folders: Vec<PathBuf>,
    key: Key,
    tracks: HashMap<u64, Arc<Track>>,
}

impl Catalog {
    fn new(lib: Arc<Library>, folders: Vec<PathBuf>, key: Key) -> Catalog {
        let tracks = lib
            .tracks
            .iter()
            .map(|t| (lasting_token(&key, &t.id), t.clone()));
        Catalog {
            tracks: tracks.collect(),
            lib,
            folders,
            key,
        }
    }

    /// The folder of a track from its music folder on, which is named too. Nothing is said of where
    /// the music folder is.
    fn folder(&self, id: &TrackId) -> String {
        let Some(place) = id.path().and_then(Path::parent) else {
            return String::new();
        };
        let Some((root, inside)) = (self.folders.iter())
            .filter_map(|root| Some((root, place.strip_prefix(root).ok()?)))
            .max_by_key(|(root, _)| root.as_os_str().len())
        else {
            return String::new();
        };
        let parts = root.file_name().into_iter().chain(inside);
        let parts: Vec<String> = parts.map(|p| p.to_string_lossy().into_owned()).collect();
        parts.join("/")
    }

    /// The library with tokens in place of the paths.
    fn listing(&self) -> link::Listing {
        let named = |t: &Arc<Track>| Track {
            id: TrackId::new(format!("{:016x}", lasting_token(&self.key, &t.id))),
            folder: self.folder(&t.id),
            ..(**t).clone()
        };
        link::Listing {
            name: pc_name(),
            tracks: self.lib.tracks.iter().map(named).collect(),
        }
    }
}

/// Mixed with the key, so that another PC or a new code gives other tokens.
fn lasting_token(key: &Key, id: &TrackId) -> u64 {
    let mut both = key.to_vec();
    both.extend_from_slice(id.as_str().as_bytes());
    let digest = md5::compute(both);
    u64::from_le_bytes(digest.0[..8].try_into().unwrap_or_default())
}

/// The side of the page that plays the music which the server threads need.
struct Listener {
    tab: String,
    name: String,
    /// To the player's [`Cast`].
    events: Sender<Event>,
    /// The tracks the page may fetch, and only those.
    shelf: Arc<Shelf>,
    /// When the page last asked for anything.
    seen: Instant,
    /// What it last said: whether it plays, and where in its track, of this length.
    playing: bool,
    at: f64,
    duration: f64,
}

impl Listener {
    /// How much longer the page may keep quiet.
    fn patience(&self, limit: Duration) -> Option<Duration> {
        let left = if self.playing {
            (self.duration - self.at).clamp(0.0, 24.0 * 3600.0)
        } else {
            0.0
        };
        (limit + Duration::from_secs_f64(left)).checked_sub(self.seen.elapsed())
    }
}

/// The wrong codes of one device, or of all together.
#[derive(Default)]
struct Strikes {
    wrong: u32,
    until: Option<Instant>,
}

impl Strikes {
    fn wait(&self, now: Instant) -> Option<Duration> {
        self.until
            .filter(|&t| t > now)
            .map(|t| t.duration_since(now))
    }

    fn miss(&mut self, now: Instant) {
        self.wrong += 1;
        if self.wrong >= FREE_TRIES {
            let doublings = (self.wrong - FREE_TRIES).min(10);
            let seconds = (FIRST_WAIT << doublings).min(LONGEST_WAIT);
            self.until = Some(now + Duration::from_secs(seconds));
        }
    }
}

/// Counts wrong codes for each address and for all of them, since a device may change address.
#[derive(Default)]
struct Guard {
    each: HashMap<IpAddr, Strikes>,
    all: Strikes,
}

impl Guard {
    /// How long the device must still wait before trying again.
    fn wait(&self, peer: IpAddr, now: Instant) -> Option<Duration> {
        let own = self.each.get(&peer).and_then(|s| s.wait(now));
        own.max(self.all.wait(now))
    }

    fn miss(&mut self, peer: IpAddr, now: Instant) {
        if self.each.len() > 1000 {
            self.each.retain(|_, s| s.wait(now).is_some());
        }
        self.each.entry(peer).or_default().miss(now);
        self.all.miss(now);
    }

    fn hit(&mut self, peer: IpAddr) {
        self.each.remove(&peer);
        self.all = Strikes::default();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn token(&self, id: &TrackId) -> u64 {
        self.hasher.hash_one(id.as_str())
    }

    fn register(&self, ids: impl Iterator<Item = (u64, TrackId)>) {
        let mut known = lock(&self.known);
        if known.len() > 4000 {
            known.clear();
        }
        known.extend(ids);
    }

    fn find(&self, token: u64) -> Option<TrackId> {
        if let Some(id) = lock(&self.known).get(&token) {
            return Some(id.clone());
        }
        let cover = lock(&self.news)
            .cover
            .as_ref()
            .filter(|c| c.0 == token)
            .map(|c| c.1.clone());
        cover.or_else(|| Some(self.catalog().tracks.get(&token)?.id.clone()))
    }

    /// The library as the phone app knows it, by the tokens of [`Catalog`].
    fn catalog(&self) -> Arc<Catalog> {
        let (lib, folders) = {
            let news = lock(&self.news);
            (news.lib.clone(), news.folders.clone())
        };
        let key = *lock(&self.key);
        let mut catalog = lock(&self.catalog);
        if !Arc::ptr_eq(&catalog.lib, &lib) || catalog.key != key || catalog.folders != folders {
            *catalog = Arc::new(Catalog::new(lib, folders, key));
        }
        catalog.clone()
    }

    fn cover_url(&self, token: u64, small: bool) -> String {
        let round = self.cover_round.load(SeqCst);
        let size = if small { "&s=1" } else { "" };
        format!("/cover/{token:016x}?r={round}{size}")
    }

    /// The images beside the music may have changed.
    fn forget_covers(&self) {
        lock(&self.covers).clear();
        self.cover_round.fetch_add(1, SeqCst);
    }

    fn key_matches(&self, given: &str) -> bool {
        same_key(given, &lock(&self.key))
    }

    fn devices(&self) -> usize {
        let mut seen = lock(&self.seen);
        seen.retain(|_, t| t.elapsed() < RECENT);
        seen.len()
    }

    fn in_use(&self) -> bool {
        self.devices() > 0
    }

    /// Changes the orders of the page of `tab`, if it still plays, and tells the pages.
    fn order_page(&self, tab: &str, change: impl FnOnce(&mut Out)) {
        let mut news = lock(&self.news);
        if news.out.tab != tab {
            return;
        }
        change(&mut news.out);
        news.out.n += 1;
        news.version += 1;
        drop(news);
        self.changed.notify_all();
    }

    /// Takes in what the page of the tab in `head` says, and true if it is the one that plays.
    /// What it says of a track it no longer has, sent before it got the next one, is dropped. Only
    /// a `full` report, which is posted, may change more than the position.
    fn hear(&self, head: &Head, full: bool) -> bool {
        let Some(tab) = head.param("tab") else {
            return false;
        };
        let given = head.param("n").and_then(|n| n.parse::<u64>().ok());
        let fresh = given == Some(lock(&self.news).out.track);
        let at = (head.param("at").and_then(|v| v.parse::<f64>().ok()))
            .filter(|v| v.is_finite() && *v >= 0.0);
        let said = |name| full && head.param(name).is_some();
        let playing = (head.param("playing").filter(|_| full)).map(|p| p == "1");
        let mut listener = lock(&self.listener);
        let Some(l) = listener.as_mut().filter(|l| l.tab == tab) else {
            return false;
        };
        l.seen = Instant::now();
        let mut events = Vec::new();
        if said("gone") {
            events.push(Event::Lost("the page closed".into()));
        } else if fresh {
            if let Some(at) = at {
                l.at = at;
                events.push(Event::Position(at));
            }
            if let Some(playing) = playing {
                l.playing = playing;
                events.push(Event::Playing(playing));
            }
            if said("end") {
                l.playing = false;
                events.push(Event::Finished);
            }
            if said("error") {
                l.playing = false;
                let text = format!("O {} não conseguiu tocar esta faixa.", l.name);
                events.push(Event::Failed(text));
            }
        }
        let told = !events.is_empty();
        for event in events {
            let _ = l.events.send(event);
        }
        drop(listener);
        // The next order goes on from what the page does now, not from what it was last told.
        if let Some(playing) = playing.filter(|_| fresh) {
            let mut news = lock(&self.news);
            if news.out.tab == tab {
                news.out.play = playing;
            }
        }
        if told && let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
        true
    }
}

/// The [`Cast`] through which the player plays on the page.
fn page_cast(shared: Arc<Shared>, page: Page) -> Cast {
    let device = Device {
        id: page_id(&page.tab),
        name: page.name.clone(),
        model: String::new(),
        address: SocketAddr::new(page.peer, 0),
        browser: true,
    };
    let ctx = shared.ctx.clone();
    let wake = move || {
        if let Some(ctx) = &ctx {
            ctx.request_repaint();
        }
    };
    Cast::spawn(device, 1.0, wake, move |orders, events, wake| {
        play_on_page(&shared, &page, orders, events, wake)
    })
}

/// Passes the player's orders on to the page, until the player lets it go, which is `Ok`, or the
/// page is gone.
fn play_on_page(
    shared: &Shared,
    page: &Page,
    orders: &Receiver<Order>,
    events: &Sender<Event>,
    wake: &dyn Fn(),
) -> Result<(), String> {
    let sources = Sources::new(vec![Box::new(LocalFiles)]);
    let shelf = Arc::new(Shelf::new(sources, std::env::temp_dir().join(SHELF)));
    *lock(&shared.listener) = Some(Listener {
        tab: page.tab.clone(),
        name: page.name.clone(),
        events: events.clone(),
        shelf: shelf.clone(),
        seen: Instant::now(),
        playing: false,
        at: 0.0,
        duration: 0.0,
    });
    set_out(shared, |_| {
        Some(Out {
            tab: page.tab.clone(),
            name: page.name.clone(),
            volume: 1.0,
            ..Out::default()
        })
    });
    let _ = events.send(Event::Connected);
    wake();
    let fit = Fit::browser(page.plays);
    let ended = obey_page(shared, &page.tab, &shelf, &fit, orders, events, wake);
    let mut listener = lock(&shared.listener);
    if listener.as_ref().is_some_and(|l| l.tab == page.tab) {
        *listener = None;
    }
    drop(listener);
    // Unless another page took the music meanwhile.
    set_out(shared, |out| (out.tab == page.tab).then(Out::default));
    ended
}

/// Replaces the orders of the pages, unless `make` keeps them. The counters go on, so that
/// nothing old seems new.
fn set_out(shared: &Shared, make: impl FnOnce(&Out) -> Option<Out>) {
    let mut news = lock(&shared.news);
    let Some(out) = make(&news.out) else {
        return;
    };
    news.out = Out {
        n: news.out.n + 1,
        track: news.out.track,
        ..out
    };
    news.version += 1;
    drop(news);
    shared.changed.notify_all();
}

fn obey_page(
    shared: &Shared,
    tab: &str,
    shelf: &Shelf,
    fit: &Fit,
    orders: &Receiver<Order>,
    events: &Sender<Event>,
    wake: &dyn Fn(),
) -> Result<(), String> {
    loop {
        let patience = {
            let listener = lock(&shared.listener);
            let l = (listener.as_ref().filter(|l| l.tab == tab)).ok_or("another page plays")?;
            l.patience(shared.limits.listen)
                .ok_or("the page went quiet")?
        };
        let order = match orders.recv_timeout(patience) {
            Ok(order) => order,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match order {
            Order::Load(track, at) => match shelf.offer(&track, fit) {
                Ok(served) => {
                    if let Some(l) = lock(&shared.listener).as_mut().filter(|l| l.tab == tab) {
                        (l.at, l.duration) = (at, track.seconds);
                    }
                    shared.order_page(tab, |out| {
                        out.track += 1;
                        out.src = format!("/media{}", served.audio);
                        out.at = at;
                    });
                }
                Err(e) => {
                    let _ = events.send(Event::Failed(format!("“{}”: {e}", track.title)));
                    wake();
                }
            },
            Order::Play => shared.order_page(tab, |out| out.play = true),
            Order::Pause => shared.order_page(tab, |out| out.play = false),
            Order::Seek(at) => shared.order_page(tab, |out| {
                out.seek += 1;
                out.at = at;
            }),
            Order::Volume(v) => shared.order_page(tab, |out| out.volume = v),
        }
    }
}

struct Server {
    shared: Arc<Shared>,
    commands: Receiver<Command>,
}

impl Server {
    fn start(config: Config) -> Server {
        let (tx, commands) = mpsc::channel();
        let shared = Arc::new(Shared {
            key: Mutex::new(config.key),
            code: Mutex::new(config.code),
            guard: Mutex::default(),
            stop: AtomicBool::new(false),
            news: Mutex::default(),
            changed: Condvar::new(),
            commands: tx,
            ctx: config.ctx,
            sources: config.sources,
            hasher: RandomState::new(),
            known: Mutex::default(),
            catalog: Mutex::default(),
            finder: Mutex::new(None),
            covers: Mutex::default(),
            cover_round: AtomicU64::new(0),
            seen: Mutex::default(),
            listener: Mutex::default(),
            active: AtomicUsize::new(0),
            bound: Mutex::new(None),
            lan: Mutex::new(None),
            limits: config.limits,
        });
        let s = shared.clone();
        let (address, ports) = (config.address, config.ports);
        let spawned = std::thread::Builder::new()
            .name("remote".into())
            .spawn(move || listen(address, &ports, &s));
        if let Err(e) = spawned {
            *lock(&shared.bound) = Some(Err(e.to_string()));
        }
        let s = shared.clone();
        // Without it the phone app still connects by the address typed in.
        let _ = std::thread::Builder::new()
            .name("remote finder".into())
            .spawn(move || answer_finders(address, config.finder, &s));
        Server { shared, commands }
    }

    #[cfg(test)]
    fn port(&self) -> Option<u16> {
        lock(&self.shared.bound).clone()?.ok()
    }
}

/// Answers the broadcasts of the phone app with the port of the server and the name of the PC, and
/// only to devices on the local network.
fn answer_finders(address: Ipv4Addr, port: u16, shared: &Shared) {
    let Ok(socket) = UdpSocket::bind((address, port)) else {
        return;
    };
    // Short waits, so a server that is stopping is noticed.
    if socket
        .set_read_timeout(Some(Duration::from_millis(500)))
        .is_err()
    {
        return;
    }
    *lock(&shared.finder) = socket.local_addr().ok().map(|a| a.port());
    let mut buffer = [0; 64];
    while !shared.stop.load(SeqCst) {
        let Ok((n, peer)) = socket.recv_from(&mut buffer) else {
            continue;
        };
        let bound = lock(&shared.bound).clone();
        if &buffer[..n] != link::FINDER_ASK || !is_private(peer.ip()) {
            continue;
        }
        if let Some(Ok(port)) = bound {
            let here = link::Here {
                port,
                name: pc_name(),
            };
            let _ = socket.send_to(&serde_json::to_vec(&here).unwrap_or_default(), peer);
        }
    }
}

/// The name of this PC, as Windows shows it on the network.
fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        // Taking the lock means no waiter is between its check and its wait.
        drop(lock(&self.shared.news));
        self.shared.changed.notify_all();
    }
}

fn listen(address: Ipv4Addr, ports: &[u16], shared: &Arc<Shared>) {
    let bound = bind(address, ports).and_then(|l| {
        // Without this, accept would wait for a device forever and the server could not stop.
        l.set_nonblocking(true)?;
        Ok(l)
    });
    *lock(&shared.lan) = lan_address();
    let listener = match bound {
        Ok(l) => {
            *lock(&shared.bound) =
                Some(l.local_addr().map(|a| a.port()).map_err(|e| e.to_string()));
            l
        }
        Err(e) => {
            *lock(&shared.bound) = Some(Err(e.to_string()));
            return;
        }
    };
    if let Some(ctx) = &shared.ctx {
        ctx.request_repaint();
    }
    let mut looked = Instant::now();
    while !shared.stop.load(SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => admit(stream, peer, shared),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
        // The PC may move to another network while the server runs.
        if looked.elapsed() > Duration::from_secs(5) {
            *lock(&shared.lan) = lan_address();
            looked = Instant::now();
        }
    }
}

fn bind(address: Ipv4Addr, ports: &[u16]) -> std::io::Result<TcpListener> {
    let mut last = None;
    for (i, &port) in ports.iter().enumerate() {
        // A server of this app that was just turned off may hold the first port a moment longer.
        let tries = if i == 0 { 8 } else { 1 };
        for _ in 0..tries {
            match TcpListener::bind((address, port)) {
                Ok(listener) => return Ok(listener),
                Err(e) => {
                    let taken = e.kind() == ErrorKind::AddrInUse;
                    last = Some(e);
                    if !taken {
                        break;
                    }
                    if tries > 1 {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| ErrorKind::AddrNotAvailable.into()))
}

/// Gives back its place when the connection ends, even if its thread never started.
struct Place(Arc<Shared>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, SeqCst);
    }
}

fn admit(stream: TcpStream, peer: SocketAddr, shared: &Arc<Shared>) {
    // Only devices on the same network: never a request that came in from the internet.
    if !is_private(peer.ip()) {
        return;
    }
    // Accepted sockets inherit the listener's mode.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(shared.limits.write));
    if shared.active.fetch_add(1, SeqCst) >= shared.limits.connections {
        shared.active.fetch_sub(1, SeqCst);
        let busy = Response::text(503, "Ocupado");
        let _ = send(&mut &stream, &busy, false, &shared.stop);
        return;
    }
    let place = Place(shared.clone());
    let _ = std::thread::Builder::new()
        .name("remote connection".into())
        .spawn(move || {
            connection(stream, peer, &place.0);
            drop(place);
        });
}

fn connection(mut stream: TcpStream, peer: SocketAddr, shared: &Shared) {
    let Ok(local) = stream.local_addr() else {
        return;
    };
    let mut buffer = Vec::new();
    let stop = &shared.stop;
    for _ in 0..MAX_REQUESTS {
        // A long body is read only from a device that may send it.
        let trusted = |head: &Head| {
            head.header("x-sixhz") == Some("1")
                && head.cookie().is_some_and(|k| shared.key_matches(k))
        };
        let head = match next_request(&mut stream, &mut buffer, &shared.limits, stop, &trusted) {
            Ok(head) => head,
            Err(End::Bad(status)) => {
                let bad = Response::text(status, "Pedido inválido");
                let _ = send(&mut stream, &bad, false, stop);
                break;
            }
            Err(End::Slow) => {
                let slow = Response::text(408, "Tempo esgotado");
                let _ = send(&mut stream, &slow, false, stop);
                break;
            }
            Err(End::Closed) => break,
        };
        let response = route(&head, local, peer.ip(), shared);
        let keep = !head.close && !stop.load(SeqCst);
        if send(&mut stream, &response, keep, stop).is_err() || !keep {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

/// Why a connection ends without a request.
#[derive(Debug, PartialEq)]
enum End {
    /// Closed, idle for too long, or the server is stopping.
    Closed,
    /// A request was begun and not finished in time.
    Slow,
    Bad(u16),
}

#[derive(Debug, Default)]
pub(crate) struct Head {
    pub(crate) method: String,
    pub(crate) path: String,
    query: Vec<(String, String)>,
    /// Names in lower case.
    headers: Vec<(String, String)>,
    length: usize,
    body: Vec<u8>,
    close: bool,
}

impl Head {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.0 == name)
            .map(|h| h.1.as_str())
    }

    fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|q| q.0 == name)
            .map(|q| q.1.as_str())
    }

    /// The key in the cookie, of all the cookies sent.
    fn cookie(&self) -> Option<&str> {
        self.headers
            .iter()
            .filter(|h| h.0 == "cookie")
            .flat_map(|h| h.1.split(';'))
            .filter_map(|c| c.trim().split_once('='))
            .find(|c| c.0 == COOKIE)
            .map(|c| c.1)
    }
}

/// Reads the next request, with its body, from the connection. Whatever comes after it stays in
/// `buffer` for the next call.
fn next_request(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    limits: &Limits,
    stop: &AtomicBool,
    trusted: &dyn Fn(&Head) -> bool,
) -> Result<Head, End> {
    // A request that trickles in byte by byte still has to end in time.
    let mut deadline = (!buffer.is_empty()).then(|| Instant::now() + limits.request);
    let idle = Instant::now() + limits.idle;
    loop {
        if let Some((mut head, used)) = parse(buffer).map_err(End::Bad)? {
            if head.length > MAX_BODY && !trusted(&head) {
                return Err(End::Bad(403));
            }
            let end = used + head.length;
            while buffer.len() < end {
                let until = deadline.unwrap_or_else(|| Instant::now() + limits.request);
                read_some(stream, buffer, until, stop, End::Slow)?;
            }
            head.body = buffer[used..end].to_vec();
            buffer.drain(..end);
            return Ok(head);
        }
        match deadline {
            Some(until) => read_some(stream, buffer, until, stop, End::Slow)?,
            None => {
                read_some(stream, buffer, idle, stop, End::Closed)?;
                deadline = Some(Instant::now() + limits.request);
            }
        }
    }
}

fn read_some(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    until: Instant,
    stop: &AtomicBool,
    late: End,
) -> Result<(), End> {
    let mut chunk = [0; 4096];
    loop {
        if stop.load(SeqCst) {
            return Err(End::Closed);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(late);
        }
        // Short waits, so a server that is stopping is noticed.
        let _ = stream.set_read_timeout(Some(left.min(Duration::from_secs(1))));
        match stream.read(&mut chunk) {
            Ok(0) => return Err(End::Closed),
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);
                return Ok(());
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(End::Closed),
        }
    }
}

fn is_token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// The head of a request and its length in bytes, `None` while it is incomplete, or the status
/// that refuses it.
pub(crate) fn parse(bytes: &[u8]) -> Result<Option<(Head, usize)>, u16> {
    // Empty lines before a request are allowed, and ignored.
    let skip = bytes
        .iter()
        .take_while(|&&b| b == b'\r' || b == b'\n')
        .count();
    let rest = &bytes[skip..];
    let window = &rest[..rest.len().min(MAX_HEAD)];
    let Some(end) = window.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if rest.len() >= MAX_HEAD {
            Err(431)
        } else {
            Ok(None)
        };
    };
    let text = std::str::from_utf8(&window[..end]).map_err(|_| 400u16)?;
    let mut lines = text.split("\r\n");
    let mut parts = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(400);
    };
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(400);
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(400);
    }
    if target.len() > MAX_TARGET {
        return Err(414);
    }
    if !target.starts_with('/') || !target.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return Err(400);
    }
    let mut head = Head {
        method: method.to_string(),
        close: version == "HTTP/1.0",
        ..Head::default()
    };
    let mut length = None;
    for line in lines {
        if head.headers.len() == MAX_HEADERS {
            return Err(431);
        }
        // A name that is not a token also refuses the old folded lines, which begin with a space.
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        if name.is_empty() || !name.bytes().all(is_token) {
            return Err(400);
        }
        if value.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f) {
            return Err(400);
        }
        let name = name.to_ascii_lowercase();
        let value = value.trim_matches([' ', '\t']).to_string();
        match name.as_str() {
            // Bodies come only with a length, so requests can never be smuggled in one.
            "transfer-encoding" => return Err(400),
            "content-length" => {
                let n = value
                    .parse::<usize>()
                    .ok()
                    .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or(400u16)?;
                if length.is_some_and(|l| l != n) {
                    return Err(400);
                }
                length = Some(n);
            }
            "connection" => {
                let close = value
                    .split(',')
                    .any(|v| v.trim().eq_ignore_ascii_case("close"));
                head.close |= close;
            }
            _ => {}
        }
        head.headers.push((name, value));
    }
    head.length = length.unwrap_or(0);
    let longest = match target {
        link::QUEUE if method == "POST" => MAX_QUEUE,
        link::SYNC if method == "POST" => link::MAX_SYNC,
        _ => MAX_BODY,
    };
    if head.length > longest {
        return Err(413);
    }
    if head.headers.iter().filter(|h| h.0 == "host").count() != 1 {
        return Err(400);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    head.path = path.to_string();
    head.query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .take(20)
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect();
    Ok(Some((head, skip + end + 4)))
}

fn hex_digit(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// Undoes the escapes of a query.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = match bytes[i..] {
            [b'%', a, b, ..] => hex_digit(a).zip(hex_digit(b)).map(|(a, b)| a * 16 + b),
            _ => None,
        };
        match (escaped, bytes[i]) {
            (Some(b), _) => {
                out.push(b);
                i += 3;
            }
            (None, b'+') => {
                out.push(b' ');
                i += 1;
            }
            (None, b) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The addresses a request may come from: this PC and the local network.
pub(crate) fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_loopback() || a.is_private() || a.is_link_local(),
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v4) => is_private(IpAddr::V4(v4)),
            None => a.is_loopback() || a.is_unicast_link_local() || a.is_unique_local(),
        },
    }
}

/// The browser must have asked for the address it connected to. A web site whose name was made to
/// point at this PC sends its own name, and is refused.
fn host_ok(host: Option<&str>, local: SocketAddr) -> bool {
    let Some(host) = host else {
        return false;
    };
    let port = local.port();
    host == format!("{}:{port}", local.ip())
        || local.ip().is_loopback() && host.eq_ignore_ascii_case(&format!("localhost:{port}"))
}

pub(crate) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn key_from_hex(text: &str) -> Option<Key> {
    let bytes = text.as_bytes();
    if bytes.len() != 32 {
        return None;
    }
    let mut key = [0; 16];
    for (k, pair) in key.iter_mut().zip(bytes.chunks(2)) {
        *k = hex_digit(pair[0])? * 16 + hex_digit(pair[1])?;
    }
    Some(key)
}

fn same_key(given: &str, key: &Key) -> bool {
    let Some(given) = key_from_hex(given) else {
        return false;
    };
    // Every byte is compared, so the time taken never tells how much of it matched.
    let difference = given.iter().zip(key).fold(0, |d, (a, b)| d | (a ^ b));
    std::hint::black_box(difference) == 0
}

/// 128 bits from the generator of the system.
pub(crate) fn random_key() -> Option<Key> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let mut key = [0; 16];
    // SAFETY: the buffer is as long as said and outlives the call; this flag needs no handle.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            key.as_mut_ptr(),
            key.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    (status == 0).then_some(key)
}

/// 6 digits from the same generator; 64 bits taken modulo a million leave no bias worth a guess.
fn random_code() -> Option<Code> {
    let bytes = random_key()?;
    let mut n = u64::from_le_bytes(bytes[..8].try_into().ok()?) % 1_000_000;
    let mut code = [0; 6];
    for d in code.iter_mut().rev() {
        *d = b'0' + (n % 10) as u8;
        n /= 10;
    }
    Some(code)
}

/// The code as typed: spaces are allowed, nothing else but 6 digits.
fn code_from_text(text: &str) -> Option<Code> {
    let digits: Vec<u8> = text.bytes().filter(|b| *b != b' ').collect();
    let code: Code = digits.try_into().ok()?;
    code.iter().all(u8::is_ascii_digit).then_some(code)
}

fn code_text(code: &Code) -> String {
    String::from_utf8_lossy(code).into_owned()
}

fn same_code(given: &Code, code: &Code) -> bool {
    let difference = given.iter().zip(code).fold(0, |d, (a, b)| d | (a ^ b));
    std::hint::black_box(difference) == 0
}

struct Response {
    status: u16,
    kind: &'static str,
    body: Vec<u8>,
    headers: Vec<String>,
    /// Sent after the body, straight from the file.
    file: Option<Piece>,
}

impl Response {
    fn new(status: u16, kind: &'static str, body: Vec<u8>) -> Response {
        Response {
            status,
            kind,
            body,
            headers: Vec::new(),
            file: None,
        }
    }

    fn text(status: u16, text: &str) -> Response {
        Response::new(status, "text/plain; charset=utf-8", text.into())
    }

    fn json(value: &impl Serialize) -> Response {
        let body = serde_json::to_vec(value).unwrap_or_default();
        Response::new(200, "application/json", body)
    }

    fn with(mut self, header: String) -> Response {
        self.headers.push(header);
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        303 => "See Other",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Content Too Large",
        414 => "URI Too Long",
        416 => "Range Not Satisfiable",
        421 => "Misdirected Request",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "",
    }
}

fn send(out: &mut impl Write, r: &Response, keep: bool, stop: &AtomicBool) -> std::io::Result<()> {
    let length = r.body.len() as u64 + r.file.as_ref().map_or(0, Piece::size);
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {length}\r\nConnection: {}\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n",
        r.status,
        reason(r.status),
        r.kind,
        if keep { "keep-alive" } else { "close" },
    );
    for h in &r.headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    if !r.headers.iter().any(|h| h.starts_with("Cache-Control")) {
        head.push_str("Cache-Control: no-store\r\n");
    }
    head.push_str("\r\n");
    let mut all = head.into_bytes();
    all.extend_from_slice(&r.body);
    out.write_all(&all)?;
    if let Some(piece) = &r.file {
        piece.send(out, stop)?;
    }
    out.flush()
}

const DENIED: &str = "<!doctype html><html lang=\"pt-BR\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>sixhz</title></head>\
<body style=\"margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
background:#131b1e;color:#eee9dd;font:20px/1.4 system-ui,sans-serif;text-align:center;padding:24px\">\
<p>Escaneie o código no sixhz</p></body></html>";

/// The short silence that unlocks the sound of a phone is made by the page, as `data:`.
const SECURITY: &str = "Content-Security-Policy: default-src 'none'; img-src 'self' data:; \
media-src 'self' data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; \
frame-ancestors 'none'";

/// Asks for the code; `{message}` is replaced by the reason it is asked again, if any.
const ENTER: &str = "<!doctype html><html lang=\"pt-BR\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>sixhz</title></head>\
<body style=\"margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
background:#131b1e;color:#eee9dd;font:18px/1.4 system-ui,sans-serif;text-align:center;padding:24px\">\
<form method=\"post\" action=\"/\" style=\"display:flex;flex-direction:column;gap:16px;width:100%;max-width:320px\">\
<label for=\"code\">Digite o código que aparece no sixhz, em Ajustes</label>\
<input id=\"code\" name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" pattern=\"[0-9 ]*\" \
maxlength=\"7\" required autofocus style=\"height:56px;border-radius:12px;border:1px solid #2b3a40;\
background:#1d282c;color:#eee9dd;font:600 28px system-ui,sans-serif;letter-spacing:.2em;text-align:center\">\
<p style=\"margin:0;color:#f08a5d;min-height:1.4em\">{message}</p>\
<button style=\"height:52px;border:0;border-radius:26px;background:#f08a5d;color:#0d1316;\
font:600 18px system-ui,sans-serif\">Entrar</button></form></body></html>";

const ENTER_SECURITY: &str = "Content-Security-Policy: default-src 'none'; \
style-src 'unsafe-inline'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

fn enter_page(status: u16, message: &str) -> Response {
    let body = ENTER.replace("{message}", message);
    Response::new(status, "text/html; charset=utf-8", body.into()).with(ENTER_SECURITY.into())
}

/// The code typed on the device gives it the same cookie as the link of the QR code.
fn enter(head: &Head, peer: IpAddr, shared: &Shared, now: Instant) -> Response {
    // A form on another site may post here, but its browser says where it came from.
    // Older browsers, such as a game console's, send neither header: they are let through, since
    // a post still needs the code and wrong ones are counted.
    let here = format!("http://{}", head.header("host").unwrap_or_default());
    let from_here = |value: &str| value == here || value.starts_with(&format!("{here}/"));
    let origin = head.header("origin").filter(|o| *o != "null");
    let referer = head.header("referer");
    if !origin.or(referer).is_none_or(from_here) {
        return Response::text(403, "Pedido recusado");
    }
    let mut guard = lock(&shared.guard);
    if let Some(wait) = guard.wait(peer, now) {
        let seconds = wait.as_secs_f64().ceil() as u64;
        let text = format!("Muitas tentativas. Tente de novo em {seconds} s");
        return enter_page(429, &text);
    }
    let typed = form_value(&head.body, "code").and_then(|c| code_from_text(&c));
    if !typed.is_some_and(|c| same_code(&c, &lock(&shared.code))) {
        guard.miss(peer, now);
        return enter_page(403, "Código errado");
    }
    guard.hit(peer);
    // The key also goes in the address, for browsers that keep no cookies, such as a console's.
    let key = to_hex(&*lock(&shared.key));
    Response::new(303, "text/plain; charset=utf-8", Vec::new())
        .with(format!("Location: /?k={key}"))
        .with(key_cookie(shared))
}

/// A field of a form sent as `a=1&b=2`; a space may come as `+`.
fn form_value(body: &[u8], name: &str) -> Option<String> {
    let body = std::str::from_utf8(body).ok()?;
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|pair| pair.0 == name)
        .map(|pair| pair.1.replace('+', " ").replace("%20", " "))
}

fn key_cookie(shared: &Shared) -> String {
    let key = to_hex(&*lock(&shared.key));
    format!("Set-Cookie: {COOKIE}={key}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict")
}

fn route(head: &Head, local: SocketAddr, peer: IpAddr, shared: &Shared) -> Response {
    if !host_ok(head.header("host"), local) {
        return Response::text(421, "Endereço não reconhecido");
    }
    // The logo, which phones fetch for the home screen without cookies, is no secret.
    if head.path == "/icon.png" && head.method == "GET" {
        return Response::new(200, "image/png", ICON.to_vec())
            .with("Cache-Control: max-age=86400".into());
    }
    if head.path == "/" && head.method == "POST" {
        return enter(head, peer, shared, Instant::now());
    }
    // A page that keeps no cookie sends the key with every request instead.
    let by_key = head.param("k").is_some_and(|k| shared.key_matches(k));
    let by_link = by_key && head.path == "/";
    if !by_key && !head.cookie().is_some_and(|k| shared.key_matches(k)) {
        if head.path == "/" && head.method == "GET" {
            return enter_page(200, "");
        }
        return Response::new(403, "text/html; charset=utf-8", DENIED.into());
    }
    lock(&shared.seen).insert(peer, Instant::now());
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/") => page(shared, by_link),
        ("GET", "/manifest.webmanifest") => manifest(shared),
        ("GET", link::STATE) => state(head, shared),
        ("GET", link::QUEUE) => Response::json(&whole_queue(shared)),
        ("GET", "/api/search") => search(head, shared),
        ("GET", link::LIBRARY) => Response::json(&shared.catalog().listing()),
        ("GET", path) if path.starts_with(link::FILE) => file(head, shared),
        ("GET", path) if path.starts_with(link::WORDS) => words(head, shared),
        ("GET", path) if path.starts_with(link::COVER) => cover(head, shared),
        ("GET", path) if path.starts_with("/media/") => media(head, shared),
        ("POST", path) if path.starts_with("/api/") => command(head, &path[5..], peer, shared),
        _ => Response::text(404, "Não encontrado"),
    }
}

/// A track for the page that plays the music: only one the player gave it, by the address it
/// was given, and in any range.
fn media(head: &Head, shared: &Shared) -> Response {
    let shelf = lock(&shared.listener).as_ref().map(|l| l.shelf.clone());
    let token = (head.path.strip_prefix("/media/"))
        .and_then(|rest| rest.split_once('/'))
        .map(|(token, _)| token);
    let (Some(shelf), Some(token)) = (shelf, token) else {
        return Response::text(404, "Não encontrado");
    };
    served(shelf.piece(token, head.header("range")))
}

/// The bytes of a track a range asked for, or why there are none.
fn served(piece: Result<Piece, Refusal>) -> Response {
    match piece {
        Ok(piece) => {
            let mut response = Response::new(piece.status(), piece.kind, Vec::new());
            response.headers = piece.headers();
            response.file = Some(piece);
            response
        }
        Err(Refusal::Outside(length)) => {
            Response::text(416, "Fora do arquivo").with(format!("Content-Range: bytes */{length}"))
        }
        Err(Refusal::Missing) => Response::text(404, "Não encontrado"),
    }
}

/// A file of the library for the phone app, as it is: the phone decodes every format this PC
/// plays. Only a track of the catalog, never a path from the request, and in any range.
fn file(head: &Head, shared: &Shared) -> Response {
    let Some(path) = path_of(head, link::FILE, shared) else {
        return Response::text(404, "Não encontrado");
    };
    let range = head.header("range");
    served(Piece::open(&path, "application/octet-stream", range))
}

/// The file behind the token in the address of a request.
fn path_of(head: &Head, before: &str, shared: &Shared) -> Option<PathBuf> {
    let token = (head.path.strip_prefix(before)).filter(|t| t.len() == 16)?;
    let token = u64::from_str_radix(token, 16).ok()?;
    let catalog = shared.catalog();
    Some(catalog.tracks.get(&token)?.id.path()?.to_path_buf())
}

/// The words of a track that are on this PC, in a file or in its tags.
fn words(head: &Head, shared: &Shared) -> Response {
    let Some(path) = path_of(head, link::WORDS, shared) else {
        return Response::text(404, "Não encontrado");
    };
    // A file that makes the tag reader panic just has no lyrics.
    let found = std::panic::catch_unwind(|| crate::words::local(&path));
    Response::json(&found.ok().flatten().map(|l| l.words))
}

fn page(shared: &Shared, by_link: bool) -> Response {
    let response =
        Response::new(200, "text/html; charset=utf-8", PAGE.into()).with(SECURITY.into());
    if !by_link {
        return response;
    }
    // From now on the browser proves itself with the cookie, and the page drops the key from the address.
    response.with(key_cookie(shared))
}

fn manifest(shared: &Shared) -> Response {
    let key = to_hex(&*lock(&shared.key));
    let bg = lock(&shared.news).state.colors.side.clone();
    let bg = if bg.is_empty() { "#0d1316".into() } else { bg };
    let value = serde_json::json!({
        "name": "sixhz",
        "short_name": "sixhz",
        // Home screen apps may not share the browser's cookies, so they start with the key.
        "start_url": format!("/?k={key}"),
        "scope": "/",
        "display": "standalone",
        "background_color": bg,
        "theme_color": bg,
        "icons": [{ "src": "/icon.png", "sizes": "256x256", "type": "image/png" }],
    });
    let mut response = Response::json(&value);
    response.kind = "application/manifest+json";
    response
}

/// Answers at once when the device is behind, or waits for news when it is up to date. The page
/// that plays says where it is, which also tells that it is still there.
fn state(head: &Head, shared: &Shared) -> Response {
    shared.hear(head, false);
    let mut news = lock(&shared.news);
    if let Some(known) = head.param("v").and_then(|v| v.parse::<u64>().ok()) {
        news = match shared
            .changed
            .wait_timeout_while(news, shared.limits.poll, |n| {
                n.version == known && !shared.stop.load(SeqCst)
            }) {
            Ok((news, _)) => news,
            Err(e) => e.into_inner().0,
        };
    }
    Response::json(&news.sent())
}

/// The play queue for the phone app, which can go on with it from where it is. Tracks are named as
/// in [`Catalog`], and one that is not in the library only by its title.
fn whole_queue(shared: &Shared) -> link::Queue {
    let catalog = shared.catalog();
    let news = lock(&shared.news);
    let entries = news.queue.clone();
    let uid = news.state.track.as_ref().map(|t| t.uid);
    let mut queue = link::Queue {
        tracks: Vec::with_capacity(entries.len()),
        current: entries.iter().position(|e| Some(e.uid) == uid),
        position: news.position(),
        playing: news.state.playing,
        shuffle: news.state.shuffle,
        repeat: match news.state.repeat {
            "all" => Repeat::All,
            "one" => Repeat::One,
            _ => Repeat::Off,
        },
    };
    drop(news);
    for e in entries.iter() {
        let token = lasting_token(&catalog.key, &e.track.id);
        let known = catalog.tracks.contains_key(&token);
        queue.tracks.push(link::Queued {
            id: if known {
                format!("{token:016x}")
            } else {
                String::new()
            },
            ord: e.ord(),
            uid: e.uid,
            title: e.track.title.clone(),
            artist: e.track.artist.clone(),
        });
    }
    queue
}

/// The queue the phone sent, with the files its tokens name. Those of no file of the library are
/// left out when it is put to use. None when it makes no sense or names nothing.
fn taken_queue(body: &[u8], shared: &Shared) -> Option<Command> {
    let queue: link::Queue = serde_json::from_slice(body).ok()?;
    let catalog = shared.catalog();
    let file = |token: &str| {
        let token = u64::from_str_radix(token, 16).ok()?;
        Some(catalog.tracks.get(&token)?.id.clone())
    };
    // Far more than any place in a queue, and far from overflowing.
    let place = |ord: u64| ord.min(u32::MAX.into());
    let tracks: Vec<(TrackId, u64)> = (queue.tracks.iter())
        .map(|t| (file(&t.id).unwrap_or_default(), place(t.ord)))
        .collect();
    let known = tracks.iter().any(|t| t.0 != TrackId::default());
    let saved = SavedQueue {
        tracks,
        current: queue.current,
        position: queue.position,
        shuffle: queue.shuffle,
        repeat: queue.repeat,
        auto: Vec::new(),
    };
    (known && queue.position.is_finite()).then_some(Command::Queue(saved, queue.playing))
}

#[derive(Serialize)]
struct Found {
    albums: Vec<FoundAlbum>,
    tracks: Vec<FoundTrack>,
}

#[derive(Serialize)]
struct FoundAlbum {
    id: String,
    title: String,
    artist: String,
    cover: String,
}

#[derive(Serialize)]
struct FoundTrack {
    id: String,
    title: String,
    artist: String,
    album: String,
    cover: String,
}

fn search(head: &Head, shared: &Shared) -> Response {
    let query: String = head
        .param("q")
        .unwrap_or_default()
        .chars()
        .take(100)
        .collect();
    let lib = lock(&shared.news).lib.clone();
    let mut ids = Vec::new();
    let mut name = |id: TrackId| {
        let token = shared.token(&id);
        ids.push((token, id));
        token
    };
    let mut found = Found {
        albums: Vec::new(),
        tracks: Vec::new(),
    };
    if !query.trim().is_empty() {
        for i in lib.search_albums(&query).into_iter().take(12) {
            let album = &lib.albums[i];
            let token = name(album.cover_key().clone());
            found.albums.push(FoundAlbum {
                id: format!("{token:016x}"),
                title: album.title.clone(),
                artist: album.artist.clone(),
                cover: shared.cover_url(token, true),
            });
        }
        for t in lib.search_tracks(&query).into_iter().take(30) {
            let token = name(t.id.clone());
            let cover = name(cover_key(&lib, &t));
            found.tracks.push(FoundTrack {
                id: format!("{token:016x}"),
                title: t.title.clone(),
                artist: t.artist.clone(),
                album: t.album.clone(),
                cover: shared.cover_url(cover, true),
            });
        }
    }
    shared.register(ids.into_iter());
    Response::json(&found)
}

/// A cover sized for phones, made from the track's image and kept for a while.
fn cover(head: &Head, shared: &Shared) -> Response {
    let token = head
        .path
        .strip_prefix("/cover/")
        .filter(|t| t.len() == 16)
        .and_then(|t| u64::from_str_radix(t, 16).ok());
    let Some((token, id)) = token.and_then(|t| Some((t, shared.find(t)?))) else {
        return Response::text(404, "Não encontrado");
    };
    let small = head.param("s").is_some();
    let cached = lock(&shared.covers)
        .iter()
        .find(|c| c.0 == token && c.1 == small)
        .map(|c| c.2.clone());
    let bytes = cached.unwrap_or_else(|| {
        let size = if small { SMALL_COVER } else { LARGE_COVER };
        let bytes = shared
            .sources
            .cover(&id)
            .and_then(|raw| encode_cover(&raw, size))
            .map(Arc::new);
        let mut covers = lock(&shared.covers);
        covers.push_back((token, small, bytes.clone()));
        if covers.len() > KEEP_COVERS {
            covers.pop_front();
        }
        bytes
    });
    match bytes {
        Some(b) => Response::new(200, "image/jpeg", b.to_vec())
            .with("Cache-Control: private, max-age=86400".into()),
        None => Response::text(404, "Sem capa"),
    }
}

pub(crate) fn encode_cover(raw: &[u8], size: u32) -> Option<Vec<u8>> {
    let image = image::load_from_memory(raw).ok()?;
    let image = image
        .resize_to_fill(size, size, image::imageops::FilterType::CatmullRom)
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&image)
        .ok()?;
    Some(out)
}

fn command(head: &Head, name: &str, peer: IpAddr, shared: &Shared) -> Response {
    // A form on another page cannot add this header, and a script there may not.
    if head.header("x-sixhz") != Some("1") {
        return Response::text(403, "Pedido recusado");
    }
    if name == "heard" {
        if !shared.hear(head, true) {
            return Response::text(409, "Outro aparelho toca a música");
        }
        return Response::json(&serde_json::json!({ "ok": true }));
    }
    if name == "sync" {
        return sync(head, shared);
    }
    // Made by the page for itself; it names the device, never a file.
    let tab = (head.param("tab"))
        .filter(|t| (1..=32).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric()));
    let number = |k| {
        head.param(k)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    let named = || {
        head.param("id")
            .filter(|t| t.len() == 16)
            .and_then(|t| u64::from_str_radix(t, 16).ok())
            .and_then(|t| shared.find(t))
    };
    let how = match head.param("how") {
        Some("next") => How::Next,
        Some("add") => How::Add,
        _ => How::Play,
    };
    let command = match name {
        "toggle" => Some(Command::Toggle),
        "pause" => Some(Command::Pause),
        "queue" => taken_queue(&head.body, shared),
        "next" => Some(Command::Next),
        "previous" => Some(Command::Previous),
        "seek" => number("to").map(|s| Command::Seek(s.max(0.0))),
        "volume" => number("to").map(|v| Command::Volume(v.clamp(0.0, 1.0) as f32)),
        "shuffle" => head.param("on").map(|v| Command::Shuffle(v == "1")),
        "repeat" => match head.param("mode") {
            Some("off") => Some(Command::Repeat(Repeat::Off)),
            Some("all") => Some(Command::Repeat(Repeat::All)),
            Some("one") => Some(Command::Repeat(Repeat::One)),
            _ => None,
        },
        "play" => head
            .param("uid")
            .and_then(|u| u.parse().ok())
            .map(Command::Entry),
        "favorite" => Some(Command::Favorite),
        "album" => named().map(|id| Command::Album(id, how)),
        "track" => named().map(|id| Command::Track(id, how)),
        "listen" if head.param("on") == Some("1") => tab.map(|tab| {
            Command::Listen(Page {
                tab: tab.to_string(),
                name: device_name(head.header("user-agent").unwrap_or_default()),
                peer,
                plays: Kinds::parse(head.param("can").unwrap_or_default()),
            })
        }),
        "listen" => tab.map(|tab| Command::Quiet(tab.to_string())),
        _ => return Response::text(404, "Não encontrado"),
    };
    let Some(command) = command else {
        return Response::text(400, "Pedido inválido");
    };
    if shared.commands.send(command).is_err() {
        return Response::text(503, "O sixhz está fechando");
    }
    if let Some(ctx) = &shared.ctx {
        ctx.request_repaint();
    }
    Response::json(&serde_json::json!({ "ok": true }))
}

/// Hands the lists of the phone to the app and waits for what both have from now on.
fn sync(head: &Head, shared: &Shared) -> Response {
    let Ok(ask) = serde_json::from_slice::<Ask>(&head.body) else {
        return Response::text(400, "Pedido inválido");
    };
    let (tx, rx) = mpsc::channel();
    let command = Command::Sync(Box::new(ask), Reply(tx));
    if shared.commands.send(command).is_err() {
        return Response::text(503, "O sixhz está fechando");
    }
    if let Some(ctx) = &shared.ctx {
        ctx.request_repaint();
    }
    // The phone sends it all again when this comes too late, and nothing counts twice.
    match rx.recv_timeout(shared.limits.request) {
        Ok(answer) => Response::json(&answer),
        Err(_) => Response::text(503, "Ocupado"),
    }
}

/// What the listener calls the device, from what its browser says it is, to follow "No" or "do".
fn device_name(agent: &str) -> String {
    let name = if agent.contains("Nintendo Switch") {
        "Nintendo Switch"
    } else if agent.contains("iPhone") {
        "iPhone"
    } else if agent.contains("iPad") {
        "iPad"
    } else if agent.contains("Android") && agent.contains("Mobile") {
        "celular Android"
    } else if agent.contains("Android") {
        "tablet Android"
    } else if agent.contains("CrOS") {
        "Chromebook"
    } else if agent.contains("Macintosh") {
        "Mac"
    } else if agent.contains("Windows") {
        "computador com Windows"
    } else {
        "navegador"
    };
    name.into()
}

/// An IPv4 address of this PC, and whether its network has a way out.
#[derive(Clone, Copy)]
pub(crate) struct Candidate {
    pub(crate) address: Ipv4Addr,
    pub(crate) gateway: bool,
}

/// The address the phone can reach: on the local network and, best, the one with a gateway, which
/// is the Wi-Fi or the cable rather than a virtual network.
fn pick(list: &[Candidate]) -> Option<Ipv4Addr> {
    let rank = |c: &Candidate| match (c.address.is_private(), c.gateway) {
        (true, true) => 0,
        (true, false) => 1,
        _ if c.address.is_link_local() => 2,
        _ => 3,
    };
    list.iter()
        .filter(|c| rank(c) < 3)
        .min_by_key(|c| rank(c))
        .map(|c| c.address)
}

fn lan_address() -> Option<Ipv4Addr> {
    pick(&adapters())
}

pub(crate) fn adapters() -> Vec<Candidate> {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_GATEWAYS;
    let mut size: u32 = 16 * 1024;
    for _ in 0..3 {
        // u64 keeps the structures aligned.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the buffer is `size` bytes long, aligned, and outlives the call.
        let result = unsafe {
            GetAdaptersAddresses(AF_INET as u32, flags, std::ptr::null(), first, &mut size)
        };
        if result == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if result != 0 {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut adapter = first.cast_const();
        // SAFETY: Windows filled the buffer with a list of adapters, each with a list of
        // addresses; every pointer is either null or points inside the buffer, which is alive.
        unsafe {
            while let Some(a) = adapter.as_ref() {
                if a.OperStatus == IfOperStatusUp && a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                    let gateway = !a.FirstGatewayAddress.is_null();
                    let mut unicast = a.FirstUnicastAddress.cast_const();
                    while let Some(u) = unicast.as_ref() {
                        let socket = u.Address;
                        let long_enough =
                            socket.iSockaddrLength as usize >= std::mem::size_of::<SOCKADDR_IN>();
                        if let Some(sa) = socket.lpSockaddr.cast::<SOCKADDR_IN>().as_ref()
                            && long_enough
                            && sa.sin_family == AF_INET
                        {
                            let address = Ipv4Addr::from(sa.sin_addr.S_un.S_addr.to_ne_bytes());
                            found.push(Candidate { address, gateway });
                        }
                        unicast = u.Next;
                    }
                }
                adapter = a.Next;
            }
        }
        return found;
    }
    Vec::new()
}

/// The modules of a QR code, row by row; true is dark.
struct Qr {
    width: usize,
    dark: Vec<bool>,
}

fn qr(text: &str) -> Option<Qr> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
    Some(Qr {
        width: code.width(),
        dark: code
            .to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect(),
    })
}

/// Dark on white whatever the theme, with the quiet zone readers need, on whole pixels so every
/// module is sharp.
fn paint_qr(ui: &mut Ui, code: &Qr, side: f32) {
    const QUIET: usize = 4;
    let modules = code.width + 2 * QUIET;
    let ppp = ui.ctx().pixels_per_point();
    let pixels = (side * ppp / modules as f32).floor().max(2.0);
    let cell = pixels / ppp;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::splat(cell * modules as f32), Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Image,
            true,
            "Código para abrir o controle no celular",
        )
    });
    let snap = |v: f32| (v * ppp).round() / ppp;
    let origin = pos2(snap(rect.left()), snap(rect.top()));
    let painter = ui.painter();
    painter.rect_filled(
        Rect::from_min_size(origin, rect.size()),
        6.0,
        Color32::WHITE,
    );
    let ink = Color32::from_rgb(0x11, 0x11, 0x11);
    for (y, row) in code.dark.chunks(code.width).enumerate() {
        let mut x = 0;
        while x < row.len() {
            if !row[x] {
                x += 1;
                continue;
            }
            // One shape for each run of dark modules, so no seams show between them.
            let start = x;
            while x < row.len() && row[x] {
                x += 1;
            }
            let min = origin + vec2((start + QUIET) as f32, (y + QUIET) as f32) * cell;
            let size = vec2((x - start) as f32, 1.0) * cell;
            painter.rect_filled(Rect::from_min_size(min, size), 0.0, ink);
        }
    }
}

enum Status {
    Off,
    Starting,
    Failed(String),
    NoNetwork,
    Ready {
        /// The address, without the key.
        address: String,
        devices: usize,
    },
}

impl Remote {
    /// The covers are read again on the devices too, as in the app.
    pub fn forget_covers(&self) {
        if let Some(server) = &self.server {
            server.shared.forget_covers();
        }
    }

    fn status(&self) -> Status {
        if let Some(why) = &self.failed {
            return Status::Failed(why.clone());
        }
        let Some(server) = &self.server else {
            return Status::Off;
        };
        let bound = lock(&server.shared.bound).clone();
        match bound {
            None => Status::Starting,
            Some(Err(why)) => Status::Failed(why),
            Some(Ok(port)) => match *lock(&server.shared.lan) {
                None => Status::NoNetwork,
                Some(ip) => Status::Ready {
                    address: format!("http://{ip}:{port}"),
                    devices: server.shared.devices(),
                },
            },
        }
    }
}

/// A new key and a new code: the links already opened stop working.
fn renew(app: &mut App) {
    let (Some(key), Some(code)) = (random_key(), random_code()) else {
        return;
    };
    app.settings.remote.key = to_hex(&key);
    app.settings.remote.code = code_text(&code);
    app.remote.dirty = true;
    let_pages_go(app);
    if let Some(server) = &app.remote.server {
        *lock(&server.shared.key) = key;
        *lock(&server.shared.code) = code;
        lock(&server.shared.seen).clear();
    }
}

/// The section of the settings page.
pub fn settings(app: &mut App, ui: &mut Ui) {
    ui.add_space(24.0);
    ui.label(RichText::new("Controle pelo celular").font(bold(16.0)));
    let mut on = app.settings.remote.on;
    if ui
        .checkbox(&mut on, "Controlar o sixhz pelo celular")
        .clicked()
    {
        app.settings.remote.on = on;
        app.remote.failed = None;
        app.remote.dirty = true;
        ui.ctx().request_repaint();
    }
    note(
        ui,
        "Troque a música pelo navegador de um celular, tablet ou computador na mesma rede, \
         sem instalar nada. Com “Ouvir neste aparelho” ligado, a música toca nele.",
    );
    if !on {
        return;
    }
    listening_here(app, ui);
    // The connected devices and the start of the server show up without a click.
    ui.ctx().request_repaint_after(Duration::from_secs(1));
    ui.add_space(12.0);
    match app.remote.status() {
        Status::Off | Status::Starting => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0).color(theme().accent));
                ui.label(RichText::new("Ligando…").color(theme().muted));
            });
        }
        Status::Failed(why) => {
            let text = format!("Não foi possível ligar o controle: {why}");
            ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
        }
        Status::NoNetwork => {
            let text = "Este computador não está em uma rede. Conecte-o ao Wi-Fi ou a um cabo.";
            ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
        }
        Status::Ready { address, devices } => ready(app, ui, address, devices),
    }
    ui.add_space(10.0);
    note(
        ui,
        "Na primeira vez, o Windows pode perguntar se o sixhz pode usar a rede. \
         Permita em redes privadas.",
    );
}

/// The device whose browser plays the music, if one does, and the way back.
fn listening_here(app: &mut App, ui: &mut Ui) {
    let Some(device) = app.player.casting().filter(|d| d.browser) else {
        return;
    };
    let text = format!("A música está tocando no {}.", device.name);
    ui.add_space(12.0);
    ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
    ui.add_space(6.0);
    if secondary_button(ui, icon::VOLUME, "Voltar a tocar no PC").clicked() {
        let (device, exclusive) = (app.settings.device.clone(), app.settings.exclusive);
        app.actions.push(Action::SetOutput(device, exclusive));
    }
}

fn ready(app: &mut App, ui: &mut Ui, address: String, devices: usize) {
    let link = format!("{address}/?k={}", app.settings.remote.key);
    if app.remote.code.as_ref().is_none_or(|c| c.0 != link) {
        app.remote.code = qr(&link).map(|code| (link.clone(), code));
    }
    ui.horizontal_top(|ui| {
        if let Some((_, code)) = &app.remote.code {
            paint_qr(ui, code, 176.0);
            ui.add_space(18.0);
        }
        // Text in a row does not wrap by itself: it is given the room beside the code.
        let room = ui.available_width() - 2.0 * ui.spacing().item_spacing.x;
        ui.vertical(|ui| {
            ui.set_max_width(room);
            let text = "Abra a câmera do celular e aponte para o código. \
                        O celular precisa estar no mesmo Wi-Fi.";
            ui.add(egui::Label::new(RichText::new(text).size(14.5)).wrap());
            ui.add_space(8.0);
            let connected = match devices {
                0 => "Nenhum aparelho conectado agora".to_string(),
                n => count(n, "aparelho conectado", "aparelhos conectados"),
            };
            ui.label(RichText::new(connected).color(theme().muted));
            ui.add_space(8.0);
            if secondary_button(ui, icon::REFRESH, "Trocar código").clicked() {
                renew(app);
            }
            note(
                ui,
                "Os aparelhos que já abriram o link vão precisar ler o código de novo.",
            );
        });
    });
    ui.add_space(12.0);
    let code = &app.settings.remote.code;
    let spaced = format!(
        "{} {}",
        &code[..3.min(code.len())],
        &code[3.min(code.len())..]
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Ou digite o código").size(14.5));
        ui.label(RichText::new(spaced).font(bold(26.0)).color(theme().accent));
        ui.label(RichText::new("em").size(14.5));
        ui.label(RichText::new(address).font(body(14.5)));
    });
    note(
        ui,
        "No sixhz para Android, abra “No PC” e digite o mesmo código para ouvir as músicas \
         deste computador no celular. Com isto ligado, as playlists, as favoritas, as notas e o \
         que você ouve ficam iguais nos dois sozinhos.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    const KEY: &str = "00112233445566778899aabbccddeeff";

    fn parsed(text: &str) -> Result<Option<(Head, usize)>, u16> {
        parse(text.as_bytes())
    }

    #[test]
    fn a_request_is_read_with_its_query_headers_and_length() {
        let text = "\r\nGET /api/search?q=Caf%C3%A9+da+manh%C3%A3&x HTTP/1.1\r\nHost: 10.0.0.2:6600\r\n\
                    Cookie: a=b; sixhz=abc\r\nContent-Length: 3\r\n\r\nxyzGET";
        let (head, used) = parsed(text).unwrap().unwrap();
        assert_eq!(head.method, "GET");
        assert_eq!(head.path, "/api/search");
        assert_eq!(head.param("q"), Some("Café da manhã"));
        assert_eq!(head.param("x"), Some(""));
        assert_eq!(head.header("host"), Some("10.0.0.2:6600"));
        assert_eq!(head.cookie(), Some("abc"));
        assert_eq!(head.length, 3);
        assert!(!head.close);
        assert_eq!(&text.as_bytes()[used..], b"xyzGET");
        assert!(parsed("GET / HTTP/1.1\r\nHost: a\r\n").unwrap().is_none());
    }

    #[test]
    fn bad_requests_are_refused() {
        for bad in [
            "GET /\r\nHost: a\r\n\r\n",
            "GET / HTTP/2\r\nHost: a\r\n\r\n",
            "get / HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET  / HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET http://a/ HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET /\u{e9} HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET / HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\nNo colon\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\n folded\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\nX: a\rb\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: +1\r\n\r\n",
        ] {
            assert_eq!(parsed(bad).err(), Some(400), "{bad:?}");
        }
        let mut invalid = b"GET / HTTP/1.1\r\nHost: a\r\nX: ".to_vec();
        invalid.extend([0xff, 0xfe]);
        invalid.extend(b"\r\n\r\n");
        assert_eq!(parse(&invalid).err(), Some(400));
    }

    #[test]
    fn huge_requests_are_refused_before_they_are_read_whole() {
        let long_line = format!("GET / HTTP/1.1\r\nHost: a\r\nX: {}", "a".repeat(MAX_HEAD));
        assert_eq!(parsed(&long_line).err(), Some(431));
        let many: String = (0..=MAX_HEADERS).map(|i| format!("X{i}: 1\r\n")).collect();
        assert_eq!(
            parsed(&format!("GET / HTTP/1.1\r\nHost: a\r\n{many}\r\n")).err(),
            Some(431)
        );
        let target = format!(
            "GET /{} HTTP/1.1\r\nHost: a\r\n\r\n",
            "a".repeat(MAX_TARGET)
        );
        assert_eq!(parsed(&target).err(), Some(414));
        let body = format!(
            "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert_eq!(parsed(&body).err(), Some(413));
    }

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (client, listener.accept().unwrap().0)
    }

    #[test]
    fn a_request_sent_too_slowly_is_cut_off() {
        let limits = Limits {
            request: Duration::from_millis(300),
            idle: Duration::from_millis(200),
            ..LIMITS
        };
        let stop = AtomicBool::new(false);
        // Byte by byte, never finishing: it must end at the deadline, not at the last byte.
        let (mut client, mut server) = pair();
        let writer = std::thread::spawn(move || {
            for b in b"GET / HTTP/1.1\r\nHost: a\r\nX-Slow: 1111111111111111" {
                if client.write_all(&[*b]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let start = Instant::now();
        let mut buffer = Vec::new();
        let result = next_request(&mut server, &mut buffer, &limits, &stop, &|_| true);
        assert_eq!(result.err(), Some(End::Slow));
        assert!(start.elapsed() < Duration::from_millis(900));
        drop(server);
        writer.join().unwrap();

        // Silent: the connection is closed after the idle time.
        let (_client, mut server) = pair();
        let start = Instant::now();
        let result = next_request(&mut server, &mut Vec::new(), &limits, &stop, &|_| true);
        assert_eq!(result.err(), Some(End::Closed));
        assert!(start.elapsed() < Duration::from_millis(800));

        // Two requests in one packet are both read.
        let (mut client, mut server) = pair();
        client
            .write_all(b"GET /a HTTP/1.1\r\nHost: h\r\n\r\nGET /b HTTP/1.1\r\nHost: h\r\n\r\n")
            .unwrap();
        let mut buffer = Vec::new();
        let first = next_request(&mut server, &mut buffer, &limits, &stop, &|_| true).unwrap();
        let second = next_request(&mut server, &mut buffer, &limits, &stop, &|_| true).unwrap();
        assert_eq!((first.path.as_str(), second.path.as_str()), ("/a", "/b"));
    }

    #[test]
    fn only_the_exact_key_is_accepted() {
        let key = key_from_hex(KEY).unwrap();
        assert!(same_key(KEY, &key));
        assert!(same_key(&KEY.to_uppercase(), &key));
        assert!(!same_key("00112233445566778899aabbccddeef0", &key));
        assert!(!same_key(&KEY[..31], &key));
        assert!(!same_key(&format!("{KEY}0"), &key));
        assert!(!same_key("+0112233445566778899aabbccddeeff", &key));
        assert!(!same_key("", &key));
        assert_eq!(to_hex(&key), KEY);
        let (a, b) = (random_key().unwrap(), random_key().unwrap());
        assert_ne!(a, b);
    }

    #[test]
    fn only_addresses_of_the_local_network_may_connect() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.9",
            "172.31.255.1",
            "192.168.0.10",
        ] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_private("169.254.10.1".parse().unwrap()));
        for ip in [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "192.169.0.1",
            "0.0.0.0",
        ] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["::1", "fe80::1", "fd12:3456::1", "::ffff:192.168.1.2"] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["2001:db8::1", "::ffff:8.8.8.8", "ff02::1"] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
        assert!(!is_private(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
    }

    #[test]
    fn the_host_must_be_the_address_that_was_connected_to() {
        let lan: SocketAddr = "192.168.0.5:6600".parse().unwrap();
        assert!(host_ok(Some("192.168.0.5:6600"), lan));
        assert!(!host_ok(Some("192.168.0.5:6601"), lan));
        assert!(!host_ok(Some("192.168.0.5"), lan));
        assert!(!host_ok(Some("evil.example:6600"), lan));
        assert!(!host_ok(Some("localhost:6600"), lan));
        assert!(!host_ok(None, lan));
        let home: SocketAddr = "127.0.0.1:6600".parse().unwrap();
        assert!(host_ok(Some("localhost:6600"), home));
        assert!(host_ok(Some("127.0.0.1:6600"), home));
    }

    #[test]
    fn the_address_shown_is_the_one_of_the_real_network() {
        let c = |a: &str, gateway| Candidate {
            address: a.parse().unwrap(),
            gateway,
        };
        let list = [
            c("169.254.3.4", false),
            c("172.24.0.1", false),
            c("192.168.1.20", true),
        ];
        assert_eq!(pick(&list), Some("192.168.1.20".parse().unwrap()));
        assert_eq!(pick(&list[..2]), Some("172.24.0.1".parse().unwrap()));
        assert_eq!(pick(&list[..1]), Some("169.254.3.4".parse().unwrap()));
        assert_eq!(pick(&[c("8.8.8.8", true)]), None);
    }

    #[test]
    fn the_code_has_the_size_and_the_corner_marks_of_a_qr_code() {
        let link = format!("http://192.168.100.200:6619/?k={KEY}");
        let code = qr(&link).unwrap();
        // The longest link, 63 characters at level M: the digits of the address are packed
        // tighter than bytes, so it fits version 4, 17 + 4 × 4 modules.
        assert_eq!(code.width, 33);
        assert_eq!(code.dark.len(), 33 * 33);
        let at = |x: usize, y: usize| code.dark[y * code.width + x];
        for (cx, cy) in [(0, 0), (code.width - 7, 0), (0, code.width - 7)] {
            for y in 0..7 {
                for x in 0..7 {
                    let ring = x == 0 || y == 0 || x == 6 || y == 6;
                    let center = (2..5).contains(&x) && (2..5).contains(&y);
                    assert_eq!(at(cx + x, cy + y), ring || center, "finder at {cx},{cy}");
                }
            }
        }
        // The timing line between the finders alternates.
        for x in 8..code.width - 8 {
            assert_eq!(at(x, 6), x % 2 == 0);
        }
    }

    fn test_server(limits: Limits) -> (Server, u16) {
        test_server_with(limits, Sources::new(Vec::new()))
    }

    fn test_server_with(limits: Limits, sources: Sources) -> (Server, u16) {
        let server = Server::start(Config {
            address: Ipv4Addr::LOCALHOST,
            ports: vec![0],
            finder: 0,
            key: key_from_hex(KEY).unwrap(),
            code: *b"123456",
            ctx: None,
            sources,
            limits,
        });
        let start = Instant::now();
        loop {
            if let Some(port) = server.port() {
                return (server, port);
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The status, the headers and the body of one request.
    fn ask(port: u16, request: &str) -> (u16, String, String) {
        let (status, head, body) = ask_bytes(port, request);
        (status, head, String::from_utf8_lossy(&body).into_owned())
    }

    fn ask_bytes(port: u16, request: &str) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&answer[..end]).into_owned();
        let status = head[9..12].parse().unwrap();
        (status, head, answer[end + 4..].to_vec())
    }

    fn get(port: u16, path: &str, cookie: bool) -> (u16, String, String) {
        let cookie = if cookie {
            format!("Cookie: other=1; {COOKIE}={KEY}\r\n")
        } else {
            String::new()
        };
        ask(
            port,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{cookie}Connection: close\r\n\r\n"
            ),
        )
    }

    fn post(port: u16, path: &str) -> u16 {
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {COOKIE}={KEY}\r\n\
             X-Sixhz: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        ask(port, &request).0
    }

    #[test]
    fn the_server_answers_only_with_the_key_and_passes_commands_on() {
        let (server, port) = test_server(LIMITS);
        // Without the key, only the page that asks for the code.
        let (status, _, body) = get(port, "/", false);
        assert_eq!(status, 200);
        assert!(body.contains("Digite o código que aparece no sixhz"));
        assert!(!body.contains("history.replaceState"));
        assert_eq!(get(port, "/api/state", false).0, 403);
        let wrong = get(port, "/?k=00112233445566778899aabbccddeef0", false);
        assert!(!wrong.1.contains("Set-Cookie") && !wrong.2.contains("replaceState"));
        // Another name for this address is refused, even with the key.
        let request = format!(
            "GET /?k={KEY} HTTP/1.1\r\nHost: sixhz.example:{port}\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(ask(port, &request).0, 421);

        // The link gives the page and the cookie.
        let (status, headers, body) = get(port, &format!("/?k={KEY}"), false);
        assert_eq!(status, 200);
        assert!(headers.contains(&format!(
            "Set-Cookie: sixhz={KEY}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict"
        )));
        assert!(body.contains("history.replaceState"));
        assert!(get(port, "/manifest.webmanifest", true).2.contains(KEY));
        assert_eq!(get(port, "/icon.png", false).0, 200);

        {
            let mut news = lock(&server.shared.news);
            news.version = 7;
            news.state.playing = false;
            news.state.position = 42.0;
            news.state.track = Some(Now {
                title: "Águas de Março".into(),
                duration: 200.0,
                ..Default::default()
            });
        }
        let (status, _, body) = get(port, "/api/state", true);
        assert_eq!(status, 200);
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["v"], 7);
        assert_eq!(json["position"], 42.0);
        assert_eq!(json["track"]["title"], "Águas de Março");

        assert_eq!(post(port, "/api/next"), 200);
        assert_eq!(post(port, "/api/volume?to=0.5"), 200);
        assert_eq!(post(port, "/api/repeat?mode=one"), 200);
        assert_eq!(post(port, "/api/volume?to=NaN"), 400);
        assert_eq!(post(port, "/api/explode"), 404);
        // Tokens name only what was listed, never a path.
        assert_eq!(post(port, "/api/track?id=0000000000000001"), 400);
        let commands: Vec<Command> = server.commands.try_iter().collect();
        assert_eq!(
            commands,
            [
                Command::Next,
                Command::Volume(0.5),
                Command::Repeat(Repeat::One)
            ]
        );
        // A command without the header a page on another site cannot send.
        let request = format!(
            "POST /api/next HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {COOKIE}={KEY}\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(ask(port, &request).0, 403);
        assert!(server.commands.try_recv().is_err());
        assert_eq!(get(port, "/cover/0000000000000001", true).0, 404);
        assert_eq!(get(port, "/cover/../../windows", true).0, 404);
        assert_eq!(server.shared.devices(), 1);
    }

    fn send_code(port: u16, code: &str, origin: &str) -> (u16, String, String) {
        send_code_with(port, code, &format!("Origin: {origin}\r\n"))
    }

    fn send_code_with(port: u16, code: &str, headers: &str) -> (u16, String, String) {
        let body = format!("code={code}");
        ask(
            port,
            &format!(
                "POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}\
                 Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    #[test]
    fn the_right_code_gives_the_cookie_of_the_key_and_a_wrong_one_does_not() {
        let (server, port) = test_server(LIMITS);
        let here = format!("http://127.0.0.1:{port}");
        let (status, headers, _) = send_code(port, "123+456", &here);
        assert_eq!(status, 303);
        assert!(headers.contains(&format!("Location: /?k={KEY}")));
        assert!(headers.contains(&format!(
            "Set-Cookie: sixhz={KEY}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict"
        )));
        // A browser that keeps no cookie sends the key with each request, and only the right one.
        assert_eq!(get(port, &format!("/api/state?k={KEY}"), false).0, 200);
        let wrong = "/api/state?k=00112233445566778899aabbccddeef0";
        assert_eq!(get(port, wrong, false).0, 403);
        // An older browser, like a game console's, says nothing about where the form was.
        assert_eq!(send_code_with(port, "123456", "").0, 303);
        let own = format!("Origin: null\r\nReferer: {here}/\r\n");
        assert_eq!(send_code_with(port, "123456", &own).0, 303);
        for wrong in ["123457", "12345", "1234567", "abcdef", ""] {
            let (status, headers, body) = send_code(port, wrong, &here);
            assert_eq!(status, 403, "{wrong}");
            assert!(!headers.contains("Set-Cookie"));
            assert!(body.contains("Código errado"));
        }
        // A form on another site, even with the right code.
        let (status, headers, _) = send_code(port, "123456", "http://evil.example");
        assert_eq!(status, 403);
        assert!(!headers.contains("Set-Cookie"));
        let evil = "Referer: http://evil.example/x\r\n";
        assert_eq!(send_code_with(port, "123456", evil).0, 403);
        drop(server);
    }

    #[test]
    fn guessing_the_code_is_stopped_after_five_wrong_tries() {
        let (server, port) = test_server(LIMITS);
        let here = format!("http://127.0.0.1:{port}");
        for _ in 0..FREE_TRIES {
            assert_eq!(send_code(port, "000000", &here).0, 403);
        }
        // Now even the right code waits.
        let (status, headers, body) = send_code(port, "123456", &here);
        assert_eq!(status, 429);
        assert!(!headers.contains("Set-Cookie"));
        assert!(
            body.contains("Muitas tentativas. Tente de novo em 30 s"),
            "{body}"
        );
        drop(server);
    }

    #[test]
    fn the_waits_double_up_to_ten_minutes_and_end() {
        let mut guard = Guard::default();
        let (a, b): (IpAddr, IpAddr) = (
            "192.168.0.2".parse().unwrap(),
            "192.168.0.3".parse().unwrap(),
        );
        let t0 = Instant::now();
        for _ in 0..FREE_TRIES - 1 {
            guard.miss(a, t0);
        }
        assert_eq!(guard.wait(a, t0), None);
        guard.miss(a, t0);
        assert_eq!(guard.wait(a, t0), Some(Duration::from_secs(30)));
        // Another address waits too: the count is also kept for all of them.
        assert_eq!(guard.wait(b, t0), Some(Duration::from_secs(30)));
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(guard.wait(a, t1), None);
        guard.miss(a, t1);
        assert_eq!(guard.wait(a, t1), Some(Duration::from_secs(60)));
        let mut t = t1;
        for _ in 0..10 {
            t += Duration::from_secs(LONGEST_WAIT);
            guard.miss(a, t);
        }
        assert_eq!(guard.wait(a, t), Some(Duration::from_secs(LONGEST_WAIT)));
        assert_eq!(guard.wait(a, t + Duration::from_secs(LONGEST_WAIT)), None);
        guard.hit(a);
        guard.miss(a, t);
        assert_eq!(guard.wait(a, t), None);
    }

    #[test]
    fn old_settings_without_a_code_load_and_get_one() {
        let mut saved: Saved =
            serde_json::from_str(&format!("{{\"on\":true,\"key\":\"{KEY}\"}}")).unwrap();
        assert!(saved.on && saved.code.is_empty());
        let (key, code, made) = secrets(&mut saved).unwrap();
        assert!(made);
        assert_eq!(to_hex(&key), KEY);
        assert_eq!(code_from_text(&saved.code), Some(code));
        let again = saved.code.clone();
        assert!(!secrets(&mut saved).unwrap().2);
        assert_eq!(saved.code, again);
        assert_eq!(code_from_text("12 34 56"), Some(*b"123456"));
        assert!(same_code(b"123456", b"123456") && !same_code(b"123456", b"123465"));
        assert_ne!(random_code(), random_code());
    }

    #[test]
    fn a_device_waiting_for_news_hears_of_a_change_at_once() {
        let (server, port) = test_server(LIMITS);
        lock(&server.shared.news).version = 3;
        let shared = server.shared.clone();
        let changer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            lock(&shared.news).version = 4;
            shared.changed.notify_all();
        });
        let start = Instant::now();
        let (status, _, body) = get(port, "/api/state?v=3", true);
        assert_eq!(status, 200);
        assert!(body.starts_with("{\"v\":4"), "{body}");
        assert!(start.elapsed() < Duration::from_secs(3));
        changer.join().unwrap();

        // Stopping the server lets the waiting ones go.
        let waiting = std::thread::spawn(move || get(port, "/api/state?v=4", true));
        std::thread::sleep(Duration::from_millis(200));
        let start = Instant::now();
        drop(server);
        assert_eq!(waiting.join().unwrap().0, 200);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_full_server_turns_more_connections_away() {
        let limits = Limits {
            connections: 2,
            ..LIMITS
        };
        let (server, port) = test_server(limits);
        let held: Vec<TcpStream> = (0..2)
            .map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap())
            .collect();
        let start = Instant::now();
        while server.shared.active.load(SeqCst) < 2 {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        // Told at once, before it asks for anything.
        let mut third = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        third
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut answer = String::new();
        third.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
        drop(held);
    }

    #[test]
    fn covers_read_again_have_new_addresses() {
        let (server, port) = test_server(LIMITS);
        let shared = &server.shared;
        lock(&shared.covers).push_back((1, true, None));
        let old = shared.cover_url(1, true);
        shared.forget_covers();
        assert!(lock(&shared.covers).is_empty());
        let new = shared.cover_url(1, true);
        assert_ne!(new, old);
        // Still a cover, and still the small one.
        shared.register([(1, TrackId::new("C:/m/a.flac"))].into_iter());
        let (status, _, body) = get(port, &new, true);
        assert_eq!((status, body.as_str()), (404, "Sem capa"));
        assert_eq!(lock(&shared.covers).front().map(|c| c.1), Some(true));
    }

    use crate::cast_media::tests::flac;
    use crate::decode::tests::temp;
    use crate::player::{Play, Player, test_player};

    /// A file that only has to be served, never decoded.
    fn served_file(name: &str, seed: u32) -> (std::path::PathBuf, Vec<u8>) {
        let path = temp(name);
        let bytes: Vec<u8> = (0..5000u32).map(|i| (i * seed) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        (path, bytes)
    }

    fn get_bytes(port: u16, path: &str, extra: &str) -> (u16, String, Vec<u8>) {
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Connection: close\r\n\r\n"
        );
        ask_bytes(port, &request)
    }

    fn post_with(port: u16, path: &str, headers: &str) -> u16 {
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {COOKIE}={KEY}\r\n\
             {headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        ask(port, &request).0
    }

    /// The orders for the pages, once they are as `wanted`.
    fn orders_when(port: u16, wanted: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let (_, _, body) = get(port, "/api/state", true);
            let json: serde_json::Value = serde_json::from_str(&body).unwrap();
            if wanted(&json["out"]) {
                return json["out"].clone();
            }
            assert!(Instant::now() < until, "the page never got {}", json["out"]);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Follows the page until `done`, as the app does each frame; what the listener is told.
    fn follow(player: &mut Player, done: impl Fn(&Player) -> bool) -> Vec<String> {
        let until = Instant::now() + Duration::from_secs(10);
        let mut told = Vec::new();
        while !done(player) {
            told.extend(player.update_cast());
            assert!(Instant::now() < until, "the player did not follow the page");
            std::thread::sleep(Duration::from_millis(10));
        }
        told
    }

    fn iphone(tab: &str) -> Page {
        Page {
            tab: tab.into(),
            name: "iPhone".into(),
            peer: IpAddr::V4(Ipv4Addr::LOCALHOST),
            plays: Kinds::parse("flac,mp3"),
        }
    }

    /// A player playing two tracks, 42 s into the first, and what it would play.
    fn playing_two(names: [&str; 2]) -> (Player, Receiver<Play>, Vec<Vec<u8>>) {
        let (player, plays) = test_player();
        let (a, first) = served_file(names[0], 7);
        let (b, second) = served_file(names[1], 13);
        player.play(vec![flac(&a, "Primeira"), flac(&b, "Segunda")], 0);
        player.set_position(42.0);
        while plays.try_recv().is_ok() {}
        assert!(player.sounds_here());
        (player, plays, vec![first, second])
    }

    #[test]
    fn the_music_is_served_only_with_the_key_and_in_any_range() {
        let (server, port) = test_server(LIMITS);
        let (path, bytes) = served_file("remote-served.flac", 7);
        let folder = temp(&format!("remote-shelf-{}", to_hex(&random_key().unwrap())));
        let shelf = Arc::new(Shelf::new(Sources::new(vec![Box::new(LocalFiles)]), folder));
        let fit = Fit::browser(Kinds::parse("flac"));
        let src = format!(
            "/media{}",
            shelf.offer(&flac(&path, "Uma"), &fit).unwrap().audio
        );
        let (events, _heard) = mpsc::channel();
        *lock(&server.shared.listener) = Some(Listener {
            tab: "abc".into(),
            name: "iPhone".into(),
            events,
            shelf,
            seen: Instant::now(),
            playing: false,
            at: 0.0,
            duration: 200.0,
        });

        // Without the key, or with another, nothing.
        assert_eq!(get_bytes(port, &src, "").0, 403);
        let wrong = format!("{src}?k=00112233445566778899aabbccddeef0");
        assert_eq!(get_bytes(port, &wrong, "").0, 403);
        // In the address, for a browser that keeps no cookie, or in the cookie.
        let (status, head, body) = get_bytes(port, &format!("{src}?k={KEY}"), "");
        assert_eq!((status, body.as_slice()), (200, bytes.as_slice()));
        assert!(head.contains("Content-Type: audio/flac"), "{head}");
        assert!(head.contains("Accept-Ranges: bytes"));
        assert!(
            head.contains("Cache-Control: no-store"),
            "kept for another key"
        );
        let cookie = format!("Cookie: {COOKIE}={KEY}\r\n");
        let range = format!("{cookie}Range: bytes=100-199\r\n");
        let (status, head, body) = get_bytes(port, &src, &range);
        assert_eq!((status, body.as_slice()), (206, &bytes[100..200]));
        assert!(head.contains("Content-Range: bytes 100-199/5000"), "{head}");
        assert!(head.contains("Content-Length: 100"));
        let (_, _, body) = get_bytes(port, &src, &format!("{cookie}Range: bytes=-10\r\n"));
        assert_eq!(body, &bytes[4990..]);
        let (status, head, _) = get_bytes(port, &src, &format!("{cookie}Range: bytes=6000-\r\n"));
        assert_eq!(status, 416);
        assert!(head.contains("Content-Range: bytes */5000"));

        // Only what the player gave the page, never a path.
        let token = src.split('/').nth(2).unwrap();
        let mut other = token.to_string();
        other.replace_range(..1, if token.starts_with('0') { "1" } else { "0" });
        assert_eq!(
            get_bytes(port, &format!("/media/{other}/audio.flac"), &cookie).0,
            404
        );
        let escape = "/media/../../windows/win.ini";
        assert_eq!(get_bytes(port, escape, &cookie).0, 404);
        // Nothing once no page plays.
        *lock(&server.shared.listener) = None;
        assert_eq!(get_bytes(port, &src, &cookie).0, 404);
    }

    use crate::client::{self, Pc, PcFiles};
    use crate::decode::Source;
    use crate::decode::tests::{noise, write_wav};
    use crate::source::MusicSource;

    /// A server whose library has two short WAV files, one with a cover beside it.
    fn server_with_library(name: &str) -> (Server, u16, Vec<std::path::PathBuf>) {
        library_server(name, LIMITS)
    }

    fn library_server(name: &str, limits: Limits) -> (Server, u16, Vec<std::path::PathBuf>) {
        let sources = Sources::new(vec![Box::new(LocalFiles)]);
        let (server, port) = test_server_with(limits, sources);
        let dir = temp(&format!("{name}-{}", to_hex(&random_key().unwrap())));
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<_> = ["a.wav", "b.wav"].map(|f| dir.join(f)).into();
        for (i, path) in paths.iter().enumerate() {
            write_wav(path, &noise(44_100 + i * 4410, 16), 44_100, 2, 16);
        }
        let cover = image::RgbImage::from_pixel(32, 32, image::Rgb([200, 80, 40]));
        cover.save(dir.join("cover.png")).unwrap();
        let tracks = paths
            .iter()
            .map(|p| crate::library::read(p).unwrap())
            .collect();
        lock(&server.shared.news).lib = Arc::new(Library::new(tracks));
        (server, port, paths)
    }

    fn token_of(server: &Server, path: &std::path::Path) -> String {
        format!(
            "{:016x}",
            lasting_token(&server.shared.key.lock().unwrap(), &TrackId::local(path))
        )
    }

    fn phone(port: u16) -> Pc {
        Pc {
            address: format!("127.0.0.1:{port}"),
            key: KEY.into(),
            name: String::new(),
        }
    }

    #[test]
    fn the_phone_learns_the_folders_but_not_where_they_are() {
        let (server, port, paths) = server_with_library("phone-folders");
        let root = paths[0].parent().unwrap();
        let folder = |of: Vec<PathBuf>| {
            lock(&server.shared.news).folders = of;
            phone(port).library().unwrap().tracks[0].folder.clone()
        };
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(folder(vec![root.to_path_buf()]), name);
        let above = root.parent().unwrap();
        let both = format!("{}/{name}", above.file_name().unwrap().to_string_lossy());
        assert_eq!(folder(vec![above.to_path_buf()]), both);
        assert_eq!(folder(vec![PathBuf::from("Z:/outra")]), "");
    }

    #[test]
    fn the_lists_of_the_phone_reach_the_app_and_its_answer_comes_back() {
        let limits = Limits {
            request: Duration::from_secs(10),
            ..LIMITS
        };
        let (server, port) = test_server(limits);
        let stranger = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sixhz: 1\r\nContent-Length: 2\r\n\
             Connection: close\r\n\r\n{{}}",
            link::SYNC
        );
        assert_eq!(super::tests::ask(port, &stranger).0, 403);
        let sent = Ask {
            phone: "um".into(),
            // Longer than any other request may be.
            listens: vec![Default::default(); 2000],
            ..Default::default()
        };
        let same = sent.clone();
        let waiting = std::thread::spawn(move || phone(port).sync(&same));
        let got = server.commands.recv_timeout(Duration::from_secs(10));
        let Ok(Command::Sync(got, Reply(reply))) = got else {
            panic!("{got:?}");
        };
        assert_eq!(*got, sent);
        let answer = crate::sync::Answer {
            book: 9,
            ..Default::default()
        };
        reply.send(answer.clone()).unwrap();
        assert_eq!(waiting.join().unwrap().unwrap(), answer);
    }

    #[test]
    fn the_phone_finds_the_pc_by_broadcast_and_pairs_with_the_code() {
        let (server, port) = test_server(LIMITS);
        let start = Instant::now();
        let finder = loop {
            if let Some(p) = *lock(&server.shared.finder) {
                break p;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        };
        let target = SocketAddr::from((Ipv4Addr::LOCALHOST, finder));
        let found = client::find(target, Duration::from_millis(800)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        assert_eq!(found[0].1.name, pc_name());
        // Anything else sent there gets no answer.
        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        other.send_to(b"who?", target).unwrap();
        other
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        assert!(other.recv_from(&mut [0; 64]).is_err());

        let address = found[0].0;
        assert_eq!(client::pair(address, "123 456").unwrap(), KEY);
        let wrong = client::pair(address, "654321").unwrap_err();
        assert_eq!(wrong.to_string(), "Código errado");
        assert_eq!(
            client::address("127.0.0.1"),
            Some("127.0.0.1:6600".parse().unwrap())
        );
        assert_eq!(
            client::address(" http://10.0.0.2:6601/ "),
            Some("10.0.0.2:6601".parse().unwrap())
        );
        assert_eq!(client::address("sixhz"), None);
    }

    #[test]
    fn the_library_goes_to_the_phone_with_lasting_tokens_and_no_paths() {
        let (server, port, paths) = server_with_library("phone-library");
        assert_eq!(get(port, link::LIBRARY, false).0, 403);
        let (status, _, body) = get(port, link::LIBRARY, true);
        assert_eq!(status, 200);
        let folder = paths[0]
            .parent()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "\\\\");
        assert!(!body.contains(&*folder), "a path was sent: {body}");
        let listing = phone(port).library().unwrap();
        assert_eq!(listing.name, pc_name());
        let tokens: Vec<String> = listing
            .tracks
            .iter()
            .map(|t| t.id.as_str().into())
            .collect();
        assert_eq!(
            tokens,
            paths
                .iter()
                .map(|p| token_of(&server, p))
                .collect::<Vec<_>>()
        );
        assert_eq!(listing.tracks[0].codec, "WAV");
        // The same while the key is; another code gives others, and the old ones stop working.
        assert_eq!(
            phone(port).library().unwrap().tracks[1].id.as_str(),
            tokens[1]
        );
        let tracks = client::tracks(listing);
        assert_eq!(client::token(&tracks[0].id), Some(tokens[0].as_str()));
        assert_eq!(client::token(&TrackId::local(&paths[0])), None);
        *lock(&server.shared.key) = key_from_hex("ffeeddccbbaa99887766554433221100").unwrap();
        let renewed = Pc {
            key: "ffeeddccbbaa99887766554433221100".into(),
            ..phone(port)
        };
        let again = renewed.library().unwrap();
        assert_ne!(again.tracks[0].id.as_str(), tokens[0]);
        let old = format!("{}{}", link::FILE, tokens[0]);
        let cookie = "Cookie: sixhz=ffeeddccbbaa99887766554433221100\r\n";
        assert_eq!(get_bytes(port, &old, cookie).0, 404);
    }

    #[test]
    fn a_library_file_goes_whole_or_in_ranges_only_by_its_token_and_with_the_key() {
        let (server, port, paths) = server_with_library("phone-file");
        let bytes = std::fs::read(&paths[0]).unwrap();
        let file = format!("{}{}", link::FILE, token_of(&server, &paths[0]));
        assert_eq!(get_bytes(port, &file, "").0, 403);
        let wrong = format!("{file}?k=00112233445566778899aabbccddeef0");
        assert_eq!(get_bytes(port, &wrong, "").0, 403);
        let cookie = format!("Cookie: {COOKIE}={KEY}\r\n");
        let (status, head, body) = get_bytes(port, &file, &cookie);
        assert_eq!((status, body.as_slice()), (200, bytes.as_slice()));
        assert!(head.contains("Accept-Ranges: bytes"), "{head}");
        let (status, head, body) =
            get_bytes(port, &file, &format!("{cookie}Range: bytes=100-199\r\n"));
        assert_eq!((status, body.as_slice()), (206, &bytes[100..200]));
        let length = bytes.len();
        assert!(
            head.contains(&format!("Content-Range: bytes 100-199/{length}")),
            "{head}"
        );
        let beyond = format!("{cookie}Range: bytes={}-\r\n", length + 10);
        let (status, head, _) = get_bytes(port, &file, &beyond);
        assert_eq!(status, 416);
        assert!(head.contains(&format!("Content-Range: bytes */{length}")));

        // Never a path, nor a file outside the library, even one beside its tracks.
        let beside = paths[0].with_file_name("cover.png");
        let outside = format!("{}{}", link::FILE, token_of(&server, &beside));
        for path in [
            outside.as_str(),
            "/api/file/../../windows/win.ini",
            "/api/file/C:/Windows/win.ini",
            "/api/file/0000000000000001",
        ] {
            assert_eq!(get_bytes(port, path, &cookie).0, 404, "{path}");
        }
        // A track taken out of the library is no longer served.
        let kept = crate::library::read(&paths[1]).unwrap();
        lock(&server.shared.news).lib = Arc::new(Library::new(vec![kept]));
        assert_eq!(get_bytes(port, &file, &cookie).0, 404);
    }

    #[test]
    fn a_track_of_the_pc_plays_on_the_phone_from_any_point_with_its_cover() {
        let (server, port, paths) = server_with_library("phone-play");
        let files = PcFiles::default();
        let id = TrackId::new(format!(
            "{}{}",
            client::PREFIX,
            token_of(&server, &paths[1])
        ));
        assert!(files.owns(&id) && !files.owns(&TrackId::local(&paths[1])));
        assert!(files.open(&id).is_err(), "no PC was paired yet");
        *files.0.write().unwrap() = Some(phone(port));

        let mut source = Source::open(files.open(&id).unwrap(), 0.0).unwrap();
        let mut block = Vec::new();
        let mut frames = 0;
        while let Some(format) = source.next(&mut block).unwrap() {
            assert_eq!(
                (format.rate, format.channels, format.bits),
                (44_100, 2, Some(16))
            );
            frames += block.len() / 2;
        }
        assert_eq!(frames, (44_100 + 4410) / 2);
        // A seek asks the PC for the rest of the file from there.
        let mut source = Source::open(files.open(&id).unwrap(), 0.25).unwrap();
        assert!(source.next(&mut block).unwrap().is_some());
        assert!(source.position >= 11_025, "{}", source.position);

        let cover = files.cover(&id).unwrap();
        let image = image::load_from_memory(&cover).unwrap();
        assert_eq!((image.width(), image.height()), (LARGE_COVER, LARGE_COVER));
        // Once the PC is gone, it says so.
        drop(server);
        std::thread::sleep(Duration::from_millis(300));
        let gone = files.open(&id).err().unwrap().to_string();
        assert!(gone.contains("o PC não respondeu"), "{gone}");
    }

    /// Puts these files in the queue that the server shows, the second one playing.
    fn publish_queue(server: &Server, paths: &[std::path::PathBuf]) -> Vec<u64> {
        let mut queue = crate::queue::Queue::new(1);
        let track = |p: &std::path::PathBuf| {
            Arc::new(Track {
                title: p.file_stem().unwrap().to_string_lossy().into(),
                ..crate::library::read(p).unwrap()
            })
        };
        queue.replace(paths.iter().map(track).collect(), 0);
        let uids: Vec<u64> = queue.entries.iter().map(|e| e.uid).collect();
        let mut news = lock(&server.shared.news);
        news.version += 1;
        news.state = State {
            track: Some(Now {
                uid: uids[1],
                title: "Agora".into(),
                duration: 200.0,
                cover: server.shared.cover_url(0xaa, false),
                ..Default::default()
            }),
            position: 42.0,
            volume: 0.5,
            repeat: "all",
            queue: news.state.queue + 1,
            ..Default::default()
        };
        news.queue = queue.entries.into();
        drop(news);
        server.shared.changed.notify_all();
        uids
    }

    #[test]
    fn the_phone_controls_the_player_and_reads_its_queue() {
        use crate::client::Order;
        let (server, port, mut paths) = server_with_library("phone-control");
        // A file opened by hand, outside the library.
        let outside = temp("phone-control-outside.wav");
        write_wav(&outside, &noise(4410, 16), 44_100, 2, 16);
        paths.push(outside);
        let uids = publish_queue(&server, &paths);
        let phone = phone(port);

        let state = phone.state(None).unwrap();
        let now = state.track.clone().unwrap();
        assert_eq!((now.title.as_str(), now.uid), ("Agora", uids[1]));
        assert_eq!(now.cover_id().as_str(), "pc:00000000000000aa");
        assert_eq!((state.volume, state.repeat()), (0.5, Repeat::All));
        assert_eq!(state.queue, Some(1));

        let queue = phone.queue().unwrap();
        let ids: Vec<&str> = queue.tracks.iter().map(|t| t.id.as_str()).collect();
        let tokens = [&paths[0], &paths[1]].map(|p| token_of(&server, p));
        assert_eq!(ids, [tokens[0].as_str(), tokens[1].as_str(), ""]);
        assert_eq!(queue.tracks[2].title, "phone-control-outside");
        assert_eq!((queue.current, queue.position), (Some(1), 42.0));
        assert_eq!(queue.tracks[0].uid, uids[0]);

        let orders = [
            (Order::Toggle, Command::Toggle),
            (Order::Pause, Command::Pause),
            (Order::Next, Command::Next),
            (Order::Previous, Command::Previous),
            (Order::Seek(61.5), Command::Seek(61.5)),
            (Order::Volume(0.25), Command::Volume(0.25)),
            (Order::Shuffle(true), Command::Shuffle(true)),
            (Order::Repeat(Repeat::One), Command::Repeat(Repeat::One)),
            (Order::Favorite, Command::Favorite),
            (Order::Entry(uids[0]), Command::Entry(uids[0])),
            (
                Order::Add(tokens[0].clone()),
                Command::Track(TrackId::local(&paths[0]), How::Add),
            ),
            (
                Order::After(tokens[1].clone()),
                Command::Track(TrackId::local(&paths[1]), How::Next),
            ),
        ];
        for (order, command) in orders {
            phone.order(&order).unwrap();
            assert_eq!(server.commands.try_recv(), Ok(command), "{order:?}");
        }
    }

    #[test]
    fn the_phone_hands_its_queue_over_by_tokens_alone() {
        let (server, port, paths) = server_with_library("phone-queue");
        let phone = phone(port);
        let saved = SavedQueue {
            tracks: vec![
                (TrackId::new("/storage/emulated/0/Music/own.flac"), 0),
                (
                    TrackId::new(format!("pc:{}", token_of(&server, &paths[1]))),
                    1,
                ),
                (TrackId::new("pc:0000000000000001"), 2),
                (
                    TrackId::new(format!("pc:{}", token_of(&server, &paths[0]))),
                    3,
                ),
            ],
            current: Some(1),
            position: 12.5,
            shuffle: true,
            repeat: Repeat::All,
            auto: Vec::new(),
        };
        let (queue, left) = client::outgoing(&saved, true);
        assert_eq!(left, 1);
        phone.hand_over(&queue).unwrap();
        let Ok(Command::Queue(got, true)) = server.commands.try_recv() else {
            panic!("the queue did not arrive");
        };
        let ids: Vec<&TrackId> = got.tracks.iter().map(|t| &t.0).collect();
        let local = [&paths[1], &paths[0]].map(|p| TrackId::local(p));
        assert_eq!(ids, [&local[0], &TrackId::default(), &local[1]]);
        assert_eq!((got.current, got.position), (Some(0), 12.5));
        assert!(got.shuffle && got.repeat == Repeat::All);

        // A queue of thousands passes, and one that names nothing here does not.
        let many = link::Queue {
            tracks: vec![queue.tracks[0].clone(); 6000],
            ..Default::default()
        };
        phone.hand_over(&many).unwrap();
        assert!(
            matches!(server.commands.try_recv(), Ok(Command::Queue(q, false)) if q.tracks.len() == 6000)
        );
        let strange = link::Queue {
            tracks: vec![queue.tracks[1].clone()],
            ..Default::default()
        };
        let refused = phone.hand_over(&strange).unwrap_err().to_string();
        assert!(refused.contains("não tem mais"), "{refused}");

        // Without the key, or without the header, not even the body is read.
        let path = paths[0].to_string_lossy().replace('\\', "/");
        let post = |headers: &str, length: usize, body: &str| {
            let request = format!(
                "POST /api/queue HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}\
                 Content-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
            ask(port, &request).0
        };
        let cookie = format!("Cookie: {COOKIE}={KEY}\r\n");
        let both = format!("{cookie}X-Sixhz: 1\r\n");
        assert_eq!(post("X-Sixhz: 1\r\n", 100_000, ""), 403);
        assert_eq!(post(&cookie, 100_000, ""), 403);
        assert_eq!(post(&cookie, 2, "{}"), 403);
        assert_eq!(post(&both, MAX_QUEUE + 1, ""), 413);
        for body in [
            "nada".to_string(),
            "{}".into(),
            format!(r#"{{"tracks":[{{"id":"{path}"}}]}}"#),
            r#"{"tracks":[{"id":"../../windows/win.ini"}]}"#.into(),
        ] {
            assert_eq!(post(&both, body.len(), &body), 400, "{body}");
        }
        assert_eq!(get(port, link::QUEUE, false).0, 403);
        assert!(server.commands.try_recv().is_err());
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_phone_follows_the_player_only_while_it_shows_it() {
        use crate::client::{Follower, Order};
        // On Windows a connection that waits for news is not cut from the phone's side, as it is
        // on Android: here the PC soon ends the wait by itself.
        let limits = Limits {
            poll: Duration::from_millis(100),
            ..LIMITS
        };
        let (server, port, paths) = library_server("phone-follow", limits);
        publish_queue(&server, &paths);
        let follower = Follower::start(phone(port), || {});
        std::thread::sleep(Duration::from_millis(150));
        assert!(follower.news().playing.is_none(), "nothing showed it yet");

        follower.want(true, false);
        until("the state", || follower.news().playing.is_some());
        assert!(follower.news().queue.tracks.is_empty());
        assert!((follower.news().position() - 42.0).abs() < 0.01, "paused");
        // Opening the queue does not wait for the next news.
        follower.want(true, true);
        until("the queue", || follower.news().queue.tracks.len() == 2);
        // A change there is heard of at once, with the queue that came with it.
        publish_queue(
            &server,
            &[paths[0].clone(), paths[1].clone(), paths[0].clone()],
        );
        until("the change", || follower.news().queue.tracks.len() == 3);

        // Off screen nothing is asked any more, and back on screen it goes on.
        follower.show(false);
        let seen = |s: &Server| lock(&s.shared.seen).values().max().copied();
        std::thread::sleep(Duration::from_millis(300));
        let last = seen(&server);
        publish_queue(&server, &paths);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(seen(&server), last);
        follower.show(true);
        until("the news missed", || {
            follower.news().queue.tracks.len() == 2
        });

        follower.order(Order::Toggle);
        assert!(follower.news().playing.unwrap().playing, "shown at once");
        until("the order", || {
            server.commands.try_recv() == Ok(Command::Toggle)
        });

        // The PC goes away and comes back.
        drop(server);
        until("the trouble", || follower.news().trouble.is_some());
        follower.order(Order::Next);
        until("the refusal", || follower.take_refused().is_some());
        let again = Server::start(Config {
            address: Ipv4Addr::LOCALHOST,
            ports: vec![port],
            finder: 0,
            key: key_from_hex(KEY).unwrap(),
            code: *b"123456",
            ctx: None,
            sources: Sources::new(Vec::new()),
            limits: LIMITS,
        });
        until("the PC again", || follower.news().trouble.is_none());
        drop(again);
    }

    #[test]
    fn a_pc_without_the_queue_is_asked_to_be_updated() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = (&stream).read(&mut [0; 4096]);
                let _ = send(
                    &mut &stream,
                    &Response::text(404, "Não encontrado"),
                    false,
                    &AtomicBool::new(false),
                );
            }
        });
        let phone = phone(port);
        let queue = link::Queue::default();
        for answer in [phone.queue().map(drop), phone.hand_over(&queue)] {
            assert_eq!(answer.unwrap_err().to_string(), client::OLD_PC);
        }
    }

    #[test]
    fn a_page_asks_to_play_the_music_and_to_give_it_back() {
        let (server, port) = test_server(LIMITS);
        let iphone =
            "User-Agent: Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)\r\nX-Sixhz: 1\r\n";
        assert_eq!(
            post_with(port, "/api/listen?on=1&tab=abc1&can=flac,mp3", iphone),
            200
        );
        assert_eq!(
            post_with(port, "/api/listen?on=0&tab=abc1", "X-Sixhz: 1\r\n"),
            200
        );
        // A tab names a device, nothing else.
        assert_eq!(
            post_with(port, "/api/listen?on=1&tab=../x", "X-Sixhz: 1\r\n"),
            400
        );
        assert_eq!(post_with(port, "/api/listen?on=1", "X-Sixhz: 1\r\n"), 400);
        // As every command, never from a form on another site.
        assert_eq!(post_with(port, "/api/listen?on=1&tab=abc1", ""), 403);
        let commands: Vec<Command> = server.commands.try_iter().collect();
        let page = Page {
            tab: "abc1".into(),
            name: "iPhone".into(),
            peer: IpAddr::V4(Ipv4Addr::LOCALHOST),
            plays: Kinds::parse("mp3,flac"),
        };
        assert_eq!(
            commands,
            [Command::Listen(page), Command::Quiet("abc1".into())]
        );
        // While no page plays, what one says is not heard.
        assert_eq!(
            post_with(port, "/api/heard?tab=abc1&n=0&end=1", "X-Sixhz: 1\r\n"),
            409
        );
        assert_eq!(post_with(port, "/api/heard?tab=abc1&n=0&end=1", ""), 403);
    }

    #[test]
    fn a_device_is_named_as_the_listener_knows_it() {
        let named = device_name;
        let switch = "Mozilla/5.0 (Nintendo Switch; WifiWebAuthApplet) AppleWebKit/606.4 \
                      (KHTML, like Gecko) NF/6.0.1.15.4 NintendoBrowser/5.1.0.20393";
        assert_eq!(named(switch), "Nintendo Switch");
        let android = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, \
                       like Gecko) Chrome/126.0 Mobile Safari/537.36";
        assert_eq!(named(android), "celular Android");
        assert_eq!(named(&android.replace(" Mobile", "")), "tablet Android");
        assert_eq!(
            named("Mozilla/5.0 (iPad; CPU OS 17_0 like Mac OS X)"),
            "iPad"
        );
        assert_eq!(named("curl/8.0"), "navegador");
    }

    #[test]
    fn a_page_takes_the_music_from_the_pc_plays_the_queue_and_gives_it_back() {
        let (server, port) = test_server(LIMITS);
        let (mut player, plays, bytes) = playing_two(["page-a.flac", "page-b.flac"]);
        let first = player.current().unwrap().uid;
        player.cast_to(page_cast(server.shared.clone(), iphone("tab1")));
        assert!(!player.sounds_here(), "the PC went on playing");
        assert!(
            player
                .casting()
                .is_some_and(|d| d.browser && d.name == "iPhone")
        );

        // The page is told to load the track where the PC was, and to play it.
        let out = orders_when(port, |o| o["src"] != "" && o["play"] == true);
        assert_eq!(
            (out["tab"].as_str(), out["name"].as_str()),
            (Some("tab1"), Some("iPhone"))
        );
        assert_eq!(out["at"], 42.0);
        let src = out["src"].as_str().unwrap().to_string();
        let (status, _, body) = get_bytes(port, &format!("{src}?k={KEY}"), "");
        assert_eq!((status, &body), (200, &bytes[0]));
        let n = out["track"].as_u64().unwrap();

        // What the page does, the PC follows.
        let x = "X-Sixhz: 1\r\n";
        assert_eq!(
            post_with(
                port,
                &format!("/api/heard?tab=tab1&n={n}&at=50&playing=1"),
                x
            ),
            200
        );
        follow(&mut player, |p| p.position() >= 50.0);
        assert!(player.is_playing());
        assert_eq!(
            post_with(
                port,
                &format!("/api/heard?tab=tab1&n={n}&at=51&playing=0"),
                x
            ),
            200
        );
        follow(&mut player, |p| !p.is_playing());
        // The PC's own buttons reach the page.
        player.toggle();
        orders_when(port, |o| o["play"] == true);
        player.seek(80.0);
        let out = orders_when(port, |o| o["seek"].as_u64() > Some(0));
        assert_eq!(
            (out["at"].as_f64(), out["track"].as_u64()),
            (Some(80.0), Some(n))
        );

        // At its end, the queue goes on, there.
        assert_eq!(
            post_with(port, &format!("/api/heard?tab=tab1&n={n}&end=1"), x),
            200
        );
        follow(&mut player, |p| p.current().unwrap().uid != first);
        let out = orders_when(port, |o| o["track"].as_u64() > Some(n));
        assert_ne!(out["src"].as_str(), Some(src.as_str()));
        assert_eq!(
            (out["at"].as_f64(), out["play"].as_bool()),
            (Some(0.0), Some(true))
        );
        let next = out["src"].as_str().unwrap().to_string();
        let (_, _, body) = get_bytes(port, &format!("{next}?k={KEY}"), "");
        assert_eq!(body, bytes[1]);
        // A late word about the track before is not heard as the end of this one.
        let second = player.current().unwrap().uid;
        assert_eq!(
            post_with(port, &format!("/api/heard?tab=tab1&n={n}&end=1"), x),
            200
        );
        let n = out["track"].as_u64().unwrap();
        assert_eq!(
            post_with(
                port,
                &format!("/api/heard?tab=tab1&n={n}&at=3&playing=1"),
                x
            ),
            200
        );
        follow(&mut player, |p| p.position() >= 3.0);
        assert_eq!(player.current().unwrap().uid, second);
        assert!(plays.try_recv().is_err(), "the PC played too");

        // Turned off on the page: the PC goes on from there.
        player.stop_cast();
        let play = plays
            .try_recv()
            .expect("the PC did not take the music back");
        assert_eq!(play.uid, second);
        assert!(play.position >= 3.0, "{}", play.position);
        assert!(player.sounds_here());
        orders_when(port, |o| o["tab"] == "");
        assert_eq!(get_bytes(port, &format!("{next}?k={KEY}"), "").0, 404);
        assert!(lock(&server.shared.listener).is_none());
    }

    #[test]
    fn a_page_that_goes_quiet_gives_the_music_back_paused() {
        let limits = Limits {
            listen: Duration::from_millis(300),
            ..LIMITS
        };
        let (server, port) = test_server(limits);
        let (mut player, plays, _) = playing_two(["quiet-a.flac", "quiet-b.flac"]);
        player.cast_to(page_cast(server.shared.clone(), iphone("tab2")));
        let n = orders_when(port, |o| o["src"] != "")["track"]
            .as_u64()
            .unwrap();
        // One that plays has until its track ends: 200 s long, 199 s in.
        let x = "X-Sixhz: 1\r\n";
        let playing = format!("/api/heard?tab=tab2&n={n}&at=199&playing=1");
        assert_eq!(post_with(port, &playing, x), 200);
        std::thread::sleep(Duration::from_millis(600));
        assert!(player.update_cast().is_none() && player.casting().is_some());
        let told = follow(&mut player, |p| p.casting().is_none());
        assert_eq!(
            told,
            ["A música voltou do iPhone para o PC e ficou pausada."]
        );
        assert!(!player.sounds_here() && !player.is_playing());
        assert!(plays.try_recv().is_err(), "the PC played");
        assert!(player.position() >= 199.0, "{}", player.position());
        orders_when(port, |o| o["tab"] == "");

        // A page that closes gives it back at once.
        let limits = Limits {
            listen: Duration::from_secs(60),
            ..LIMITS
        };
        let (server, port) = test_server(limits);
        player.cast_to(page_cast(server.shared.clone(), iphone("tab3")));
        orders_when(port, |o| o["tab"] == "tab3");
        assert_eq!(post_with(port, "/api/heard?tab=tab3&gone=1", x), 200);
        let start = Instant::now();
        follow(&mut player, |p| p.casting().is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

/// Drives the whole app without a window, like `ui_tests`: it needs a sound device, so it only runs
/// on request. The server listens on 127.0.0.1 only.
#[cfg(test)]
mod ui_tests {
    use super::*;
    use crate::decode::tests::temp;
    use crate::store::{Settings, Store};
    use egui_kittest::{Harness, kittest::Queryable};
    use std::path::PathBuf;

    const KEY: &str = "00112233445566778899aabbccddeeff";

    fn open(name: &str, theme: &str) -> Harness<'static, App> {
        let demo = PathBuf::from(std::env::var_os("SIXHZ_DEMO").expect("set SIXHZ_DEMO"));
        let dir = temp(name);
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::at(dir);
        let settings = Settings {
            folders: vec![demo],
            volume: 0.0,
            autoplay: false,
            theme: theme.into(),
            remote: Saved {
                on: true,
                key: KEY.into(),
                code: "123456".into(),
            },
            ..Default::default()
        };
        store.save_settings(&settings).unwrap();
        let mut h = Harness::builder()
            .with_size([1240.0, 800.0])
            .wgpu()
            .build_eframe(|cc| App::new(cc, store));
        wait(&mut h, "the server", |a| {
            a.remote.server.as_ref().and_then(|s| s.port()).is_some()
                && !a.scanning()
                && !a.lib.tracks.is_empty()
        });
        h
    }

    fn wait(h: &mut Harness<'static, App>, what: &str, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(h.state()) {
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(20));
            h.step();
        }
    }

    fn settle(h: &mut Harness<'static, App>) {
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(15));
            h.step();
        }
    }

    fn shot(h: &mut Harness<'static, App>, name: &str) {
        settle(h);
        if let Some(dir) = std::env::var_os("SIXHZ_SHOTS") {
            let path = PathBuf::from(dir).join(format!("{name}.png"));
            h.render().unwrap().save(path).unwrap();
        }
    }

    /// The section is the last of the page, below the fold in a small window.
    fn scroll_to_end(h: &mut Harness<'static, App>) {
        h.event(egui::Event::PointerMoved(pos2(600.0, 300.0)));
        for _ in 0..10 {
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, -400.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: Default::default(),
            });
            h.step();
        }
    }

    fn port(h: &Harness<'static, App>) -> u16 {
        h.state().remote.server.as_ref().unwrap().port().unwrap()
    }

    fn ask(port: u16, method: &str, path: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {COOKIE}={KEY}\r\n\
             X-Sixhz: 1\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    #[ignore = "needs a sound device and SIXHZ_DEMO"]
    fn the_settings_show_the_code_and_a_phone_controls_the_player() {
        for (theme, size) in [
            ("sixhz", [1240.0, 800.0]),
            ("paper", [1240.0, 800.0]),
            ("sixhz", [820.0, 640.0]),
        ] {
            let mut h = open(&format!("remote-{theme}"), theme);
            h.set_size(size.into());
            settle(&mut h);
            h.get_by_label("Ajustes").click();
            settle(&mut h);
            scroll_to_end(&mut h);
            shot(&mut h, &format!("remote-{theme}-{}", size[0]));
            assert!(h.query_by_label("123 456").is_some());

            let port = port(&h);
            let state = ask(port, "GET", "/api/state");
            let accent = crate::theme::theme().accent;
            assert!(
                state.contains(&format!("\"accent\":\"#{:02x}", accent.r())),
                "{state}"
            );
            assert!(!h.state().player.shuffle());
            assert!(ask(port, "POST", "/api/shuffle?on=1").starts_with("HTTP/1.1 200"));
            wait(&mut h, "the command", |a| a.player.shuffle());

            // A new code turns the old one away and is saved.
            h.get_by_label("Trocar código").click();
            settle(&mut h);
            assert!(ask(port, "GET", "/api/state").starts_with("HTTP/1.1 403"));
            assert_ne!(h.state().settings.remote.key, KEY);
            let code = &h.state().settings.remote.code;
            assert!(code != "123456" && code_from_text(code).is_some(), "{code}");
            assert_eq!(
                *lock(&h.state().remote.server.as_ref().unwrap().shared.code),
                code.as_bytes()
            );
        }
    }

    #[test]
    #[ignore = "needs a sound device and SIXHZ_DEMO"]
    fn a_play_from_the_phone_is_not_undone_into_the_old_queue() {
        let mut h = open("remote-undo", "sixhz");
        let lib = h.state().lib.clone();
        h.state_mut().play(lib.albums[3].tracks.clone(), 0);
        h.get_by_label("Fila").click();
        settle(&mut h);
        h.get_all_by_label("Remover da fila")
            .next()
            .unwrap()
            .click();
        settle(&mut h);
        assert!(h.query_by_label("Desfazer").is_some());
        let album = lib.albums[0].cover_key().clone();
        run(h.state_mut(), Command::Album(album, How::Play));
        settle(&mut h);
        assert!(h.query_by_label("Desfazer").is_none());
        let queue = h.state().player.entries();
        assert_eq!(queue.len(), lib.albums[0].tracks.len());
        h.state().player.pause();
    }

    #[test]
    #[ignore = "needs a sound device and SIXHZ_DEMO"]
    fn the_queue_of_the_phone_goes_on_in_the_app_and_is_read_back() {
        let mut h = open("remote-queue", "sixhz");
        let phone = crate::client::Pc {
            address: format!("127.0.0.1:{}", port(&h)),
            key: KEY.into(),
            name: String::new(),
        };
        // The library is told to the devices a moment after it is read.
        settle(&mut h);
        let before = phone.state(None).unwrap().queue.unwrap();
        let listing = phone.library().unwrap();
        let tracks = [4, 0, 2].map(|i: usize| link::Queued {
            id: listing.tracks[i].id.as_str().into(),
            ord: i as u64,
            ..Default::default()
        });
        let sent = link::Queue {
            tracks: tracks.into(),
            current: Some(1),
            position: 2.5,
            repeat: Repeat::All,
            ..Default::default()
        };
        phone.hand_over(&sent).unwrap();
        wait(&mut h, "the queue", |a| a.player.entries().len() == 3);
        settle(&mut h);
        assert!(!h.state().player.is_playing(), "it was paused there");
        let title = &listing.tracks[0].title;
        assert_eq!(&h.state().player.current().unwrap().track.title, title);

        let state = phone.state(None).unwrap();
        assert!(state.queue.unwrap() > before);
        assert_eq!(&state.track.as_ref().unwrap().title, title);
        let back = phone.queue().unwrap();
        let ids = |q: &link::Queue| q.tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&back), ids(&sent));
        assert_eq!((back.current, back.position), (Some(1), 2.5));
        assert_eq!((back.repeat, back.playing), (Repeat::All, false));
        // The same queue, read again by every frame, is no news.
        settle(&mut h);
        assert_eq!(phone.state(None).unwrap().queue, state.queue);
    }

    /// The bar and the settings say that the phone plays, and the music comes back from there.
    #[test]
    #[ignore = "needs a sound device and SIXHZ_DEMO"]
    fn the_app_shows_that_the_music_plays_on_the_phone() {
        let mut h = open("remote-listen", "sixhz");
        let lib = h.state().lib.clone();
        h.state_mut().play(lib.albums[0].tracks.clone(), 0);
        let page = Page {
            tab: "tab9".into(),
            name: "iPhone".into(),
            peer: IpAddr::V4(Ipv4Addr::LOCALHOST),
            plays: Kinds::parse("flac,mp3"),
        };
        run(h.state_mut(), Command::Listen(page));
        wait(&mut h, "the phone", |a| a.player.casting().is_some());
        shot(&mut h, "remote-listen-1-bar");
        h.get_by_label("Tocando no iPhone").click();
        shot(&mut h, "remote-listen-2-badge");
        h.key_press(egui::Key::Escape);
        h.get_by_label("Ajustes").click();
        settle(&mut h);
        scroll_to_end(&mut h);
        shot(&mut h, "remote-listen-3-settings");
        assert!(
            h.query_by_label("A música está tocando no iPhone.")
                .is_some()
        );
        h.get_all_by_label("Voltar a tocar no PC")
            .last()
            .unwrap()
            .click();
        wait(&mut h, "the PC", |a| a.player.casting().is_none());
        h.state().player.pause();
    }

    /// Serves the demo library on 127.0.0.1 for as many seconds as SIXHZ_REMOTE_LOOK says, to look
    /// at the page in a browser.
    #[test]
    #[ignore = "needs a sound device and SIXHZ_DEMO"]
    fn serve_the_demo_library_for_a_look() {
        let Some(seconds) = std::env::var("SIXHZ_REMOTE_LOOK")
            .ok()
            .and_then(|s| s.parse().ok())
        else {
            return;
        };
        let mut h = open("remote-look", "sixhz");
        let lib = h.state().lib.clone();
        h.state().player.play(lib.albums[0].tracks.clone(), 0);
        h.state().player.pause();
        println!("http://127.0.0.1:{}/?k={KEY}", port(&h));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            std::thread::sleep(Duration::from_millis(30));
            h.step();
        }
    }
}
