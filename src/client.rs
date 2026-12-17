//! The phone's side of [`crate::link`]: finds the PCs on the network, pairs with the code, reads
//! the library and opens its files over HTTP, in byte ranges, so that the decoder reads them as if
//! from a disk. Plain HTTP on the local network, with the same key checks as the browser page.
//!
//! It also controls the player of the PC: a [`Follower`] keeps up with what plays there and sends
//! the orders, and [`outgoing`] and [`incoming`] move the play queue from one to the other.
//!
//! The Android app is built with this file; the Windows tests build it too, against the real
//! server of [`crate::remote`].

use crate::library::Track;
use crate::link::{self, Here, Listing, Queued};
use crate::queue::{Repeat, SavedQueue};
use crate::source::{LocalFiles, Media, MusicSource, Part, TrackId};
use crate::sync;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use symphonia::core::io::MediaSource;

/// Ids of the PC's tracks start with this, then the token.
pub const PREFIX: &str = "pc:";
const CONNECT: Duration = Duration::from_secs(4);
const READ: Duration = Duration::from_secs(15);
/// Longer than the PC waits for news before it answers that there are none.
const NEWS: Duration = Duration::from_secs(25);
const MAX_HEAD: usize = 16 * 1024;
/// Between tries to reach a PC that stopped answering, twice as long each time.
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(20);
/// A version before 0.8.0, without the queue.
pub const OLD_PC: &str = "Atualize o sixhz do PC para usar isto";

/// A PC the phone paired with.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pc {
    /// As `192.168.0.10:6600`.
    pub address: String,
    /// 32 hex digits. It opens the PC's music, so it is never shown or logged.
    pub key: String,
    pub name: String,
}

/// Sends `link::FINDER_ASK` to `target`, a broadcast address on the phone, and collects the
/// answers for `wait`. Each PC once, with the address it answered from.
pub fn find(target: SocketAddr, wait: Duration) -> io::Result<Vec<(SocketAddr, Here)>> {
    let socket = UdpSocket::bind(("0.0.0.0", 0))?;
    socket.set_broadcast(true)?;
    socket.send_to(link::FINDER_ASK, target)?;
    let end = Instant::now() + wait;
    let mut found: Vec<(SocketAddr, Here)> = Vec::new();
    let mut buffer = [0; 512];
    while let Some(left) = end
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    {
        socket.set_read_timeout(Some(left))?;
        let Ok((n, from)) = socket.recv_from(&mut buffer) else {
            break;
        };
        let Ok(here) = serde_json::from_slice::<Here>(&buffer[..n]) else {
            continue;
        };
        let address = SocketAddr::new(from.ip(), here.port);
        if !found.iter().any(|f| f.0 == address) {
            found.push((address, here));
        }
    }
    Ok(found)
}

/// Reads an address as typed: `192.168.0.10`, with or without the port.
pub fn address(text: &str) -> Option<SocketAddr> {
    let text = text
        .trim()
        .trim_start_matches("http://")
        .trim_end_matches('/');
    text.parse()
        .ok()
        .or_else(|| Some(SocketAddr::new(text.parse().ok()?, link::PORT)))
}

/// Gives the code to the PC, as its page does, and returns the key it answers with.
pub fn pair(address: SocketAddr, code: &str) -> Result<String> {
    let digits: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let body = format!("code={digits}");
    let extra = "Content-Type: application/x-www-form-urlencoded\r\n";
    let request = Request {
        method: "POST",
        extra,
        body: body.as_bytes(),
        ..Request::get("/")
    };
    let mut answer = request.send(address)?;
    match answer.status {
        303 => {
            let location = answer.header("location").unwrap_or_default();
            key_in(location)
                .map(str::to_string)
                .ok_or_else(|| anyhow!("o PC deu uma resposta que o app não entende"))
        }
        403 => bail!("Código errado"),
        429 => bail!("Muitas tentativas. Espere um pouco e tente de novo"),
        status => {
            answer.skip();
            bail!("o PC recusou o pedido ({status})")
        }
    }
}

/// The key in the answer to the code: the address `/?k=<key>` it sends a browser to.
fn key_in(location: &str) -> Option<&str> {
    let key = location.strip_prefix("/?k=")?;
    (key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit())).then_some(key)
}

impl Pc {
    fn socket(&self) -> Result<SocketAddr> {
        address(&self.address).ok_or_else(|| anyhow!("endereço inválido"))
    }

    fn get(&self, path: &str, extra: &str) -> Result<Answer> {
        let request = Request {
            key: Some(&self.key),
            extra,
            ..Request::get(path)
        };
        request.send(self.socket()?)
    }

