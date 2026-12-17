//! The music a player on the network plays: a speaker, or the browser of the remote control.
//! A [`Shelf`] keeps only the last tracks it was given, each under an address nobody can guess.
//! The speaker fetches them from this small web server; the browser from [`crate::remote`], which
//! asks for its key first.

use crate::decode::{Source, guarded};
use crate::lan;
use crate::library::Track;
use crate::source::{Sources, TrackId};
use anyhow::{Result, anyhow};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use symphonia::core::io::MediaSource;

/// The first port tried; the next ones are used when it is taken.
const PORT: u16 = 6680;
/// Tests never open the PC to the network.
const OPEN_TO: Ipv4Addr = if cfg!(test) {
    Ipv4Addr::LOCALHOST
} else {
    Ipv4Addr::UNSPECIFIED
};
/// The track playing, the next one, and the one before, which the player may still be reading.
const KEEP: usize = 3;
const CONNECTIONS: usize = 16;
const COVER: u32 = 640;
/// The most a request of a speaker may have before its end.
const MAX_HEAD: usize = 16 * 1024;
/// How DLNA devices are told that they can ask for any part, and that the music is not live.
pub const DLNA: &str = "DLNA.ORG_OP=01;DLNA.ORG_FLAGS=01700000000000000000000000000000";

/// The kinds of file a player says it plays as they are, one bit each.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Kinds(u8);

impl Kinds {
    pub const ALL: Kinds = Kinds(u8::MAX);
    /// As the page of the remote control names them.
    const NAMES: [&'static str; 7] = ["flac", "wav", "mp3", "mp4", "aac", "ogg", "opus"];

    /// From names such as `flac,mp3`; unknown ones are left out.
    pub fn parse(text: &str) -> Kinds {
        let bits = (text.split(','))
            .filter_map(|n| Self::NAMES.iter().position(|k| *k == n.trim()))
            .fold(0, |bits, i| bits | 1 << i);
        Kinds(bits)
    }

    fn has(self, name: &str) -> bool {
        (Self::NAMES.iter().position(|k| *k == name)).is_some_and(|i| self.0 & 1 << i != 0)
    }
}

/// What a player plays as it is, and what the rest is converted to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub plays: Kinds,
    /// The highest rate of a lossless file that goes as it is, and of a converted one.
    pub rate: u32,
    /// The most bits a lossless file may have to go as it is.
    pub bits: u32,
    /// A converted file gets 16 bits, rather than the source's up to 24.
    pub sixteen: bool,
    pub cover: bool,
}

/// Google's Default Media Receiver plays FLAC and WAV up to 96 kHz and 24 bits.
pub const SPEAKER: Fit = Fit {
    plays: Kinds::ALL,
    rate: 96_000,
    bits: 24,
    sixteen: false,
    cover: true,
};

impl Fit {
    /// Browsers play lossless files reliably only up to 48 kHz, and the weak ones, such as a game
    /// console's or an old phone's, play 16-bit WAV best. The page shows the cover itself.
    pub fn browser(plays: Kinds) -> Fit {
        Fit {
            plays,
            rate: 48_000,
            bits: 24,
            sixteen: true,
            cover: false,
        }
    }
}

/// A track a player may fetch.
struct Offer {
    token: String,
    audio: Audio,
    kind: &'static str,
    cover: Option<Arc<Vec<u8>>>,
}

enum Audio {
    /// As it is where it is kept: here, or on a server of the listener.
    Track(TrackId),
    /// Converted for the speaker, and deleted with the offer.
    Made(PathBuf),
}

