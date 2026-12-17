//! Shows on the user's Discord profile what is playing ("Ouvindo …").
//!
//! The Discord app on this PC is spoken to over its named pipe. Only the album cover, when the user
//! wants it, is looked for on the internet: Discord shows no image from this computer.
//! The user brings their own application, so no id is bundled.

use crate::app::App;
use crate::cover_url::{Finder, Query};
use crate::library::{Library, Track};
use crate::pages::note;
use crate::widgets::*;
use eframe::egui::{self, Color32, Context, RichText, Ui};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;
/// Discord takes 5 updates in 20 seconds.
const GAP: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(15);
/// A Discord that does not answer the handshake in this long is tried again later.
const HANDSHAKE_TIME: Duration = Duration::from_secs(10);
/// How often an open connection is looked at, for a ping or a Discord that quit.
const LOOK: Duration = Duration::from_millis(500);
/// Nothing to do until a message comes.
const IDLE: Duration = Duration::from_secs(3600);
/// A typed id is used once it stops changing, so a half-typed one is never tried.
const SETTLE: Duration = Duration::from_secs(1);
/// A jump in the start of the track bigger than this is a seek, not the clock moving on.
const SEEK_MS: u64 = 1500;
/// The image the user may upload to their application.
const ART: &str = "sixhz";
const BIGGEST_FRAME: usize = 1 << 20;
/// Discord refuses texts shorter or longer than these, in characters.
const SHORTEST: usize = 2;
const LONGEST: usize = 128;
/// Discord's reason for closing a handshake with an unknown application.
const UNKNOWN_APPLICATION: i64 = 4000;
const PORTAL: &str = "https://discord.com/developers/applications";

/// What is kept in the settings.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub on: bool,
    /// Of the application the user created in Discord's developer portal.
    pub app_id: String,
    /// The album cover, found on the internet.
    pub cover: bool,
}

impl Default for Saved {
    fn default() -> Saved {
        Saved {
            on: false,
            app_id: String::new(),
            cover: true,
        }
    }
}