    /// What plays on the PC, at once, or when it is no longer `known`.
    pub fn state(&self, known: Option<u64>) -> Result<Playing> {
        self.state_on(known, None)
    }

    fn state_on(&self, known: Option<u64>, line: Option<&Line>) -> Result<Playing> {
        let path = match known {
            Some(v) => format!("{}?v={v}", link::STATE),
            None => link::STATE.to_string(),
        };
        let request = Request {
            key: Some(&self.key),
            wait: NEWS,
            line,
            ..Request::get(&path)
        };
        let mut answer = request.send(self.socket()?)?;
        answer.expect(200)?;
        Ok(serde_json::from_slice(&answer.body()?)?)
    }

    /// The play queue of the PC, and where it is.
    pub fn queue(&self) -> Result<link::Queue> {
        let mut answer = self.get(link::QUEUE, "")?;
        if answer.status == 404 {
            bail!(OLD_PC);
        }
        answer.expect(200)?;
        Ok(serde_json::from_slice(&answer.body()?)?)
    }

    /// The PC goes on with this queue from where it is.
    pub fn hand_over(&self, queue: &link::Queue) -> Result<()> {
        self.post(link::QUEUE, &serde_json::to_vec(queue)?)
    }

    pub fn order(&self, order: &Order) -> Result<()> {
        self.post(&order.path(), &[])
    }

    fn post(&self, path: &str, body: &[u8]) -> Result<()> {
        let request = Request {
            method: "POST",
            key: Some(&self.key),
            extra: "Content-Type: application/json\r\n",
            body,
            ..Request::get(path)
        };
        let mut answer = request.send(self.socket()?)?;
        match answer.status {
            404 => bail!(OLD_PC),
            400 if path == link::QUEUE => bail!("o PC não tem mais estas músicas"),
            _ => answer.expect(200)?,
        }
        answer.skip();
        Ok(())
    }

    /// Makes the lists of both the same. See [`crate::sync`].
    pub fn sync(&self, ask: &sync::Ask) -> Result<sync::Answer> {
        let body = serde_json::to_vec(ask)?;
        let request = Request {
            method: "POST",
            key: Some(&self.key),
            extra: "Content-Type: application/json\r\n",
            body: &body,
            ..Request::get(link::SYNC)
        };
        let mut answer = request.send(self.socket()?)?;
        if answer.status == 404 {
            bail!(OLD_PC);
        }
        answer.expect(200)?;
        Ok(serde_json::from_slice(&answer.body()?)?)
    }

    /// The whole library, each track named by its token.
    pub fn library(&self) -> Result<Listing> {
        let mut answer = self.get(link::LIBRARY, "")?;
        answer.expect(200)?;
        let body = answer.body()?;
        Ok(serde_json::from_slice(&body)?)
    }

    /// The words of the track with `token` that the PC has.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn words(&self, token: &str) -> Option<crate::words::Words> {
        let mut answer = self.get(&format!("{}{token}", link::WORDS), "").ok()?;
        answer.expect(200).ok()?;
        serde_json::from_slice(&answer.body().ok()?).ok()?
    }

    /// The cover of the album of the track with `token`, as JPEG.
    pub fn cover(&self, token: &str) -> Option<Vec<u8>> {
        let mut answer = self.get(&format!("{}{token}", link::COVER), "").ok()?;
        answer.expect(200).ok()?;
        answer.body().ok()
    }

    /// The file of the track with `token`, read in ranges as the decoder asks.
    pub fn file(&self, token: &str) -> Result<RemoteFile> {
        let mut file = RemoteFile {
            pc: self.clone(),
            token: token.to_string(),
            position: 0,
            length: 0,
            body: None,
            part: None,
        };
        file.connect()?;
        Ok(file)
    }
}

/// The library of the PC, with ids that this source owns.
pub fn tracks(listing: Listing) -> Vec<Track> {
    let own = |t: Track| Track {
        id: TrackId::new(format!("{PREFIX}{}", t.id.as_str())),
        ..t
    };
    listing.tracks.into_iter().map(own).collect()
}

/// The token in an id of [`tracks`].
pub fn token(id: &TrackId) -> Option<&str> {
    let token = id.as_str().strip_prefix(PREFIX)?;
    (token.len() == 16 && token.bytes().all(|b| b.is_ascii_hexdigit())).then_some(token)
}

/// The PC no longer has a file.
#[derive(Debug)]
pub struct Missing;

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("o arquivo não está mais no PC")
    }
}

impl std::error::Error for Missing {}

/// The copies that the phone has of tracks of the PC, by their tokens.
pub type Copies = Arc<RwLock<HashMap<String, PathBuf>>>;