impl Drop for Offer {
    fn drop(&mut self) {
        if let Audio::Made(path) = &self.audio {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The addresses of an offer, without the host.
pub struct Served {
    pub audio: String,
    pub cover: Option<String>,
    pub kind: &'static str,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The last tracks given to one player, and the files converted for it.
pub struct Shelf {
    offers: Mutex<VecDeque<Offer>>,
    sources: Sources,
    /// Where converted tracks are written.
    folder: PathBuf,
}

/// Why a request for audio gets none.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    Missing,
    /// The range asked for is outside the file, of this length.
    Outside(u64),
}

impl Shelf {
    pub fn new(sources: Sources, folder: PathBuf) -> Shelf {
        // What an earlier run converted and could not delete.
        let _ = std::fs::remove_dir_all(&folder);
        Shelf {
            offers: Mutex::default(),
            sources,
            folder,
        }
    }

    /// Makes a track available to the player. What it cannot play as it is gets converted first.
    pub fn offer(&self, track: &Track, fit: &Fit) -> Result<Served> {
        let token = lan::random_key()
            .map(|k| to_hex(&k))
            .ok_or_else(|| anyhow!("o sistema não gerou um código seguro"))?;
        // A file that is not there is told by the player that asks for it, as it can come back.
        let ext = match track.id.path() {
            Some(path) => path.extension().map(|e| e.to_string_lossy().to_lowercase()),
            None => whole(&self.sources, track),
        };
        let kind = (ext.as_deref()).and_then(|ext| playable(track, ext, fit));
        let (audio, kind) = match kind {
            Some(kind) => (Audio::Track(track.id.clone()), kind),
            None => {
                std::fs::create_dir_all(&self.folder)?;
                let path = self.folder.join(format!("{token}.wav"));
                let made = Audio::Made(path.clone());
                if let Err(e) = guarded(|| convert(&self.sources, track, &path, fit)) {
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                (made, "audio/wav")
            }
        };
        let cover = (fit.cover.then(|| self.sources.cover(&track.id)).flatten())
            .and_then(|raw| encode_cover(&raw, COVER))
            .map(Arc::new);
        let ext = match kind {
            "audio/wav" => "wav",
            _ => ext.as_deref().filter(|e| is_plain(e)).unwrap_or("audio"),
        };
        let served = Served {
            audio: format!("/{token}/audio.{ext}"),
            cover: cover.as_ref().map(|_| format!("/{token}/cover.jpg")),
            kind,
        };
        let mut offers = lock(&self.offers);
        offers.push_back(Offer {
            token,
            audio,
            kind,
            cover,
        });
        while offers.len() > KEEP {
            offers.pop_front();
        }
        Ok(served)
    }

    /// The part of an offer's audio that a request asks for with its `Range` header.
    pub fn piece(&self, token: &str, range: Option<&str>) -> Result<Piece, Refusal> {
        // Opened after the lock is gone: a file on a server takes a while.
        let (id, kind) = {
            let offers = lock(&self.offers);
            let offer = (offers.iter().find(|o| o.token == token)).ok_or(Refusal::Missing)?;
            match &offer.audio {
                Audio::Track(id) => (id.clone(), offer.kind),
                Audio::Made(path) => (TrackId::local(path), offer.kind),
            }
        };
        if let Some(path) = id.path() {
            return Piece::open(path, kind, range);
        }
        let media = self.sources.open(&id).map_err(|_| Refusal::Missing)?;
        Piece::of(media.stream, kind, range)
    }

    fn cover(&self, token: &str) -> Option<Option<Arc<Vec<u8>>>> {
        let offers = lock(&self.offers);
        offers
            .iter()
            .find(|o| o.token == token)
            .map(|o| o.cover.clone())
    }

    fn clear(&self) {
        lock(&self.offers).clear();
    }
}

/// A run of bytes of a track, ready to be sent.
pub struct Piece {
    file: Box<dyn MediaSource>,
    pub kind: &'static str,
    first: u64,
    end: u64,
    length: u64,
    /// A range was asked for.
    partial: bool,
}

impl Piece {
    /// The part of the file at `path` that a `Range` header asks for, or all of it.
    pub fn open(path: &Path, kind: &'static str, range: Option<&str>) -> Result<Piece, Refusal> {
        let file = File::open(path).map_err(|_| Refusal::Missing)?;
        Piece::of(Box::new(file), kind, range)
    }

    fn of(
        file: Box<dyn MediaSource>,
        kind: &'static str,
        range: Option<&str>,
    ) -> Result<Piece, Refusal> {
        let length = file.byte_len().ok_or(Refusal::Missing)?;
        let (first, end) = match parse_range(range, length) {
            Ok(None) => (0, length),
            Ok(Some((first, last))) => (first, last + 1),
            Err(()) => return Err(Refusal::Outside(length)),
        };
        Ok(Piece {
            file,
            kind,
            first,
            end,
            length,
            partial: range.is_some(),
        })
    }

    pub fn status(&self) -> u16 {
        if self.partial { 206 } else { 200 }
    }

    pub fn size(&self) -> u64 {
        self.end - self.first
    }

    /// What tells the player about the range, besides the type and the length.
    pub fn headers(&self) -> Vec<String> {
        let mut headers = vec!["Accept-Ranges: bytes".to_string()];
        if self.partial {
            let (first, last, length) = (self.first, self.end - 1, self.length);
            headers.push(format!("Content-Range: bytes {first}-{last}/{length}"));
        }
        headers
    }

    /// Sends the bytes, unless `stop` is set meanwhile: a whole track takes a while.
    pub fn send(&mut self, out: &mut impl Write, stop: &AtomicBool) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(self.first))?;
        let mut buffer = vec![0; 64 * 1024];
        let mut left = self.size();
        while left > 0 {
            if stop.load(SeqCst) {
                return Err(ErrorKind::Interrupted.into());
            }
            let want = buffer
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            let n = self.file.read(&mut buffer[..want])?;
            if n == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            out.write_all(&buffer[..n])?;
            left -= n as u64;
        }
        Ok(())
    }
}

struct Shared {
    shelf: Shelf,
    stop: AtomicBool,
    active: AtomicUsize,
}

pub struct MediaServer {
    shared: Arc<Shared>,
    port: u16,
}

impl MediaServer {
    pub fn start(sources: Sources, folder: PathBuf) -> io::Result<Arc<MediaServer>> {
        let shelf = Shelf::new(sources, folder);
        let ports = (PORT..PORT + 20).chain([0]);
        let listener = ports
            .filter_map(|p| TcpListener::bind((OPEN_TO, p)).ok())
            .next()
            .ok_or_else(|| io::Error::from(ErrorKind::AddrInUse))?;
        // Without this, accept would wait forever and the server could not stop.
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            shelf,
            stop: AtomicBool::new(false),
            active: AtomicUsize::new(0),
        });
        let s = shared.clone();
        std::thread::Builder::new()
            .name("cast media".into())
            .spawn(move || listen(listener, &s))?;
        Ok(Arc::new(MediaServer { shared, port }))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Makes a track available to the speaker.
    pub fn offer(&self, track: &Track, fit: &Fit) -> Result<Served> {
        self.shared.shelf.offer(track, fit)
    }

    /// For the devices that are sent the sound itself.
    pub fn sources(&self) -> Sources {
        self.shared.shelf.sources.clone()
    }
}

impl Drop for MediaServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        self.shared.shelf.clear();
    }
}