/// Discord ids are 17 to 20 digits.
pub fn valid_id(id: &str) -> bool {
    (17..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// One message on the pipe: the operation and the length, both little-endian, then JSON.
pub fn encode(op: u32, body: &Value) -> Vec<u8> {
    let json = body.to_string().into_bytes();
    let mut frame = Vec::with_capacity(8 + json.len());
    frame.extend(op.to_le_bytes());
    frame.extend((json.len() as u32).to_le_bytes());
    frame.extend(json);
    frame
}

pub fn decode<R: Read + ?Sized>(from: &mut R) -> io::Result<(u32, Value)> {
    let mut head = [0; 8];
    from.read_exact(&mut head)?;
    let [a, b, c, d, e, f, g, h] = head;
    let op = u32::from_le_bytes([a, b, c, d]);
    let len = u32::from_le_bytes([e, f, g, h]) as usize;
    if len > BIGGEST_FRAME {
        return Err(io::Error::new(ErrorKind::InvalidData, "frame too big"));
    }
    let mut body = vec![0; len];
    from.read_exact(&mut body)?;
    let body =
        serde_json::from_slice(&body).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    Ok((op, body))
}

/// The track as Discord shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// The address of the album cover, when known.
    pub cover: Option<String>,
    pub playing: bool,
    /// Unix time in milliseconds at which the track would have begun, played without stops.
    pub began: u64,
    /// In milliseconds, 0 when not known.
    pub length: u64,
}

/// "Listening", with the time left while playing. With a cover, the logo goes in its corner.
pub fn activity(track: &Playing) -> Value {
    let mut state = track.artist.trim().to_string();
    if !track.playing {
        state = format!("{state} (pausado)").trim().to_string();
    }
    let large = track.cover.as_deref().unwrap_or(ART);
    let mut activity = json!({ "type": 2, "assets": { "large_image": large } });
    if track.cover.is_some() {
        activity["assets"]["small_image"] = ART.into();
        activity["assets"]["small_text"] = "sixhz".into();
    }
    for (key, text) in [("details", &track.title), ("state", &state)] {
        if let Some(text) = fit(text) {
            activity[key] = text.into();
        }
    }
    if let Some(album) = fit(&track.album) {
        activity["assets"]["large_text"] = album.into();
    }
    if track.playing {
        let mut times = json!({ "start": track.began });
        if track.length > 0 {
            times["end"] = (track.began + track.length).into();
        }
        activity["timestamps"] = times;
    }
    activity
}

/// Without a track, the activity is cleared.
fn command(track: Option<&Playing>, nonce: String) -> Value {
    let mut args = json!({ "pid": std::process::id() });
    if let Some(track) = track {
        args["activity"] = activity(track);
    }
    json!({ "cmd": "SET_ACTIVITY", "args": args, "nonce": nonce })
}

/// Cut or padded to what Discord accepts; `None` when there is nothing to show.
fn fit(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut fitted: String = text.chars().take(LONGEST).collect();
    if text.chars().count() > LONGEST {
        fitted = text.chars().take(LONGEST - 1).chain(['…']).collect();
    }
    while fitted.chars().count() < SHORTEST {
        fitted.push('\u{200b}');
    }
    Some(fitted)
}

/// Shaped like a UUID; Discord only echoes it back.
fn nonce(n: u64) -> String {
    let random = RandomState::new().hash_one(n);
    format!(
        "{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}",
        random >> 32,
        random & 0xffff,
        (random >> 16) & 0xfff,
        n & 0xfff,
        n & 0xffff_ffff_ffff
    )
}

/// The connection to Discord: the named pipe, or a fake one in tests.
pub trait Pipe: Read + Write + Send {
    /// The bytes that can be read without waiting; an error once Discord is gone.
    fn waiting(&mut self) -> io::Result<usize>;
}

impl Pipe for std::fs::File {
    fn waiting(&mut self) -> io::Result<usize> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let mut total = 0u32;
        let null = std::ptr::null_mut();
        // SAFETY: the handle belongs to this open file; nothing is copied, only the count written.
        let ok = unsafe {
            PeekNamedPipe(
                self.as_raw_handle(),
                null,
                0,
                null.cast(),
                &mut total,
                null.cast(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(total as usize)
    }
}

type Opener = Box<dyn FnMut() -> io::Result<Box<dyn Pipe>> + Send>;

/// Each Discord running (stable, PTB, Canary) takes the first free one of ten pipes.
fn open_pipe() -> io::Result<Box<dyn Pipe>> {
    let mut last = io::Error::from(ErrorKind::NotFound);
    for n in 0..10 {
        let name = format!(r"\\.\pipe\discord-ipc-{n}");
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
        {
            Ok(file) => return Ok(Box::new(file)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Off,
    Looking,
    /// Discord is not running, or quit.
    Closed,
    Connected,
    /// Discord does not know the application.
    Refused,
}

/// The talk with Discord, driven by the thread with the time passed in.
struct Link {
    open: Opener,
    pipe: Option<Box<dyn Pipe>>,
    /// When the handshake was sent, until Discord is ready.
    greeted: Option<Instant>,
    id: Option<String>,
    wanted: Option<Playing>,
    /// What Discord shows from this connection.
    shown: Option<Playing>,
    sent: Option<Instant>,
    retry: Instant,
    status: Status,
    count: u64,
}

impl Link {
    fn new(open: Opener, now: Instant) -> Link {
        Link {
            open,
            pipe: None,
            greeted: None,
            id: None,
            wanted: None,
            shown: None,
            sent: None,
            retry: now,
            status: Status::Off,
            count: 0,
        }
    }

    fn configure(&mut self, id: Option<String>, now: Instant) {
        if id == self.id {
            return;
        }
        self.disconnect(now);
        self.status = if id.is_some() {
            Status::Looking
        } else {
            Status::Off
        };
        self.id = id;
        self.retry = now;
    }

    fn show(&mut self, track: Option<Playing>) {
        self.wanted = track;
    }

    /// Does what is due. The answer is how long until it should be called again.
    fn step(&mut self, now: Instant) -> Duration {
        let Some(id) = self.id.clone() else {
            return IDLE;
        };
        if self.pipe.is_none() && self.status != Status::Refused && now >= self.retry {
            self.connect(&id, now);
        }
        if self.pipe.is_some()
            && let Err(e) = self.receive().and_then(|()| self.update(now))
        {
            self.lost(now, &e);
        }
        self.next(now)
    }

    fn connect(&mut self, id: &str, now: Instant) {
        let hello = encode(HANDSHAKE, &json!({ "v": 1, "client_id": id }));
        match (self.open)().and_then(|mut pipe| pipe.write_all(&hello).map(|()| pipe)) {
            Ok(pipe) => {
                self.pipe = Some(pipe);
                self.greeted = Some(now);
                self.shown = None;
                self.status = Status::Looking;
            }
            // Discord is not running, which is common: no log, try again later.
            Err(_) => {
                self.status = Status::Closed;
                self.retry = now + RETRY;
            }
        }
    }

    fn receive(&mut self) -> io::Result<()> {
        let Some(pipe) = &mut self.pipe else {
            return Ok(());
        };
        while pipe.waiting()? >= 8 {
            let (op, body) = decode(pipe.as_mut())?;
            match op {
                PING => pipe.write_all(&encode(PONG, &body))?,
                CLOSE => {
                    if body["code"].as_i64() == Some(UNKNOWN_APPLICATION) {
                        self.status = Status::Refused;
                    }
                    let why = format!("Discord closed the connection ({})", body["code"]);
                    return Err(io::Error::new(ErrorKind::ConnectionAborted, why));
                }
                FRAME if body["evt"] == "READY" => {
                    self.greeted = None;
                    self.status = Status::Connected;
                }
                FRAME if body["evt"] == "ERROR" => {
                    crate::log::write(&format!(
                        "Discord refused an update ({})",
                        body["data"]["code"]
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn update(&mut self, now: Instant) -> io::Result<()> {
        if self
            .greeted
            .is_some_and(|t| now.saturating_duration_since(t) > HANDSHAKE_TIME)
        {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "Discord did not answer",
            ));
        }
        if self.status == Status::Connected && self.shown != self.wanted && self.wait(now).is_zero()
        {
            let wanted = self.wanted.clone();
            self.write(wanted.as_ref(), now)?;
            self.shown = wanted;
        }
        Ok(())
    }

    fn write(&mut self, track: Option<&Playing>, now: Instant) -> io::Result<()> {
        self.count += 1;
        let frame = encode(FRAME, &command(track, nonce(self.count)));
        self.sent = Some(now);
        match &mut self.pipe {
            Some(pipe) => pipe.write_all(&frame),
            None => Ok(()),
        }
    }

    /// Until the next update is allowed.
    fn wait(&self, now: Instant) -> Duration {
        self.sent.map_or(Duration::ZERO, |t| {
            GAP.saturating_sub(now.saturating_duration_since(t))
        })
    }

    fn next(&self, now: Instant) -> Duration {
        match &self.pipe {
            None if self.status == Status::Refused => IDLE,
            None => self.retry.saturating_duration_since(now),
            Some(_) if self.status == Status::Connected && self.shown != self.wanted => {
                self.wait(now).min(LOOK)
            }
            Some(_) => LOOK,
        }
    }

    fn lost(&mut self, now: Instant, e: &io::Error) {
        if self.status == Status::Connected {
            crate::log::write(&format!("lost Discord: {e}"));
        }
        self.pipe = None;
        self.greeted = None;
        self.shown = None;
        if self.status != Status::Refused {
            self.status = Status::Closed;
        }
        self.retry = now + RETRY;
    }

    /// Clears what Discord shows, if the rate allows; closing the pipe clears it as well.
    fn disconnect(&mut self, now: Instant) {
        if self.status == Status::Connected && self.shown.is_some() && self.wait(now).is_zero() {
            let _ = self.write(None, now);
        }
        self.pipe = None;
        self.greeted = None;
        self.shown = None;
    }
}

enum Message {
    Use(Option<String>),
    Show(Option<Playing>),
    Quit(Sender<()>),
}

fn run(mut link: Link, messages: mpsc::Receiver<Message>, status: Arc<Mutex<Status>>) {
    loop {
        let wait = link.step(Instant::now());
        *status.lock().unwrap() = link.status;
        match messages.recv_timeout(wait) {
            Ok(Message::Use(id)) => link.configure(id, Instant::now()),
            Ok(Message::Show(track)) => link.show(track),
            Ok(Message::Quit(done)) => {
                link.configure(None, Instant::now());
                let _ = done.send(());
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return link.configure(None, Instant::now()),
        }
    }
}

/// The part that lives in [`App`]. The thread starts the first time the setting is on.
#[derive(Default)]
pub struct Discord {
    to_thread: Option<Sender<Message>>,
    status: Arc<Mutex<Status>>,
    /// The id the thread was given, `None` when off.
    id: Option<String>,
    /// A different id and since when it is so, until it settles.
    typed: Option<(Option<String>, Instant)>,
    told: Option<Key>,
    /// The cover address told with it.
    told_cover: Option<String>,
    /// Started the first time a cover is wanted.
    finder: Option<Finder>,
    /// A refusal was shown in a toast, which happens once.
    warned: bool,
    /// The settings changed here and must be saved.
    dirty: bool,
}

impl Discord {
    fn send(&self, message: Message) {
        if let Some(to) = &self.to_thread {
            // A thread that ended has nothing left to show.
            let _ = to.send(message);
        }
    }

    fn status(&self) -> Status {
        *self.status.lock().unwrap()
    }
}

/// What decides whether Discord must hear of a change.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Key {
    uid: u64,
    playing: bool,
    began: u64,
}

/// Only a new track, play or pause, and a seek are news.
fn news(old: Option<Key>, new: Option<Key>) -> bool {
    match (old, new) {
        (Some(a), Some(b)) => {
            a.uid != b.uid
                || a.playing != b.playing
                || (b.playing && a.began.abs_diff(b.began) > SEEK_MS)
        }
        (a, b) => a.is_some() != b.is_some(),
    }
}

fn unix_ms() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    since.as_millis() as u64
}

/// The album's first artist as the library names them, whom the services know best.
fn query_of(lib: &Library, track: &Track) -> Option<Query> {
    let people = lib.people_of(&track.album_artist);
    let artist = people
        .first()
        .map_or(track.album_artist.as_str(), String::as_str);
    Query::new(artist, &track.album, &track.title)
}

/// The cover address when known; otherwise it is looked for and comes in a later tick.
fn cover(me: &mut Discord, query: Option<Query>, dir: &Path, ctx: &Context) -> Option<String> {
    let query = query?;
    if me.finder.is_none() {
        me.finder = Finder::start(dir.to_path_buf(), ctx.clone());
    }
    me.finder.as_mut()?.url(&query)
}

/// Tells the thread what changed. The answers: whether the settings must be saved, and a toast.
pub fn tick(app: &mut App, ctx: &Context) -> (bool, Option<String>) {
    let saved = &app.settings.discord;
    let on = saved.on && !app.settings.basic;
    let id = (on && valid_id(&saved.app_id)).then(|| saved.app_id.clone());
    let me = &mut app.discord;
    let save = std::mem::take(&mut me.dirty);
    if id != me.id {
        let since = match &me.typed {
            Some((typed, since)) if *typed == id => *since,
            _ => Instant::now(),
        };
        if since.elapsed() < SETTLE {
            me.typed = Some((id, since));
            ctx.request_repaint_after(SETTLE - since.elapsed());
            return (save, None);
        }
        me.typed = None;
        if me.to_thread.is_none() {
            me.to_thread = start(me.status.clone());
        }
        me.send(Message::Use(id.clone()));
        me.id = id;
    }
    if me.to_thread.is_none() {
        return (save, None);
    }
    let answered = me.finder.as_mut().is_some_and(Finder::poll);
    let current = app.player.current();
    let (playing, position) = (app.player.is_playing(), app.player.position().max(0.0));
    let key = current.as_ref().map(|e| Key {
        uid: e.uid,
        playing,
        began: unix_ms().saturating_sub((position * 1000.0) as u64),
    });
    let changed = news(me.told, key);
    if changed || answered {
        let query = current.as_ref().filter(|_| saved.cover);
        let query = query.and_then(|e| query_of(&app.lib, &e.track));
        let cover = cover(me, query, app.store.dir(), ctx);
        if changed || cover != me.told_cover {
            if changed {
                me.told = key;
            }
            me.told_cover = cover.clone();
            // The time first told, so that a cover arriving later is no seek.
            let track = current.zip(me.told).map(|(e, key)| Playing {
                title: e.track.title.clone(),
                artist: e.track.artist.clone(),
                album: e.track.album.clone(),
                cover,
                playing: key.playing,
                began: key.began,
                length: (e.track.seconds.max(0.0) * 1000.0) as u64,
            });
            me.send(Message::Show(track));
        }
    }
    if me.status() == Status::Refused && !me.warned {
        me.warned = true;
        let text = "O Discord não reconheceu o Application ID. Confira o número em Ajustes.";
        return (save, Some(text.into()));
    }
    (save, None)
}

fn start(status: Arc<Mutex<Status>>) -> Option<Sender<Message>> {
    let (to_thread, messages) = mpsc::channel();
    let link = Link::new(Box::new(open_pipe), Instant::now());
    let spawned = std::thread::Builder::new()
        .name("discord".into())
        .spawn(move || run(link, messages, status));
    match spawned {
        Ok(_) => Some(to_thread),
        Err(e) => {
            crate::log::write(&format!("could not start the Discord thread: {e}"));
            None
        }
    }
}

/// Clears the profile before the app closes, waiting a moment at most.
pub fn finish(discord: &mut Discord) {
    let (done, wait) = mpsc::channel();
    discord.send(Message::Quit(done));
    let _ = wait.recv_timeout(Duration::from_millis(500));
    discord.to_thread = None;
}

const STEPS: [&str; 4] = [
    "No site do Discord para desenvolvedores, crie um aplicativo com o nome sixhz. \
     É esse nome que aparece no seu perfil: “Ouvindo sixhz”.",
    "Na página do aplicativo, copie o Application ID.",
    "Cole o número aqui, com o Discord aberto neste computador.",
    "Se quiser o logo no perfil, envie uma imagem em Rich Presence › Art Assets com o nome sixhz.",
];

pub fn settings(app: &mut App, ui: &mut Ui) {
    ui.add_space(24.0);
    ui.label(RichText::new("Discord").font(bold(16.0)));
    let mut on = app.settings.discord.on;
    if ui
        .checkbox(&mut on, "Mostrar no Discord o que estou ouvindo")
        .clicked()
    {
        app.settings.discord.on = on;
        app.discord.dirty = true;
    }
    note(
        ui,
        "Seu perfil mostra a música, o artista e o tempo que falta, pelo app do Discord neste \
         computador.",
    );
    if !on {
        return;
    }
    ui.add_space(8.0);
    let mut cover = app.settings.discord.cover;
    if ui
        .checkbox(
            &mut cover,
            "Mostrar a capa (busca a capa no Deezer ou Apple Music)",
        )
        .clicked()
    {
        app.settings.discord.cover = cover;
        app.discord.dirty = true;
        // Told again, with or without the cover.
        app.discord.told = None;
    }
    note(
        ui,
        "O artista e o álbum são enviados a esses serviços para achar a imagem.",
    );
    // The status changes on its own as Discord opens and closes.
    ui.ctx().request_repaint_after(Duration::from_secs(1));
    ui.add_space(12.0);
    let name = ui.label(RichText::new("Application ID").font(bold(13.0)));
    let mut id = app.settings.discord.app_id.clone();
    let edit = egui::TextEdit::singleline(&mut id)
        .hint_text("1234567890123456789")
        .char_limit(20)
        .margin(egui::Margin::symmetric(10, 7))
        .desired_width(260.0);
    if ui.add(edit).labelled_by(name.id).changed() {
        id.retain(|c| c.is_ascii_digit());
        app.settings.discord.app_id = id;
        app.discord.dirty = true;
    }
    ui.add_space(4.0);
    let (text, color) = status_line(app);
    ui.label(RichText::new(text).color(color));
    ui.add_space(12.0);
    for (n, step) in STEPS.iter().enumerate() {
        let text = RichText::new(format!("{}. {step}", n + 1)).color(theme().muted);
        ui.add(egui::Label::new(text).wrap());
    }
    ui.add_space(4.0);
    ui.hyperlink_to("Abrir o site do Discord para desenvolvedores", PORTAL);
}

fn status_line(app: &App) -> (&'static str, Color32) {
    let id = &app.settings.discord.app_id;
    if id.is_empty() {
        return ("Cole o Application ID do seu aplicativo.", theme().muted);
    }
    if !valid_id(id) {
        return ("Application ID inválido", theme().accent);
    }
    if app.discord.id.as_ref() != Some(id) {
        return ("Procurando o Discord…", theme().muted);
    }
    match app.discord.status() {
        Status::Connected => ("Conectado ao Discord", theme().text),
        Status::Closed => ("Discord não está aberto", theme().muted),
        Status::Refused => ("Application ID inválido", theme().accent),
        Status::Off | Status::Looking => ("Procurando o Discord…", theme().muted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn song(playing: bool) -> Playing {
        Playing {
            title: "So What".into(),
            artist: "Miles Davis".into(),
            album: "Kind of Blue".into(),
            cover: None,
            playing,
            began: 1_700_000_000_000,
            length: 562_000,
        }
    }

    /// Discord as the tests see it: it answers handshakes and keeps what it was sent.
    #[derive(Default)]
    struct Fake {
        running: bool,
        refuse: bool,
        broken: bool,
        tries: usize,
        to_app: VecDeque<u8>,
        got: Vec<(u32, Value)>,
    }

    type Shared = Arc<Mutex<Fake>>;

    struct End(Shared);

    fn gone() -> io::Error {
        io::Error::from(ErrorKind::BrokenPipe)
    }

    impl Read for End {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut fake = self.0.lock().unwrap();
            if fake.broken {
                return Err(gone());
            }
            fake.to_app.read(buf)
        }
    }

    impl Write for End {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut fake = self.0.lock().unwrap();
            if fake.broken {
                return Err(gone());
            }
            let (op, body) = decode(&mut &buf[..])?;
            if op == HANDSHAKE {
                let answer = match fake.refuse {
                    true => encode(
                        CLOSE,
                        &json!({ "code": 4000, "message": "Invalid Client ID" }),
                    ),
                    false => encode(FRAME, &json!({ "cmd": "DISPATCH", "evt": "READY" })),
                };
                fake.to_app.extend(answer);
            }
            fake.got.push((op, body));
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Pipe for End {
        fn waiting(&mut self) -> io::Result<usize> {
            let fake = self.0.lock().unwrap();
            if fake.broken {
                Err(gone())
            } else {
                Ok(fake.to_app.len())
            }
        }
    }

    fn link(fake: &Shared, t0: Instant) -> Link {
        let fake = fake.clone();
        let open: Opener = Box::new(move || {
            let mut state = fake.lock().unwrap();
            state.tries += 1;
            if !state.running {
                return Err(io::Error::from(ErrorKind::NotFound));
            }
            state.broken = false;
            state.to_app.clear();
            Ok(Box::new(End(fake.clone())))
        });
        Link::new(open, t0)
    }

    fn discord(running: bool) -> Shared {
        Arc::new(Mutex::new(Fake {
            running,
            ..Default::default()
        }))
    }

    /// The activities sent, `Null` for a clear.
    fn updates(fake: &Shared) -> Vec<Value> {
        let fake = fake.lock().unwrap();
        let sent = fake
            .got
            .iter()
            .filter(|(op, body)| *op == FRAME && body["cmd"] == "SET_ACTIVITY");
        sent.map(|(_, body)| body["args"]["activity"].clone())
            .collect()
    }

    const ID: &str = "1234567890123456789";

    #[test]
    fn a_frame_is_the_operation_the_length_and_the_json() {
        let body = json!({ "v": 1, "client_id": ID });
        let frame = encode(HANDSHAKE, &body);
        assert_eq!(frame[..4], 0u32.to_le_bytes());
        assert_eq!(frame[4..8], ((frame.len() - 8) as u32).to_le_bytes());
        assert_eq!(decode(&mut &frame[..]).unwrap(), (HANDSHAKE, body));
        let ping = encode(PING, &json!({ "n": 1 }));
        assert_eq!(decode(&mut &ping[..]).unwrap().0, PING);
    }

    #[test]
    fn a_frame_too_big_cut_short_or_not_json_is_refused() {
        let mut big = 1u32.to_le_bytes().to_vec();
        big.extend((BIGGEST_FRAME as u32 + 1).to_le_bytes());
        assert_eq!(
            decode(&mut &big[..]).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        let frame = encode(FRAME, &json!({ "evt": "READY" }));
        let short = &frame[..frame.len() - 1];
        assert_eq!(
            decode(&mut &short[..]).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        let mut junk = 1u32.to_le_bytes().to_vec();
        junk.extend(3u32.to_le_bytes());
        junk.extend(b"{{{");
        assert_eq!(
            decode(&mut &junk[..]).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn playing_shows_title_artist_album_and_the_time_left() {
        let activity = activity(&song(true));
        assert_eq!(activity["type"], 2);
        assert_eq!(activity["details"], "So What");
        assert_eq!(activity["state"], "Miles Davis");
        assert_eq!(activity["assets"]["large_image"], "sixhz");
        assert_eq!(activity["assets"]["large_text"], "Kind of Blue");
        assert_eq!(activity["timestamps"]["start"], 1_700_000_000_000u64);
        assert_eq!(activity["timestamps"]["end"], 1_700_000_562_000u64);
    }

    const COVER: &str = "https://cdn-images.dzcdn.net/images/cover/a/1000x1000.jpg";

    #[test]
    fn a_found_cover_is_the_big_image_with_the_logo_in_the_corner() {
        let with_cover = Playing {
            cover: Some(COVER.into()),
            ..song(true)
        };
        let assets = &activity(&with_cover)["assets"];
        assert_eq!(assets["large_image"], COVER);
        assert_eq!(assets["large_text"], "Kind of Blue");
        assert_eq!(assets["small_image"], "sixhz");
        assert_eq!(assets["small_text"], "sixhz");
        assert!(activity(&song(true))["assets"].get("small_image").is_none());
    }

    #[test]
    fn the_cover_is_on_by_default_also_in_older_settings() {
        assert!(Saved::default().cover);
        let older: Saved = serde_json::from_str(r#"{"on":true,"app_id":"1"}"#).unwrap();
        assert!(older.on && older.cover);
    }

    #[test]
    fn a_cover_found_later_is_sent_when_the_rate_allows() {
        let (fake, t0) = (discord(true), Instant::now());
        let mut link = link(&fake, t0);
        link.configure(Some(ID.into()), t0);
        link.show(Some(song(true)));
        link.step(t0);
        assert_eq!(
            updates(&fake)[0]["assets"]["large_image"],
            "sixhz",
            "not waited for"
        );
        link.show(Some(Playing {
            cover: Some(COVER.into()),
            ..song(true)
        }));
        link.step(t0 + Duration::from_millis(300));
        assert_eq!(updates(&fake).len(), 1, "too soon");
        link.step(t0 + GAP);
        let sent = updates(&fake);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1]["assets"]["large_image"], COVER);
        assert_eq!(sent[1]["timestamps"], sent[0]["timestamps"]);
    }

    #[test]
    fn paused_has_no_times_and_says_so() {
        let activity = activity(&song(false));
        assert_eq!(activity["state"], "Miles Davis (pausado)");
        assert!(activity.get("timestamps").is_none());
        let unknown_length = Playing {
            length: 0,
            ..song(true)
        };
        let times = &super::activity(&unknown_length)["timestamps"];
        assert!(times.get("start").is_some() && times.get("end").is_none());
    }

    #[test]
    fn no_track_clears_the_activity() {
        let clear = command(None, nonce(1));
        assert_eq!(clear["cmd"], "SET_ACTIVITY");
        assert_eq!(clear["args"]["pid"], std::process::id());
        assert!(clear["args"].get("activity").is_none());
        let set = command(Some(&song(true)), nonce(2));
        assert_eq!(set["args"]["activity"]["details"], "So What");
        assert_ne!(clear["nonce"], set["nonce"]);
        assert_eq!(set["nonce"].as_str().unwrap().len(), 36);
    }

    #[test]
    fn texts_are_cut_or_padded_to_what_discord_takes() {
        assert_eq!(fit("  "), None);
        assert_eq!(fit("X").unwrap().chars().count(), SHORTEST);
        let long = "á".repeat(300);
        let cut = fit(&long).unwrap();
        assert_eq!(cut.chars().count(), LONGEST);
        assert!(cut.ends_with('…'));
        let empty = Playing {
            artist: String::new(),
            album: String::new(),
            ..song(false)
        };
        let activity = activity(&empty);
        assert_eq!(activity["state"], "(pausado)");
        assert!(activity["assets"].get("large_text").is_none());
    }

    #[test]
    fn ids_are_17_to_20_digits() {
        assert!(valid_id(ID));
        assert!(valid_id("12345678901234567"));
        assert!(!valid_id("1234567890123456"));
        assert!(!valid_id("123456789012345678901"));
        assert!(!valid_id("12345678901234567a"));
        assert!(!valid_id(""));
    }

    #[test]
    fn updates_wait_two_seconds_between_them() {
        let (fake, t0) = (discord(true), Instant::now());
        let mut link = link(&fake, t0);
        link.configure(Some(ID.into()), t0);
        link.show(Some(song(true)));
        link.step(t0);
        assert_eq!(link.status, Status::Connected);
        assert_eq!(updates(&fake).len(), 1);
        link.show(Some(song(false)));
        let wait = link.step(t0 + Duration::from_millis(500));
        assert_eq!(updates(&fake).len(), 1, "too soon");
        assert!(wait <= Duration::from_millis(1500));
        let seeked = Playing {
            began: song(true).began - 60_000,
            ..song(true)
        };
        link.show(Some(seeked));
        link.step(t0 + Duration::from_millis(1999));
        assert_eq!(updates(&fake).len(), 1, "still too soon");
        link.step(t0 + GAP);
        let sent = updates(&fake);
        assert_eq!(sent.len(), 2, "only the latest is sent");
        assert_eq!(sent[1]["timestamps"]["start"], 1_699_999_940_000u64);
        link.step(t0 + GAP * 3);
        assert_eq!(updates(&fake).len(), 2, "nothing new, nothing sent");
    }

    #[test]
    fn a_closed_discord_is_tried_again_every_15_seconds_and_shown_the_track() {
        let (fake, t0) = (discord(false), Instant::now());
        let mut link = link(&fake, t0);
        link.configure(Some(ID.into()), t0);
        link.show(Some(song(true)));
        assert_eq!(link.step(t0), RETRY);
        assert_eq!(link.status, Status::Closed);
        link.step(t0 + Duration::from_secs(10));
        assert_eq!(fake.lock().unwrap().tries, 1, "quiet in between");
        fake.lock().unwrap().running = true;
        link.step(t0 + RETRY);
        assert_eq!(link.status, Status::Connected);
        assert_eq!(updates(&fake).len(), 1);

        // Discord quits, then opens again.
        fake.lock().unwrap().broken = true;
        let t1 = t0 + Duration::from_secs(20);
        link.step(t1);
        assert_eq!(link.status, Status::Closed);
        link.step(t1 + RETRY);
        assert_eq!(link.status, Status::Connected);
        let sent = updates(&fake);
        assert_eq!(sent.len(), 2, "the track is shown again");
        assert_eq!(sent[1]["details"], "So What");
        assert_eq!(fake.lock().unwrap().tries, 3);
    }

    #[test]
    fn a_ping_gets_a_pong_and_a_close_ends_the_connection() {
        let (fake, t0) = (discord(true), Instant::now());
        let mut link = link(&fake, t0);
        link.configure(Some(ID.into()), t0);
        link.step(t0);
        let ping = encode(PING, &json!({ "n": 7 }));
        fake.lock().unwrap().to_app.extend(ping);
        link.step(t0 + LOOK);
        let pong = fake.lock().unwrap().got.last().cloned().unwrap();
        assert_eq!(pong, (PONG, json!({ "n": 7 })));
        let close = encode(CLOSE, &json!({ "code": 1000, "message": "bye" }));
        fake.lock().unwrap().to_app.extend(close);
        link.step(t0 + LOOK * 2);
        assert_eq!(link.status, Status::Closed);
        assert_eq!(link.step(t0 + LOOK * 2), RETRY);
    }

    #[test]
    fn an_unknown_application_is_not_tried_again_until_the_id_changes() {
        let (fake, t0) = (discord(true), Instant::now());
        fake.lock().unwrap().refuse = true;
        let mut link = link(&fake, t0);
        link.configure(Some(ID.into()), t0);
        link.step(t0);
        assert_eq!(link.status, Status::Refused);
        link.step(t0 + RETRY * 4);
        assert_eq!(fake.lock().unwrap().tries, 1);
        fake.lock().unwrap().refuse = false;
        link.configure(Some("98765432109876543".into()), t0 + RETRY * 4);
        link.step(t0 + RETRY * 4);
        assert_eq!(link.status, Status::Connected);
    }

    #[test]
    fn turning_off_or_stopping_clears_the_profile() {
        let (fake, t0) = (discord(true), Instant::now());
        let mut link = link(&fake, t0);
        link.configure(Some(ID.into()), t0);
        link.show(Some(song(true)));
        link.step(t0);
        link.show(None);
        link.step(t0 + GAP);
        assert_eq!(updates(&fake)[1], Value::Null, "stopped");
        link.show(Some(song(true)));
        link.step(t0 + GAP * 2);
        link.configure(None, t0 + GAP * 3);
        assert_eq!(updates(&fake).len(), 4);
        assert_eq!(updates(&fake)[3], Value::Null, "off");
        assert_eq!(link.status, Status::Off);
        assert!(link.pipe.is_none());
        assert_eq!(link.step(t0 + GAP * 4), IDLE);
    }

    #[test]
    fn only_a_new_track_play_pause_and_a_seek_are_news() {
        let key = |uid, playing, began| {
            Some(Key {
                uid,
                playing,
                began,
            })
        };
        assert!(!news(None, None));
        assert!(news(None, key(1, true, 0)));
        assert!(news(key(1, true, 0), None));
        assert!(news(key(1, true, 0), key(2, true, 0)));
        assert!(news(key(1, true, 0), key(1, false, 0)));
        assert!(
            !news(key(1, true, 1000), key(1, true, 1200)),
            "the clock moving on"
        );
        assert!(news(key(1, true, 1000), key(1, true, 31_000)), "a seek");
        assert!(
            !news(key(1, false, 1000), key(1, false, 90_000)),
            "paused, time passes"
        );
    }
}