/// The tracks of the paired PC, for the player and the covers. The PC can change while they play.
#[derive(Clone, Default)]
pub struct PcFiles(pub Arc<RwLock<Option<Pc>>>, pub Copies);

impl PcFiles {
    pub fn pc(&self) -> Option<Pc> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The copy of a track on the phone, which plays also without the PC.
    fn copy(&self, id: &TrackId) -> Option<TrackId> {
        let copies = self.1.read().unwrap_or_else(|e| e.into_inner());
        let path = copies.get(token(id)?)?;
        path.is_file().then(|| TrackId::local(path))
    }
}

impl MusicSource for PcFiles {
    fn owns(&self, id: &TrackId) -> bool {
        id.as_str().starts_with(PREFIX)
    }

    fn open(&self, id: &TrackId) -> Result<Media> {
        if let Some(media) = self.copy(id).and_then(|copy| LocalFiles.open(&copy).ok()) {
            return Ok(media);
        }
        let pc = self
            .pc()
            .ok_or_else(|| anyhow!("o celular não está ligado a um PC"))?;
        let token = token(id).ok_or_else(|| anyhow!("faixa inválida"))?;
        let file = pc.file(token)?;
        Ok(Media {
            part: file.part,
            stream: Box::new(file),
            extension: None,
        })
    }

    fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        let here = || LocalFiles.cover(&self.copy(id)?);
        here().or_else(|| self.pc()?.cover(token(id)?))
    }
}

/// A file on the PC. Reads go on along one response; a seek starts another at the new place.
pub struct RemoteFile {
    pc: Pc,
    token: String,
    position: u64,
    length: u64,
    body: Option<Answer>,
    /// The track is only this part of the file.
    part: Option<Part>,
}

impl RemoteFile {
    /// Asks for the rest of the file from `position`.
    fn connect(&mut self) -> Result<()> {
        self.body = None;
        let range = format!("Range: bytes={}-\r\n", self.position);
        let mut answer = self
            .pc
            .get(&format!("{}{}", link::FILE, self.token), &range)?;
        match answer.status {
            206 => {
                let part = answer.header(&link::PART.to_ascii_lowercase());
                self.part = part.and_then(|p| p.parse().ok());
                let total = answer
                    .header("content-range")
                    .and_then(|r| r.rsplit_once('/'));
                self.length = total
                    .and_then(|(_, n)| n.parse().ok())
                    .ok_or_else(|| anyhow!("o PC deu uma resposta que o app não entende"))?;
                self.body = Some(answer);
            }
            416 => {
                let total = answer
                    .header("content-range")
                    .and_then(|r| r.rsplit_once('/'));
                self.length = total.and_then(|(_, n)| n.parse().ok()).unwrap_or(0);
            }
            404 => bail!(Missing),
            _ => answer.expect(206)?,
        }
        Ok(())
    }

    fn read_once(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length {
            return Ok(0);
        }
        if self.body.is_none() {
            self.connect().map_err(io::Error::other)?;
        }
        let Some(body) = &mut self.body else {
            return Ok(0);
        };
        let n = body.reader.read(out)?;
        if n == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        self.position += n as u64;
        Ok(n)
    }
}

impl Read for RemoteFile {
    /// A connection the Wi-Fi dropped is opened again once, from where it was.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self.read_once(out) {
            Err(e) if e.kind() != ErrorKind::Interrupted => {
                self.body = None;
                self.read_once(out)
            }
            done => done,
        }
    }
}

impl Seek for RemoteFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.length.checked_add_signed(d),
            SeekFrom::Current(d) => self.position.checked_add_signed(d),
        };
        let target = target.ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
        if target != self.position {
            self.position = target;
            self.body = None;
        }
        Ok(target)
    }
}

impl MediaSource for RemoteFile {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.length)
    }
}

/// The head of a response, and its body still on the way.
struct Answer {
    status: u16,
    /// Names in lower case.
    headers: Vec<(String, String)>,
    reader: io::Take<BufReader<TcpStream>>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|h| h.0 == name);
        found.map(|h| h.1.as_str())
    }

    fn expect(&mut self, status: u16) -> Result<()> {
        match self.status {
            s if s == status => Ok(()),
            403 => bail!("o PC não reconhece mais este celular. Digite o código de novo"),
            404 => bail!("o PC não tem isto"),
            503 => bail!("o PC está ocupado. Tente de novo em instantes"),
            s => bail!("o PC respondeu com o erro {s}"),
        }
    }

    fn body(&mut self) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        self.reader.read_to_end(&mut body)?;
        Ok(body)
    }

    /// Lets a short answer be read, so the connection closes cleanly.
    fn skip(&mut self) {
        let _ = io::copy(&mut self.reader, &mut io::sink());
    }
}