/// What a track that is not in a file here would be called, when it is a whole file elsewhere.
fn whole(sources: &Sources, track: &Track) -> Option<String> {
    if track.id.part().is_some() {
        return None;
    }
    let media = sources.open(&track.id).ok()?;
    (media.part.is_none() && media.stream.byte_len().is_some())
        .then(|| media.extension.unwrap_or_default().to_lowercase())
}

/// Fit for an address as it is.
fn is_plain(ext: &str) -> bool {
    (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The addresses a request may come from: this device and the local network.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_loopback() || a.is_private() || a.is_link_local(),
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v4) => is_private(IpAddr::V4(v4)),
            None => a.is_loopback() || a.is_unicast_link_local() || a.is_unique_local(),
        },
    }
}

pub fn encode_cover(raw: &[u8], size: u32) -> Option<Vec<u8>> {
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

/// The type of a file the player plays as it is.
fn playable(track: &Track, ext: &str, fit: &Fit) -> Option<&'static str> {
    let fits = track.rate <= fit.rate && track.bits.is_none_or(|b| b <= fit.bits);
    let (name, kind) = match track.codec.as_str() {
        "FLAC" if fits => ("flac", "audio/flac"),
        "WAV" if fits => ("wav", "audio/wav"),
        "MP3" => ("mp3", "audio/mpeg"),
        "AAC" if ext == "aac" => ("aac", "audio/aac"),
        "AAC" => ("mp4", "audio/mp4"),
        "Vorbis" => ("ogg", "audio/ogg"),
        "Opus" => ("opus", "audio/ogg"),
        _ => return None,
    };
    fit.plays.has(name).then_some(kind)
}