/// One request, on its own connection.
struct Request<'a> {
    method: &'a str,
    path: &'a str,
    key: Option<&'a str>,
    /// More headers, each with its line end.
    extra: &'a str,
    body: &'a [u8],
    /// How long the answer may take.
    wait: Duration,
    /// Where the connection is kept while it lasts, so that it can be cut.
    line: Option<&'a Line<'a>>,
}

impl<'a> Request<'a> {
    fn get(path: &'a str) -> Request<'a> {
        Request {
            method: "GET",
            path,
            key: None,
            extra: "",
            body: &[],
            wait: READ,
            line: None,
        }
    }

    fn send(&self, address: SocketAddr) -> Result<Answer> {
        ask(address, self)
    }
}

fn ask(address: SocketAddr, request: &Request) -> Result<Answer> {
    let Request {
        method,
        path,
        key,
        extra,
        body,
        ..
    } = *request;
    let unreachable = |_| anyhow!("o PC não respondeu. Ele precisa estar ligado e na mesma rede");
    let stream = TcpStream::connect_timeout(&address, CONNECT).map_err(unreachable)?;
    if let Some(line) = request.line {
        line.hold(&stream)?;
    }
    stream.set_read_timeout(Some(request.wait))?;
    stream.set_write_timeout(Some(READ))?;
    let _ = stream.set_nodelay(true);
    let cookie = key.map_or(String::new(), |k| {
        format!("Cookie: {}={k}\r\n", link::COOKIE)
    });
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{cookie}{extra}X-Sixhz: 1\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    (&stream).write_all(&request)?;
    let mut reader = BufReader::new(stream);
    let (status, headers) = read_head(&mut reader)?;
    let length = headers.iter().find(|h| h.0 == "content-length");
    let length = length.and_then(|h| h.1.parse().ok()).unwrap_or(u64::MAX);
    Ok(Answer {
        status,
        headers,
        reader: reader.take(length),
    })
}

type Head = (u16, Vec<(String, String)>);

fn read_head(reader: &mut impl BufRead) -> Result<Head> {
    let strange = || anyhow!("o PC deu uma resposta que o app não entende");
    let mut lines = Vec::new();
    let mut size = 0;
    loop {
        let mut line = String::new();
        size += reader.read_line(&mut line)?;
        if line.is_empty() || size > MAX_HEAD {
            return Err(strange());
        }
        let line = line.trim_end_matches(['\r', '\n']).to_string();
        if line.is_empty() {
            break;
        }
        lines.push(line);
    }
    let first = lines.first().ok_or_else(strange)?;
    let status = (first.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(strange)?;
    let headers = (lines[1..].iter())
        .filter_map(|l| l.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    Ok((status, headers))
}

/// What plays on the PC, as [`link::STATE`] says it. A field an older PC does not have is empty.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Playing {
    pub v: u64,
    pub track: Option<Now>,
    pub playing: bool,
    /// Seconds into the track when this arrived.
    pub position: f64,
    /// Of the slider, from 0 to 1.
    pub volume: f32,
    pub shuffle: bool,
    repeat: String,
    /// Changes with the play queue; None on a PC before 0.8.0, which has no routes for it.
    pub queue: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Now {
    pub uid: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
    /// The address of its cover, with the token in it.
    cover: String,
    pub favorite: bool,
}

impl Now {
    /// The id by which [`PcFiles`] gives the cover.
    pub fn cover_id(&self) -> TrackId {
        let token = self.cover.strip_prefix(link::COVER).unwrap_or_default();
        let token = token.split('?').next().unwrap_or_default();
        TrackId::new(format!("{PREFIX}{token}"))
    }
}

impl Playing {
    pub fn repeat(&self) -> Repeat {
        match self.repeat.as_str() {
            "all" => Repeat::All,
            "one" => Repeat::One,
            _ => Repeat::Off,
        }
    }

    /// Shows what `order` will do before the PC says that it did.
    fn expect(&mut self, order: &Order) {
        match order {
            Order::Toggle => self.playing = !self.playing && self.track.is_some(),
            Order::Pause => self.playing = false,
            Order::Seek(at) => self.position = *at,
            Order::Volume(v) => self.volume = *v,
            Order::Shuffle(on) => self.shuffle = *on,
            Order::Repeat(repeat) => self.repeat = repeat_name(*repeat).into(),
            Order::Favorite => {
                if let Some(t) = &mut self.track {
                    t.favorite = !t.favorite;
                }
            }
            Order::Next | Order::Previous | Order::Entry(_) | Order::Add(_) | Order::After(_) => {}
        }
    }
}

fn repeat_name(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::Off => "off",
        Repeat::All => "all",
        Repeat::One => "one",
    }
}

/// What the phone asks of the player of the PC.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    Toggle,
    Pause,
    Next,
    Previous,
    Seek(f64),
    Volume(f32),
    Shuffle(bool),
    Repeat(Repeat),
    Favorite,
    /// Plays this entry of its queue.
    Entry(u64),
    /// Puts the track with this token at the end of the queue, or after the one that plays.
    Add(String),
    After(String),
}

impl Order {
    fn path(&self) -> String {
        let what = match self {
            Order::Toggle => "toggle".into(),
            Order::Pause => "pause".into(),
            Order::Next => "next".into(),
            Order::Previous => "previous".into(),
            Order::Seek(at) => format!("seek?to={at:.3}"),
            Order::Volume(v) => format!("volume?to={v:.3}"),
            Order::Shuffle(on) => format!("shuffle?on={}", u8::from(*on)),
            Order::Repeat(repeat) => format!("repeat?mode={}", repeat_name(*repeat)),
            Order::Favorite => "favorite".into(),
            Order::Entry(uid) => format!("play?uid={uid}"),
            Order::Add(token) => format!("track?how=add&id={token}"),
            Order::After(token) => format!("track?how=next&id={token}"),
        };
        format!("/api/{what}")
    }

    /// True when `next` makes this one pointless, as while a slider is dragged.
    fn replaced_by(&self, next: &Order) -> bool {
        matches!(
            (self, next),
            (Order::Seek(_), Order::Seek(_)) | (Order::Volume(_), Order::Volume(_))
        )
    }
}

/// What the phone knows of the player of the PC.
#[derive(Clone, Default)]
pub struct News {
    /// None until the PC answered.
    pub playing: Option<Playing>,
    /// When that arrived.
    at: Option<Instant>,
    pub queue: Arc<link::Queue>,
    /// The PC does not answer, and why. It is tried again.
    pub trouble: Option<String>,
    /// An order the PC refused, to be told once.
    pub refused: Option<String>,
}

impl News {
    /// Where the track is now: the PC says it only now and then.
    pub fn position(&self) -> f64 {
        let Some(p) = &self.playing else { return 0.0 };
        let moved = match self.at {
            Some(at) if p.playing && self.trouble.is_none() => at.elapsed().as_secs_f64(),
            _ => 0.0,
        };
        let end = p.track.as_ref().map_or(0.0, |t| t.duration);
        let at = p.position + moved;
        if end > 0.0 { at.min(end) } else { at }
    }
}

/// What the screens want of the PC.
#[derive(Default)]
struct Wish {
    follow: bool,
    queue: bool,
    /// The app is on screen. Nothing is asked of the PC while it is not.
    visible: bool,
    quit: bool,
    /// Goes up with each change, so that an answer to an older wish is known.
    round: u64,
    /// The connection that waits for news.
    line: Option<TcpStream>,
}

impl Wish {
    fn wanted(&self) -> bool {
        self.follow && self.visible
    }

    /// Cuts the connection that waits for news, so that the new wish counts at once.
    fn changed(&mut self) {
        self.round += 1;
        if let Some(line) = self.line.take() {
            let _ = line.shutdown(std::net::Shutdown::Both);
        }
    }
}

struct Following {
    pc: Pc,
    wish: Mutex<Wish>,
    woken: Condvar,
    news: Mutex<News>,
    wake: Box<dyn Fn() + Send + Sync>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps the connection of one request where a change of the wish can cut it.
struct Line<'a> {
    of: &'a Following,
    round: u64,
}

impl Line<'_> {
    fn hold(&self, stream: &TcpStream) -> Result<()> {
        let mut wish = lock(&self.of.wish);
        if wish.round != self.round {
            bail!("no longer wanted");
        }
        wish.line = Some(stream.try_clone()?);
        Ok(())
    }
}

/// Keeps up with the player of a PC, on threads of its own: one waits for news while the screens
/// show them, another sends the orders one by one.
pub struct Follower {
    shared: Arc<Following>,
    orders: Sender<Order>,
}