/// Writes the track as a WAV file the player can play: at most the rate of `fit`, two channels,
/// and 16 bits or up to 24.
fn convert(sources: &Sources, track: &Track, path: &Path, fit: &Fit) -> Result<()> {
    let mut source = Source::open(sources.open(&track.id)?, 0.0)?;
    let mut block = Vec::new();
    let format = source
        .next(&mut block)?
        .ok_or_else(|| anyhow!("a faixa não tem som"))?;
    let mut factor = 1;
    while format.rate / factor > fit.rate {
        factor *= 2;
    }
    let from = format.channels.max(1) as usize;
    let mut shrink = Shrink {
        factor: factor as usize,
        sums: vec![0; from.min(2)],
        count: 0,
        bytes: if fit.sixteen || format.bits.is_some_and(|b| b <= 16) {
            2
        } else {
            3
        },
        frames: 0,
    };
    let rate = format.rate / factor;
    let mut out = BufWriter::new(File::create(path)?);
    out.write_all(&wav_header(rate, &shrink, 0))?;
    loop {
        shrink.write(&mut out, &block, from)?;
        match source.next(&mut block)? {
            // A format change inside one file is rare enough to be treated as its end.
            Some(f) if f == format => {}
            _ => break,
        }
    }
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&wav_header(rate, &shrink, shrink.frames))?;
    out.flush()?;
    Ok(())
}

/// Lowers the rate by averaging `factor` frames, and keeps the first two channels.
struct Shrink {
    factor: usize,
    sums: Vec<i64>,
    count: usize,
    /// Bytes per sample written.
    bytes: usize,
    frames: u64,
}

impl Shrink {
    fn write(&mut self, out: &mut impl Write, block: &[i32], channels: usize) -> io::Result<()> {
        for frame in block.chunks_exact(channels) {
            for (sum, &s) in self.sums.iter_mut().zip(frame) {
                *sum += i64::from(s);
            }
            self.count += 1;
            if self.count == self.factor {
                for sum in &mut self.sums {
                    let sample = (*sum / self.factor as i64) as i32;
                    // Samples are left-justified: the top bytes carry them.
                    out.write_all(&sample.to_le_bytes()[4 - self.bytes..])?;
                    *sum = 0;
                }
                self.count = 0;
                self.frames += 1;
            }
        }
        Ok(())
    }
}

fn wav_header(rate: u32, shrink: &Shrink, frames: u64) -> Vec<u8> {
    let channels = shrink.sums.len() as u16;
    let align = channels * shrink.bytes as u16;
    let data = (frames * align as u64).min(u32::MAX as u64 - 36) as u32;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(data + 36).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&channels.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * align as u32).to_le_bytes());
    h.extend_from_slice(&align.to_le_bytes());
    h.extend_from_slice(&(shrink.bytes as u16 * 8).to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data.to_le_bytes());
    h
}