impl Follower {
    /// `wake` is called when there is something new to show.
    pub fn start(pc: Pc, wake: impl Fn() + Send + Sync + 'static) -> Follower {
        let shared = Arc::new(Following {
            pc,
            wish: Mutex::new(Wish {
                visible: true,
                ..Wish::default()
            }),
            woken: Condvar::new(),
            news: Mutex::default(),
            wake: Box::new(wake),
        });
        let (orders, rx) = mpsc::channel();
        let s = shared.clone();
        let _ = std::thread::Builder::new()
            .name("pc news".into())
            .spawn(move || s.follow());
        let s = shared.clone();
        let _ = std::thread::Builder::new()
            .name("pc orders".into())
            .spawn(move || s.send(&rx));
        Follower { shared, orders }
    }

    fn wish(&self, change: impl FnOnce(&mut Wish)) {
        let mut wish = lock(&self.shared.wish);
        let before = (wish.wanted(), wish.queue, wish.quit);
        change(&mut wish);
        if before != (wish.wanted(), wish.queue, wish.quit) {
            wish.changed();
            self.shared.woken.notify_all();
        }
    }

    /// What the screens show now: the player of the PC, and its queue too.
    pub fn want(&self, follow: bool, queue: bool) {
        self.wish(|w| (w.follow, w.queue) = (follow, queue));
    }

    /// Whether the app is on screen.
    pub fn show(&self, visible: bool) {
        self.wish(|w| w.visible = visible);
    }

    pub fn news(&self) -> News {
        lock(&self.shared.news).clone()
    }

    /// The order the PC refused since the last call.
    pub fn take_refused(&self) -> Option<String> {
        lock(&self.shared.news).refused.take()
    }

    pub fn order(&self, order: Order) {
        let mut news = lock(&self.shared.news);
        let position = news.position();
        if let Some(p) = &mut news.playing {
            p.position = position;
            p.expect(&order);
            news.at = Some(Instant::now());
        }
        drop(news);
        let _ = self.orders.send(order);
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.wish(|w| w.quit = true);
    }
}

impl Following {
    fn follow(&self) {
        let mut known: Option<u64> = None;
        let mut queue: Option<u64> = None;
        let mut pause = FIRST_RETRY;
        let mut seen = 0;
        loop {
            let (round, wants_queue) = {
                let wish = lock(&self.wish);
                let idle = |w: &mut Wish| !w.wanted() && !w.quit;
                let wish = (self.woken.wait_while(wish, idle)).unwrap_or_else(|e| e.into_inner());
                if wish.quit {
                    return;
                }
                (wish.round, wish.queue)
            };
            if round != seen {
                // It may have been away for long: what it knows is asked for again.
                (known, queue, pause, seen) = (None, None, FIRST_RETRY, round);
            }
            let line = Line { of: self, round };
            let news = self.pc.state_on(known, Some(&line)).and_then(|state| {
                let new = state.queue.filter(|q| wants_queue && Some(*q) != queue);
                let list = new.map(|_| self.pc.queue()).transpose()?;
                Ok((state, new, list))
            });
            let mut wish = lock(&self.wish);
            wish.line = None;
            if wish.round != round {
                continue;
            }
            match news {
                Ok((state, new, list)) => {
                    drop(wish);
                    known = Some(state.v);
                    queue = new.or(queue);
                    pause = FIRST_RETRY;
                    let mut news = lock(&self.news);
                    news.playing = Some(state);
                    news.at = Some(Instant::now());
                    news.trouble = None;
                    if let Some(list) = list {
                        news.queue = Arc::new(list);
                    }
                    drop(news);
                    (self.wake)();
                }
                Err(e) => {
                    drop(wish);
                    (known, queue) = (None, None);
                    let mut news = lock(&self.news);
                    let position = news.position();
                    if let Some(p) = &mut news.playing {
                        p.position = position;
                    }
                    news.trouble = Some(e.to_string());
                    drop(news);
                    (self.wake)();
                    let wish = lock(&self.wish);
                    let same = |w: &mut Wish| w.round == round;
                    drop(self.woken.wait_timeout_while(wish, pause, same));
                    pause = (pause * 2).min(LAST_RETRY);
                }
            }
        }
    }

    fn send(&self, orders: &Receiver<Order>) {
        while let Ok(first) = orders.recv() {
            let mut waiting = vec![first];
            waiting.extend(orders.try_iter());
            for (i, order) in waiting.iter().enumerate() {
                if waiting.get(i + 1).is_some_and(|n| order.replaced_by(n)) {
                    continue;
                }
                if let Err(e) = self.pc.order(order) {
                    lock(&self.news).refused = Some(e.to_string());
                    (self.wake)();
                }
            }
        }
    }
}

/// The phone's queue for the PC, in the same order and at the same place, without the tracks that
/// only the phone has, and how many those are.
pub fn outgoing(saved: &SavedQueue, playing: bool) -> (link::Queue, usize) {
    let mut queue = link::Queue {
        playing,
        shuffle: saved.shuffle,
        repeat: saved.repeat,
        ..link::Queue::default()
    };
    for (i, (id, ord)) in saved.tracks.iter().enumerate() {
        let Some(token) = token(id) else { continue };
        // If the current one stays here, the next one takes its place, from its beginning.
        if queue.current.is_none() && saved.current.is_some_and(|c| i >= c) {
            queue.current = Some(queue.tracks.len());
            if saved.current == Some(i) {
                queue.position = saved.position.max(0.0);
            }
        }
        queue.tracks.push(Queued {
            id: token.to_string(),
            ord: *ord,
            ..Queued::default()
        });
    }
    let left = saved.tracks.len() - queue.tracks.len();
    (queue, left)
}

/// The queue of the PC for the phone. `sent` is the whole queue of the phone when it was handed
/// over: if the PC still has it, the tracks that only the phone has come back to their places.
pub fn incoming(queue: &link::Queue, sent: Option<&SavedQueue>) -> SavedQueue {
    let ids = |token: &str| TrackId::new(format!("{PREFIX}{token}"));
    let mut back = SavedQueue {
        tracks: (queue.tracks.iter().filter(|t| !t.id.is_empty()))
            .map(|t| (ids(&t.id), t.ord))
            .collect(),
        current: None,
        position: queue.position,
        shuffle: queue.shuffle,
        repeat: queue.repeat,
        auto: Vec::new(),
    };
    let known = |i: &usize| queue.tracks.get(*i).is_some_and(|t| !t.id.is_empty());
    if let Some(at) = queue.current {
        back.current = Some(
            queue.tracks[..at.min(queue.tracks.len())]
                .iter()
                .filter(|t| !t.id.is_empty())
                .count(),
        );
        if !known(&at) {
            back.position = 0.0;
        }
    }
    let Some(sent) = sent else { return back };
    let of_pc: Vec<usize> = (0..sent.tracks.len())
        .filter(|&i| token(&sent.tracks[i].0).is_some())
        .collect();
    let same = of_pc.len() == queue.tracks.len()
        && sent.shuffle == queue.shuffle
        && (of_pc.iter().zip(&queue.tracks))
            .all(|(&i, t)| token(&sent.tracks[i].0) == Some(t.id.as_str()));
    if !same {
        return back;
    }
    SavedQueue {
        tracks: sent.tracks.clone(),
        current: queue.current.and_then(|at| of_pc.get(at).copied()),
        ..back
    }
}