fn listen(listener: TcpListener, shared: &Arc<Shared>) {
    while !shared.stop.load(SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => admit(stream, peer, shared),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn admit(stream: TcpStream, peer: SocketAddr, shared: &Arc<Shared>) {
    // Only devices on the same network.
    if !is_private(peer.ip()) {
        return;
    }
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    // A paused speaker stops reading for a while; past this it asks again for the rest.
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
    if shared.active.fetch_add(1, SeqCst) >= CONNECTIONS {
        shared.active.fetch_sub(1, SeqCst);
        return;
    }
    let s = shared.clone();
    let spawned = std::thread::Builder::new()
        .name("cast media connection".into())
        .spawn(move || {
            serve(stream, &s);
            s.active.fetch_sub(1, SeqCst);
        });
    if spawned.is_err() {
        shared.active.fetch_sub(1, SeqCst);
    }
}

/// What a speaker asks for.
struct Ask {
    method: String,
    path: String,
    range: Option<String>,
}

/// Reads a request, which ends with an empty line and never has a body here.
fn read_ask(head: &str) -> Option<Ask> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?, first.next()?);
    let range = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("range"));
    // Some speakers give the whole address.
    let path = match path.strip_prefix("http://") {
        Some(rest) => &rest[rest.find('/')?..],
        None => path,
    };
    Some(Ask {
        method: method.into(),
        path: path.into(),
        range: range.map(|r| r.1.trim().to_string()),
    })
}

fn serve(mut stream: TcpStream, shared: &Shared) {
    let mut buffer = Vec::new();
    let mut chunk = [0; 2048];
    let ask = loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            match read_ask(&String::from_utf8_lossy(&buffer[..end])) {
                Some(ask) => break ask,
                None => return,
            }
        }
        if buffer.len() > MAX_HEAD {
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    };
    let _ = respond(&ask, shared, &mut stream);
    let _ = stream.shutdown(Shutdown::Both);
}

fn respond(ask: &Ask, shared: &Shared, out: &mut impl Write) -> io::Result<()> {
    if ask.method != "GET" && ask.method != "HEAD" {
        return reply(out, 405, &[], &[]);
    }
    let (token, name) = (ask.path.trim_start_matches('/'))
        .split_once('/')
        .unwrap_or_default();
    let shelf = &shared.shelf;
    if name == "cover.jpg" {
        return match shelf.cover(token).flatten() {
            Some(bytes) if ask.method == "GET" => {
                reply(out, 200, &["Content-Type: image/jpeg"], &bytes)
            }
            Some(_) => reply(out, 200, &["Content-Type: image/jpeg"], &[]),
            None => reply(out, 404, &[], &[]),
        };
    }
    let mut piece = match shelf.piece(token, ask.range.as_deref()) {
        Ok(piece) => piece,
        Err(Refusal::Missing) => return reply(out, 404, &[], &[]),
        Err(Refusal::Outside(length)) => {
            let unsatisfied = format!("Content-Range: bytes */{length}");
            return reply(out, 416, &[&unsatisfied], &[]);
        }
    };
    let mut headers = piece.headers();
    headers.push(format!("Content-Type: {}", piece.kind));
    headers.push(format!("Content-Length: {}", piece.size()));
    headers.push(format!("contentFeatures.dlna.org: {DLNA}"));
    headers.push("transferMode.dlna.org: Streaming".into());
    let names: Vec<&str> = headers.iter().map(String::as_str).collect();
    write_head(out, piece.status(), &names)?;
    if ask.method == "GET" {
        piece.send(out, &shared.stop)?;
    }
    out.flush()
}