/// The tracks of the queue of the PC that are not in `lib`, made from what the PC says of them, so
/// that the phone can show and play them all the same.
pub fn strangers(
    queue: &link::Queue,
    known: impl Fn(&TrackId) -> bool,
) -> HashMap<TrackId, Arc<Track>> {
    (queue.tracks.iter())
        .filter(|t| !t.id.is_empty())
        .map(|t| (TrackId::new(format!("{PREFIX}{}", t.id)), t))
        .filter(|(id, _)| !known(id))
        .map(|(id, t)| {
            let track = Track {
                id: id.clone(),
                title: t.title.clone(),
                artist: t.artist.clone(),
                ..Track::default()
            };
            (id, Arc::new(track))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(ids: &[&str], current: usize, position: f64) -> SavedQueue {
        SavedQueue {
            tracks: (ids.iter().enumerate())
                .map(|(i, id)| (TrackId::new(*id), i as u64))
                .collect(),
            current: Some(current),
            position,
            ..Default::default()
        }
    }

    const A: &str = "pc:00000000000000aa";
    const B: &str = "pc:00000000000000bb";
    const OWN: &str = "/storage/emulated/0/Music/a.flac";

    #[test]
    fn only_the_tracks_of_the_pc_go_to_the_pc() {
        let (queue, left) = outgoing(&saved(&[OWN, A, OWN, B], 1, 33.0), true);
        let ids: Vec<&str> = queue.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["00000000000000aa", "00000000000000bb"]);
        assert_eq!((left, queue.current, queue.position), (2, Some(0), 33.0));
        assert!(queue.playing);
        // The one that plays stays on the phone: the next one starts from its beginning.
        let (queue, _) = outgoing(&saved(&[A, OWN, B], 1, 33.0), true);
        assert_eq!((queue.current, queue.position), (Some(1), 0.0));
        // Nothing after it is on the PC.
        let (queue, _) = outgoing(&saved(&[A, OWN], 1, 33.0), true);
        assert_eq!((queue.tracks.len(), queue.current), (1, None));
        assert_eq!(outgoing(&saved(&[OWN], 0, 3.0), true).0.tracks, []);
    }

    #[test]
    fn the_queue_comes_back_with_what_had_stayed_on_the_phone() {
        let before = saved(&[OWN, A, OWN, B], 1, 33.0);
        let (mut queue, _) = outgoing(&before, true);
        (queue.current, queue.position) = (Some(1), 12.0);
        let back = incoming(&queue, Some(&before));
        assert_eq!(back.tracks, before.tracks);
        assert_eq!((back.current, back.position), (Some(3), 12.0));
        // Another queue was played on the PC meanwhile: that one comes.
        queue.tracks.swap(0, 1);
        let back = incoming(&queue, Some(&before));
        let ids: Vec<&str> = back.tracks.iter().map(|t| t.0.as_str()).collect();
        assert_eq!(ids, [B, A]);
        assert_eq!(back.current, Some(1));
    }

    #[test]
    fn a_file_outside_the_library_of_the_pc_stays_there() {
        let named = |id: &str, title: &str| Queued {
            id: id.into(),
            title: title.into(),
            ..Default::default()
        };
        let queue = link::Queue {
            tracks: vec![
                named("", "aberta"),
                named("00000000000000aa", "A"),
                named("", "outra"),
                named("00000000000000bb", "B"),
            ],
            current: Some(2),
            position: 50.0,
            ..Default::default()
        };
        let back = incoming(&queue, None);
        assert_eq!(back.tracks.len(), 2);
        assert_eq!((back.current, back.position), (Some(1), 0.0));
        let unknown = strangers(&queue, |id| id.as_str() == A);
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[&TrackId::new(B)].title, "B");
    }

    #[test]
    fn dragging_a_slider_sends_only_where_it_is_now() {
        let drag = [Order::Volume(0.1), Order::Volume(0.2)];
        assert!(drag[0].replaced_by(&drag[1]));
        assert!(!drag[0].replaced_by(&Order::Next));
        assert!(!Order::Next.replaced_by(&Order::Next));
        assert_eq!(drag[1].path(), "/api/volume?to=0.200");
        assert_eq!(Order::Repeat(Repeat::All).path(), "/api/repeat?mode=all");
    }

    #[test]
    fn an_older_pc_is_understood_and_known_by_the_missing_queue() {
        let old = r##"{"v":3,"track":{"uid":4,"title":"T","cover":"/cover/00000000000000aa?r=0"},
            "playing":true,"position":5.5,"volume":0.5,"shuffle":false,"repeat":"one","next":[],
            "colors":{"bg":"#000000"},"out":{"tab":""}}"##;
        let state: Playing = serde_json::from_str(old).unwrap();
        assert_eq!((state.queue, state.repeat()), (None, Repeat::One));
        assert_eq!(state.track.unwrap().cover_id(), TrackId::new(A));
    }

    #[test]
    fn only_a_well_formed_key_is_taken_from_the_answer_to_the_code() {
        let key = "00112233445566778899aabbccddeeff";
        assert_eq!(key_in(&format!("/?k={key}")), Some(key));
        assert_eq!(key_in("/?k=0011"), None);
        assert_eq!(key_in(&format!("/?k={}zz", &key[..30])), None);
        assert_eq!(key_in(&format!("http://evil.example/?k={key}")), None);
    }

    #[test]
    fn the_head_of_an_answer_is_read_and_a_strange_one_is_refused() {
        let answer = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/5000\r\n\
                      Content-Length: 10\r\n\r\n0123456789";
        let mut reader = std::io::Cursor::new(answer.as_bytes());
        let (status, headers) = read_head(&mut reader).unwrap();
        assert_eq!(status, 206);
        assert!(headers.contains(&("content-range".into(), "bytes 0-9/5000".into())));
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "0123456789");
        for strange in ["", "HTTP/1.1\r\n\r\n", "HTTP/1.1 206 Partial"] {
            assert!(read_head(&mut strange.as_bytes()).is_err(), "{strange:?}");
        }
        let endless = format!("HTTP/1.1 200 OK\r\n{}", "X: y\r\n".repeat(4000));
        assert!(read_head(&mut endless.as_bytes()).is_err());
    }

    #[test]
    fn only_tracks_of_the_pc_belong_to_its_source() {
        let files = PcFiles::default();
        let pc = TrackId::new(format!("{PREFIX}0123456789abcdef"));
        assert!(files.owns(&pc));
        assert_eq!(token(&pc), Some("0123456789abcdef"));
        assert_eq!(token(&TrackId::new(format!("{PREFIX}../../x"))), None);
        assert!(!files.owns(&TrackId::new("/storage/emulated/0/Music/a.flac")));
    }
}