/// The one byte range asked for, inclusive; `Err` when it is outside the file.
fn parse_range(header: Option<&str>, length: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = header else {
        return Ok(None);
    };
    let spec = spec.trim().strip_prefix("bytes=").ok_or(())?;
    // Several ranges at once: a player never asks for that, and the whole file answers it.
    if spec.contains(',') {
        return Ok(None);
    }
    if length == 0 {
        return Err(());
    }
    let (a, b) = spec.split_once('-').ok_or(())?;
    let (a, b) = (a.trim(), b.trim());
    let number = |t: &str| t.parse::<u64>().map_err(|_| ());
    let (first, last) = match (a.is_empty(), b.is_empty()) {
        (true, false) => {
            let n = number(b)?.min(length);
            if n == 0 {
                return Err(());
            }
            (length - n, length - 1)
        }
        (false, true) => (number(a)?, length - 1),
        (false, false) => (number(a)?, number(b)?.min(length - 1)),
        (true, true) => return Err(()),
    };
    if first >= length || first > last {
        return Err(());
    }
    Ok(Some((first, last)))
}

fn write_head(out: &mut impl Write, status: u16, headers: &[&str]) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Range Not Satisfiable",
    };
    let mut text = format!(
        "HTTP/1.1 {status} {reason}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\n"
    );
    for h in headers {
        text.push_str(h);
        text.push_str("\r\n");
    }
    text.push_str("\r\n");
    out.write_all(text.as_bytes())
}

fn reply(out: &mut impl Write, status: u16, headers: &[&str], body: &[u8]) -> io::Result<()> {
    let length = format!("Content-Length: {}", body.len());
    let mut all = headers.to_vec();
    all.push(&length);
    write_head(out, status, &all)?;
    out.write_all(body)?;
    out.flush()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::decode::tests::{noise, temp, write_wav};
    use crate::source::{LocalFiles, TrackId};

    pub fn server() -> Arc<MediaServer> {
        let folder = temp(&format!("cast-{}", to_hex(&lan::random_key().unwrap())));
        MediaServer::start(Sources::new(vec![Box::new(LocalFiles)]), folder).unwrap()
    }

    pub fn flac(path: &Path, title: &str) -> Arc<Track> {
        Arc::new(Track {
            id: TrackId::local(path),
            title: title.into(),
            artist: "Artista".into(),
            album: "Álbum".into(),
            codec: "FLAC".into(),
            rate: 44_100,
            bits: Some(16),
            seconds: 200.0,
            ..Default::default()
        })
    }

    /// The status, the headers in lower case and the body.
    fn get(port: u16, path: &str, extra: &str) -> (u16, String, Vec<u8>) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}\r\n");
        s.write_all(request.as_bytes()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&all[..end]).to_lowercase();
        let status = head[9..12].parse().unwrap();
        (status, head, all[end + 4..].to_vec())
    }

    #[test]
    fn the_speaker_gets_the_file_only_with_its_token_and_in_any_range() {
        let path = temp("cast-served.flac");
        let bytes: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let media = server();
        let served = media.offer(&flac(&path, "Uma"), &SPEAKER).unwrap();
        assert_eq!(served.kind, "audio/flac");
        assert!(served.audio.ends_with("/audio.flac"));
        let port = media.port();

        let (status, head, body) = get(port, &served.audio, "");
        assert_eq!((status, body.as_slice()), (200, bytes.as_slice()));
        assert!(head.contains("accept-ranges: bytes"));
        let (status, head, body) = get(port, &served.audio, "Range: bytes=100-199\r\n");
        assert_eq!((status, body.as_slice()), (206, &bytes[100..200]));
        assert!(head.contains("content-range: bytes 100-199/5000"));
        let (_, _, body) = get(port, &served.audio, "Range: bytes=4990-\r\n");
        assert_eq!(body, &bytes[4990..]);
        let (_, _, body) = get(port, &served.audio, "Range: bytes=-10\r\n");
        assert_eq!(body, &bytes[4990..]);
        let (status, head, _) = get(port, &served.audio, "Range: bytes=6000-\r\n");
        assert_eq!(status, 416);
        assert!(head.contains("content-range: bytes */5000"));

        let token = served.audio.split('/').nth(1).unwrap();
        assert_eq!(token.len(), 32);
        let mut wrong = token.to_string();
        wrong.replace_range(..1, if token.starts_with('0') { "1" } else { "0" });
        assert_eq!(get(port, &format!("/{wrong}/audio.flac"), "").0, 404);
        assert_eq!(get(port, "/", "").0, 404);
        assert_eq!(get(port, &format!("/{token}/cover.jpg"), "").0, 404);
    }

    #[test]
    fn a_file_on_a_server_of_the_listener_goes_on_as_it_is() {
        let memory = crate::source::tests::Memory(b"fLaC and the rest".to_vec());
        let folder = temp("cast-elsewhere");
        let media = MediaServer::start(Sources::new(vec![Box::new(memory)]), folder).unwrap();
        let mut track = Track {
            id: TrackId::new("memory:1"),
            ..track_of("FLAC", 96_000, Some(24))
        };
        let served = media.offer(&track, &SPEAKER).unwrap();
        assert_eq!(served.kind, "audio/flac");
        let (status, _, body) = get(media.port(), &served.audio, "Range: bytes=5-7\r\n");
        assert_eq!((status, &body[..]), (206, &b"and"[..]));
        // A part of a file is not a file.
        track.id = TrackId::new("memory:1|2:150-300");
        assert!(media.offer(&track, &SPEAKER).is_err());
    }

    #[test]
    fn only_the_last_tracks_stay_reachable() {
        let path = temp("cast-old.flac");
        std::fs::write(&path, b"fLaC").unwrap();
        let media = server();
        let first = media.offer(&flac(&path, "A"), &SPEAKER).unwrap();
        for _ in 0..KEEP {
            media.offer(&flac(&path, "B"), &SPEAKER).unwrap();
        }
        assert_eq!(get(media.port(), &first.audio, "").0, 404);
    }

    #[test]
    fn a_track_above_96_khz_is_converted_to_a_wav_the_speaker_plays() {
        let path = temp("cast-192.wav");
        let signal = noise(2 * 19_200, 24);
        write_wav(&path, &signal, 192_000, 2, 24);
        let track = Track {
            codec: "WAV".into(),
            rate: 192_000,
            bits: Some(24),
            ..(*flac(&path, "Alta")).clone()
        };
        let media = server();
        let served = media.offer(&track, &SPEAKER).unwrap();
        assert_eq!(served.kind, "audio/wav");
        let (status, _, body) = get(media.port(), &served.audio, "");
        assert_eq!(status, 200);
        let field = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
        assert_eq!(field(24), 96_000, "the rate was not halved");
        assert_eq!(u16::from_le_bytes([body[34], body[35]]), 24);
        // Half the frames, of two channels of three bytes.
        assert_eq!(field(40) as usize, signal.len() / 2 * 3);
        assert_eq!(body.len(), 44 + field(40) as usize);
        // The first sample is the average of the first two of its channel.
        let first = i32::from_le_bytes([0, body[44], body[45], body[46]]);
        let average = ((signal[0] as i64 + signal[2] as i64) / 2) as i32;
        assert_eq!(first >> 8, average >> 8);
    }

    fn track_of(codec: &str, rate: u32, bits: Option<u32>) -> Track {
        Track {
            id: TrackId::local(Path::new("C:/m/a.flac")),
            codec: codec.into(),
            rate,
            bits,
            ..Default::default()
        }
    }

    #[test]
    fn the_files_the_receiver_plays_are_served_as_they_are() {
        let at = |codec, rate, bits| playable(&track_of(codec, rate, bits), "x", &SPEAKER);
        assert_eq!(at("FLAC", 96_000, Some(24)), Some("audio/flac"));
        assert_eq!(at("FLAC", 192_000, Some(24)), None);
        assert_eq!(at("MP3", 44_100, None), Some("audio/mpeg"));
        assert_eq!(at("Opus", 48_000, None), Some("audio/ogg"));
        assert_eq!(at("ALAC", 44_100, Some(16)), None);
        assert_eq!(at("AIFF", 44_100, Some(16)), None);
        assert_eq!(at("WAV", 48_000, Some(32)), None);
    }

    #[test]
    fn a_browser_gets_the_file_only_in_a_kind_it_said_it_plays() {
        let phone = Fit::browser(Kinds::parse("flac, mp3,mp4,ogg,midi"));
        let at = |fit: &Fit, codec, rate, bits| playable(&track_of(codec, rate, bits), "x", fit);
        assert_eq!(at(&phone, "FLAC", 44_100, Some(16)), Some("audio/flac"));
        assert_eq!(at(&phone, "FLAC", 48_000, Some(24)), Some("audio/flac"));
        // Hi-res is converted even for a browser that says it plays FLAC.
        assert_eq!(at(&phone, "FLAC", 96_000, Some(24)), None);
        assert_eq!(at(&phone, "FLAC", 192_000, Some(24)), None);
        assert_eq!(at(&phone, "MP3", 44_100, None), Some("audio/mpeg"));
        assert_eq!(at(&phone, "AAC", 44_100, None), Some("audio/mp4"));
        assert_eq!(at(&phone, "Vorbis", 44_100, None), Some("audio/ogg"));
        // Ogg Vorbis is no promise of Opus, and WAV was not named.
        assert_eq!(at(&phone, "Opus", 48_000, None), None);
        assert_eq!(at(&phone, "WAV", 44_100, Some(16)), None);
        // A console that plays almost nothing gets everything converted.
        let console = Fit::browser(Kinds::parse("wav"));
        assert_eq!(at(&console, "WAV", 48_000, Some(16)), Some("audio/wav"));
        assert_eq!(at(&console, "FLAC", 44_100, Some(16)), None);
        assert_eq!(at(&console, "MP3", 44_100, None), None);
        assert_eq!(Kinds::parse(""), Kinds::default());
    }

    #[test]
    fn a_browser_that_cannot_play_hi_res_gets_16_bits_at_48_khz() {
        let path = temp("browser-192.wav");
        let signal = noise(2 * 19_200, 24);
        write_wav(&path, &signal, 192_000, 2, 24);
        let track = Track {
            codec: "WAV".into(),
            rate: 192_000,
            bits: Some(24),
            ..(*flac(&path, "Alta")).clone()
        };
        let folder = temp(&format!("browser-{}", to_hex(&lan::random_key().unwrap())));
        let shelf = Shelf::new(Sources::new(vec![Box::new(LocalFiles)]), folder);
        let served = shelf.offer(&track, &Fit::browser(Kinds::ALL)).unwrap();
        assert_eq!((served.kind, served.cover), ("audio/wav", None));
        let token = served.audio.split('/').nth(1).unwrap();
        let mut piece = shelf.piece(token, None).unwrap();
        let mut body = Vec::new();
        piece.send(&mut body, &AtomicBool::new(false)).unwrap();
        let field = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
        assert_eq!(field(24), 48_000);
        assert_eq!(u16::from_le_bytes([body[34], body[35]]), 16);
        assert_eq!(field(40) as usize, signal.len() / 4 * 2);
        // The first sample is the top of the average of the first four of its channel.
        let first = i16::from_le_bytes([body[44], body[45]]) as i32;
        let sum: i64 = (0..4).map(|i| signal[2 * i] as i64).sum();
        assert_eq!(first, ((sum / 4) as i32) >> 16);
        // Stopping the server stops a long answer.
        let mut cut = Vec::new();
        assert!(piece.send(&mut cut, &AtomicBool::new(true)).is_err());
        assert!(cut.is_empty());
    }
}
