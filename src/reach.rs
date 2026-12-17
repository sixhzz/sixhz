//! How each kind of server of `servers.rs` is spoken to: Subsonic, Jellyfin and WebDAV.

use crate::blocks::{BlockFile, PLAY};
use crate::library::{EXTENSIONS, Track};
use crate::servers::{Entry, Files, Item, Kind, Reach, Server, Tree};
use crate::source::TrackId;
use crate::web;
use anyhow::{Result, anyhow, bail};
use chrono::DateTime;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Cursor, ErrorKind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use symphonia::core::io::MediaSource;

const PAGE: usize = 500;
pub const SILENT: &str =
    "O servidor não respondeu. Confira o endereço, a rede e, se for https, o certificado";
const OTHER: &str = "Não há um servidor desse tipo neste endereço";
pub const AGAIN: &str = "A sessão deste servidor se perdeu. Remova e adicione de novo";

type Headers = Vec<(String, String)>;

/// What is kept of a password: for some servers a key that can be taken back there.
pub fn secret(server: &Server, password: String) -> Result<String> {
    match server.kind {
        Kind::Jellyfin => Jellyfin::sign_in(server, &password),
        _ => Ok(password),
    }
}

pub fn new(server: &Server, secret: &str) -> Result<Arc<dyn Reach>> {
    let server = server.clone();
    Ok(match server.kind {
        Kind::Subsonic => Arc::new(Subsonic {
            server,
            password: secret.into(),
            plain: AtomicBool::new(false),
        }),
        Kind::Jellyfin => Arc::new(Jellyfin::new(server, secret)?),
        Kind::WebDav => {
            let tree = Box::new(Dav::new(server.clone(), secret));
            Arc::new(Files { server, tree })
        }
        #[cfg(any(target_os = "android", test))]
        Kind::Smb => {
            let tree = Box::new(crate::smb::Share::new(&server, secret)?);
            Arc::new(Files { server, tree })
        }
        #[cfg(not(any(target_os = "android", test)))]
        Kind::Smb => bail!("No PC, adicione a pasta de rede em Pastas de música"),
    })
}

fn ask(
    method: &str,
    address: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>)> {
    web::request(method, address, headers, body, 30).ok_or_else(|| anyhow!(SILENT))
}

fn refused(status: u16) -> anyhow::Error {
    match status {
        401 | 403 => anyhow!("O servidor recusou o usuário ou a senha"),
        404 => anyhow!(OTHER),
        s => anyhow!("O servidor respondeu com o erro {s}"),
    }
}

fn as_refs(headers: &Headers) -> Vec<(&str, &str)> {
    headers.iter().map(|(a, b)| (&**a, &**b)).collect()
}

/// A file behind an address, read in ranges.
fn web_file(address: String, headers: Headers, size: u64, block: usize) -> BlockFile {
    let fetch = move |at: u64, n: usize| {
        let range = format!("bytes={at}-{}", at + n as u64 - 1);
        let mut all = vec![("Range", &*range), ("Accept-Encoding", "identity")];
        all.extend(as_refs(&headers));
        let answer = web::request("GET", &address, &all, None, 30);
        match answer.ok_or(ErrorKind::TimedOut)? {
            (206, bytes) => Ok((at, bytes)),
            (200, bytes) if bytes.len() as u64 == size => Ok((0, bytes)),
            (404, _) => Err(ErrorKind::NotFound.into()),
            (401 | 403, _) => Err(ErrorKind::PermissionDenied.into()),
            (200, _) => Err(io::Error::other("the server does not give parts of files")),
            (s, _) => Err(io::Error::other(format!("the server answered {s}"))),
        }
    };
    BlockFile::new(Arc::new(fetch), size, block)
}

/// All of a file whose size is not known, as when the server makes it on the way.
fn whole(address: &str, headers: &[(&str, &str)]) -> Result<Box<dyn MediaSource>> {
    match web::request("GET", address, headers, None, 120) {
        Some((200, bytes)) if !bytes.is_empty() => Ok(Box::new(Cursor::new(bytes))),
        Some((s, _)) => Err(refused(s)),
        None => bail!(SILENT),
    }
}

/// An image, and not the text of an error.
fn picture(address: &str, headers: &[(&str, &str)]) -> Option<Vec<u8>> {
    let (status, bytes) = web::request("GET", address, headers, None, 15)?;
    (status == 200 && image::guess_format(&bytes).is_ok()).then_some(bytes)
}

/// True when the decoder of the app reads such files.
pub fn plays(ext: &str) -> bool {
    EXTENSIONS.contains(&ext)
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn number(v: &Value) -> u64 {
    let real = || v.as_f64().map(|f| f as u64);
    v.as_u64().or_else(real).unwrap_or(0)
}

fn or(text: String, other: &str) -> String {
    if text.is_empty() { other.into() } else { text }
}

fn moment(text: &str) -> u64 {
    let parse =
        |t: &str| DateTime::parse_from_rfc3339(t).or_else(|_| DateTime::parse_from_rfc2822(t));
    let time = parse(text).or_else(|_| parse(&format!("{text}Z")));
    time.map_or(0, |t| t.timestamp().max(0) as u64)
}

/// Fills in how good a file is from what a server says, which may be little.
pub fn quality(track: &mut Track, ext: &str, rate: u64, bits: u64, kbps: u64) {
    let codec = match ext {
        "flac" => "FLAC",
        "wav" => "WAV",
        "aif" | "aiff" => "AIFF",
        "mp3" => "MP3",
        "ogg" | "oga" => "Vorbis",
        "opus" => "Opus",
        "m4a" | "mp4" | "alac" if bits > 0 => "ALAC",
        "m4a" | "mp4" | "aac" => "AAC",
        "dsf" | "dff" => "DSD",
        _ => "Áudio",
    };
    track.codec = codec.into();
    track.kbps = kbps as u32;
    track.rate = if rate > 0 { rate as u32 } else { 44_100 };
    track.bits = match codec {
        "FLAC" | "WAV" | "AIFF" | "ALAC" if bits > 0 => Some(bits as u32),
        "FLAC" | "WAV" | "AIFF" | "ALAC" => Some(16),
        "DSD" => Some(1),
        _ => None,
    };
}

fn chance() -> u64 {
    RandomState::new().hash_one(0)
}

struct Subsonic {
    server: Server,
    password: String,
    /// The server does not take the password through MD5.
    plain: AtomicBool,
}

impl Subsonic {
    fn address(&self, method: &str, rest: &str) -> String {
        let user = web::escape(&self.server.user);
        let proof = if self.plain.load(Relaxed) {
            let hex = self.password.bytes().map(|b| format!("{b:02x}"));
            format!("p=enc:{}", hex.collect::<String>())
        } else {
            let salt = format!("{:016x}", chance());
            let token = md5::compute(format!("{}{salt}", self.password));
            format!("t={token:x}&s={salt}")
        };
        let base = &self.server.address;
        format!("{base}/rest/{method}.view?u={user}&{proof}&v=1.16.1&c=sixhz&f=json{rest}")
    }

    fn call(&self, method: &str, rest: &str) -> Result<Value> {
        let (status, body) = ask("GET", &self.address(method, rest), &[], None)?;
        if status != 200 {
            return Err(refused(status));
        }
        let mut all: Value = serde_json::from_slice(&body).map_err(|_| anyhow!(OTHER))?;
        let answer = all["subsonic-response"].take();
        match (answer["status"].as_str(), answer["error"]["code"].as_u64()) {
            (Some("ok"), _) => Ok(answer),
            (_, Some(41)) if !self.plain.swap(true, Relaxed) => self.call(method, rest),
            (_, Some(40 | 41 | 44)) => Err(refused(401)),
            (_, Some(_)) => bail!("O servidor disse: {}", text(&answer["error"]["message"])),
            _ => bail!(OTHER),
        }
    }

    fn entry(&self, song: &Value, owners: &HashMap<String, String>) -> Option<Entry> {
        let id = text(&song["id"]);
        if id.is_empty() || song["isDir"].as_bool() == Some(true) || song["type"] == "podcast" {
            return None;
        }
        let artist = or(text(&song["displayArtist"]), &text(&song["artist"]));
        let artist = or(artist, "Artista desconhecido");
        let owner = owners.get(&text(&song["albumId"])).map_or("", |a| a);
        let owner = or(text(&song["displayAlbumArtist"]), owner);
        let ext = text(&song["suffix"]).to_lowercase();
        let year = song["year"].as_u64().filter(|y| *y > 0);
        let mut track = Track {
            id: self.server.track(&id),
            title: or(text(&song["title"]), "Sem título"),
            album: text(&song["album"]),
            album_artist: or(owner, &artist),
            artist,
            genre: text(&song["genre"]),
            year: year.map(|y| y as u32),
            disc: number(&song["discNumber"]).max(1) as u32,
            number: number(&song["track"]) as u32,
            seconds: song["duration"].as_f64().unwrap_or(0.0),
            size: number(&song["size"]),
            added: moment(&text(&song["created"])),
            folder: self.server.label(),
            ..Default::default()
        };
        let [rate, bits, kbps] = ["samplingRate", "bitDepth", "bitRate"].map(|k| number(&song[k]));
        quality(&mut track, &ext, rate, bits, kbps);
        Some(Entry {
            track,
            cover: text(&song["coverArt"]),
            ext,
        })
    }
}

/// What was read so far, each track once.
#[derive(Default)]
struct Found(Vec<Entry>, HashSet<TrackId>);

impl Found {
    /// False when there was nothing new: some servers give the last page for ever.
    fn take(&mut self, new: impl Iterator<Item = Entry>) -> bool {
        let before = self.0.len();
        let seen = &mut self.1;
        self.0
            .extend(new.filter(|e| seen.insert(e.track.id.clone())));
        self.0.len() > before
    }
}

fn each(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

impl Reach for Subsonic {
    fn list(&self, _: &[Entry], said: &dyn Fn(usize)) -> Result<Vec<Entry>> {
        let (mut owners, mut order) = (HashMap::new(), Vec::new());
        for page in 0.. {
            let start = page * PAGE;
            let rest = format!("&type=alphabeticalByName&size={PAGE}&offset={start}");
            let answer = self.call("getAlbumList2", &rest)?;
            let before = order.len();
            for album in each(&answer["albumList2"]["album"]) {
                let id = text(&album["id"]);
                let owner = or(text(&album["displayArtist"]), &text(&album["artist"]));
                if owners.insert(id.clone(), owner).is_none() {
                    order.push(id);
                }
            }
            if order.len() == before {
                break;
            }
        }
        let mut found = Found::default();
        // An empty search gives everything; older servers want it between quotes.
        for query in ["", "%22%22"] {
            for page in 0.. {
                let start = page * PAGE;
                let count = format!("songCount={PAGE}&songOffset={start}");
                let rest = format!("&query={query}&artistCount=0&albumCount=0&{count}");
                let Ok(answer) = self.call("search3", &rest) else {
                    break;
                };
                let songs = each(&answer["searchResult3"]["song"]);
                if !found.take(songs.filter_map(|s| self.entry(s, &owners))) {
                    break;
                }
                said(found.0.len());
            }
            if !found.0.is_empty() {
                return Ok(found.0);
            }
        }
        for id in &order {
            let answer = self.call("getAlbum", &format!("&id={}", web::escape(id)))?;
            let songs = each(&answer["album"]["song"]);
            found.take(songs.filter_map(|s| self.entry(s, &owners)));
            said(found.0.len());
        }
        Ok(found.0)
    }

    fn open(&self, file: &str, size: u64, ext: &str) -> Result<Box<dyn MediaSource>> {
        let id = web::escape(file);
        if !plays(ext) || size == 0 {
            let rest = format!("&id={id}&format=mp3&maxBitRate=320");
            return whole(&self.address("stream", &rest), &[]);
        }
        let address = self.address("stream", &format!("&id={id}&format=raw"));
        Ok(Box::new(web_file(address, Vec::new(), size, PLAY)))
    }

    fn cover(&self, file: &str, _: u64, cover: &str) -> Option<Vec<u8>> {
        let id = web::escape(if cover.is_empty() { file } else { cover });
        let rest = format!("&id={id}&size=1200");
        picture(&self.address("getCoverArt", &rest), &[])
    }
}

struct Jellyfin {
    server: Server,
    token: String,
    user: String,
    device: String,
}

impl Jellyfin {
    fn header(device: &str, token: &str) -> String {
        let version = env!("CARGO_PKG_VERSION");
        let who = format!("Client=\"sixhz\", Device=\"sixhz\", DeviceId=\"{device}\"");
        let mut all = format!("MediaBrowser {who}, Version=\"{version}\"");
        if !token.is_empty() {
            all.push_str(&format!(", Token=\"{token}\""));
        }
        all
    }

    /// The key that the server gives for the password, kept instead of it.
    fn sign_in(server: &Server, password: &str) -> Result<String> {
        // Each device has its own: the server ends the session of another with the same.
        let device = format!("{:016x}", chance());
        let body = json!({ "Username": server.user, "Pw": password }).to_string();
        let address = format!("{}/Users/AuthenticateByName", server.address);
        let header = Jellyfin::header(&device, "");
        let headers = [
            ("Authorization", &*header),
            ("Content-Type", "application/json"),
        ];
        let (status, body) = ask("POST", &address, &headers, Some(body.as_bytes()))?;
        if status != 200 {
            return Err(refused(status));
        }
        let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
        let (token, user) = (text(&answer["AccessToken"]), text(&answer["User"]["Id"]));
        if token.is_empty() || user.is_empty() {
            bail!(OTHER);
        }
        Ok(format!("{token} {user} {device}"))
    }

    fn new(server: Server, secret: &str) -> Result<Jellyfin> {
        let mut parts = secret.split(' ').map(String::from);
        let mut next = || parts.next().ok_or_else(|| anyhow!(AGAIN));
        Ok(Jellyfin {
            server,
            token: next()?,
            user: next()?,
            device: next()?,
        })
    }

    fn headers(&self) -> Headers {
        let header = Jellyfin::header(&self.device, &self.token);
        vec![("Authorization".into(), header)]
    }

    fn entry(&self, item: &Value) -> Option<Entry> {
        let id = text(&item["Id"]);
        if id.is_empty() {
            return None;
        }
        let media = &item["MediaSources"][0];
        let sound = each(&media["MediaStreams"]).find(|s| s["Type"] == "Audio");
        let sound = sound.unwrap_or(&Value::Null);
        let names: Vec<String> = each(&item["Artists"]).map(text).collect();
        let artist = or(names.join(", "), &text(&item["AlbumArtist"]));
        let artist = or(artist, "Artista desconhecido");
        let container = text(&media["Container"]).to_lowercase();
        let first = container.split(',').next().unwrap_or_default();
        let codec = sound["Codec"].as_str().unwrap_or_default();
        let ext = match (first, codec) {
            ("mov" | "m4a" | "mp4", _) => "m4a",
            ("ogg", "opus") => "opus",
            (other, _) => other,
        };
        let mut track = Track {
            id: self.server.track(&id),
            title: or(text(&item["Name"]), "Sem título"),
            album: text(&item["Album"]),
            album_artist: or(text(&item["AlbumArtist"]), &artist),
            artist,
            genre: text(&item["Genres"][0]),
            year: item["ProductionYear"].as_u64().map(|y| y as u32),
            disc: number(&item["ParentIndexNumber"]).max(1) as u32,
            number: number(&item["IndexNumber"]) as u32,
            seconds: item["RunTimeTicks"].as_f64().unwrap_or(0.0) / 1e7,
            size: number(&media["Size"]),
            added: moment(&text(&item["DateCreated"])),
            folder: self.server.label(),
            ..Default::default()
        };
        // AAC may come with a depth, which it has not.
        let lossy = matches!(codec, "aac" | "mp3");
        let bits = if lossy { 0 } else { number(&sound["BitDepth"]) };
        let kbps = number(&sound["BitRate"]).max(number(&media["Bitrate"])) / 1000;
        quality(&mut track, ext, number(&sound["SampleRate"]), bits, kbps);
        let own = item["ImageTags"]["Primary"].is_string();
        let cover = match item["AlbumPrimaryImageTag"].is_string() {
            _ if own => id,
            true => text(&item["AlbumId"]),
            false => String::new(),
        };
        Some(Entry {
            track,
            cover,
            ext: ext.into(),
        })
    }
}

impl Reach for Jellyfin {
    fn list(&self, _: &[Entry], said: &dyn Fn(usize)) -> Result<Vec<Entry>> {
        let mut found = Found::default();
        let (base, user, headers) = (&self.server.address, &self.user, self.headers());
        let what = "IncludeItemTypes=Audio&Recursive=true&SortBy=SortName\
                    &Fields=MediaSources,Genres,DateCreated";
        for page in 0.. {
            let start = page * PAGE;
            let address =
                format!("{base}/Users/{user}/Items?{what}&StartIndex={start}&Limit={PAGE}");
            let (status, body) = ask("GET", &address, &as_refs(&headers), None)?;
            if status != 200 {
                return Err(refused(status));
            }
            let answer: Value = serde_json::from_slice(&body)?;
            if !found.take(each(&answer["Items"]).filter_map(|i| self.entry(i))) {
                break;
            }
            said(found.0.len());
        }
        Ok(found.0)
    }

    fn open(&self, file: &str, size: u64, ext: &str) -> Result<Box<dyn MediaSource>> {
        let base = format!("{}/Audio/{}", self.server.address, web::escape(file));
        let headers = self.headers();
        if !plays(ext) || size == 0 {
            let want = format!(
                "audioCodec=mp3&audioBitRate=320000&deviceId={}",
                self.device
            );
            return whole(&format!("{base}/stream.mp3?{want}"), &as_refs(&headers));
        }
        let address = format!("{base}/stream?static=true");
        Ok(Box::new(web_file(address, headers, size, PLAY)))
    }

    fn cover(&self, _: &str, _: u64, cover: &str) -> Option<Vec<u8>> {
        if cover.is_empty() {
            return None;
        }
        let base = &self.server.address;
        let address = format!("{base}/Items/{cover}/Images/Primary?maxWidth=1200");
        picture(&address, &as_refs(&self.headers()))
    }
}

struct Dav {
    server: Server,
    headers: Headers,
}

impl Dav {
    fn new(server: Server, password: &str) -> Dav {
        let mut headers = Vec::new();
        if !server.user.is_empty() {
            let both = base64(format!("{}:{password}", server.user).as_bytes());
            headers.push(("Authorization".into(), format!("Basic {both}")));
        }
        Dav { server, headers }
    }

    fn address(&self, path: &str) -> String {
        let parts: Vec<String> = path.split('/').map(web::escape).collect();
        format!("{}/{}", self.server.address, parts.join("/"))
    }
}

pub fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let at = |i: usize| u32::from(*part.get(i).unwrap_or(&0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            match i <= part.len() {
                true => out.push(LETTERS[(bits >> (18 - 6 * i)) as usize & 63].into()),
                false => out.push('='),
            }
        }
    }
    out
}

/// Turns `%C3%A1` back into letters.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        let hex = text.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The path in an address, in plain letters and without the last `/`.
fn path_of(address: &str) -> String {
    let path = match address.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |i| &rest[i..]),
        None => address,
    };
    unescape(path.trim_end_matches('/'))
}

/// The items in the answer to a PROPFIND, each with its whole path.
fn read_dav(xml: &str) -> Vec<(String, Item)> {
    let plain = |t: &str| {
        let t = t.replace("&lt;", "<").replace("&gt;", ">");
        let t = t.replace("&quot;", "\"").replace("&apos;", "'");
        t.replace("&#39;", "'").replace("&amp;", "&")
    };
    let mut all = Vec::new();
    let mut now: Option<(String, Item)> = None;
    for piece in xml.split('<').skip(1) {
        let Some((tag, text)) = piece.split_once('>') else {
            continue;
        };
        let (closes, text) = (tag.starts_with('/'), text.trim());
        let name = tag.trim_matches('/').split_whitespace().next();
        let name = name.unwrap_or_default().rsplit(':').next();
        let name = name.unwrap_or_default().to_lowercase();
        match (&*name, &mut now) {
            ("response", _) if !closes => now = Some(Default::default()),
            ("response", _) => all.extend(now.take().filter(|n| !n.0.is_empty())),
            ("href", Some(now)) if !closes && now.0.is_empty() => {
                now.0 = path_of(&plain(text));
                now.1.name = now.0.rsplit('/').next().unwrap_or_default().into();
            }
            ("collection", Some(now)) => now.1.folder = true,
            ("getcontentlength", Some(now)) if !closes => now.1.size = text.parse().unwrap_or(0),
            ("getlastmodified", Some(now)) if !closes => now.1.modified = moment(&plain(text)),
            _ => {}
        }
    }
    all
}

impl Tree for Dav {
    fn list(&self, folder: &str) -> Result<Vec<Item>> {
        let mut address = self.address(folder);
        if !address.ends_with('/') {
            address.push('/');
        }
        let mut headers = as_refs(&self.headers);
        headers.extend([("Depth", "1"), ("Content-Type", "application/xml")]);
        let body = b"<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\"><d:prop><d:resourcetype/>\
            <d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>";
        let (status, body) = ask("PROPFIND", &address, &headers, Some(body))?;
        match status {
            207 => {}
            405 | 501 => bail!(OTHER),
            s => return Err(refused(s)),
        }
        let own = path_of(&address);
        let all = read_dav(&String::from_utf8_lossy(&body)).into_iter();
        Ok(all.filter(|i| i.0 != own).map(|i| i.1).collect())
    }

    fn open(&self, path: &str, size: u64, block: usize) -> Result<BlockFile> {
        let headers = self.headers.clone();
        Ok(web_file(self.address(path), headers, size, block))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_dates_of_servers_are_read() {
        for (plain, coded) in [
            ("", ""),
            ("a", "YQ=="),
            ("ab", "YWI="),
            ("ana:çá", "YW5hOsOnw6E="),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded);
        }
        assert_eq!(unescape("/M%C3%BAsicas/100%/a%20b"), "/Músicas/100%/a b");
        assert_eq!(path_of("https://n.com/dav/M%C3%BAsicas/"), "/dav/Músicas");
        assert_eq!(moment("2024-03-01T10:00:00Z"), 1_709_287_200);
        assert_eq!(moment("2024-03-01T10:00:00.123"), 1_709_287_200);
        assert_eq!(moment("Fri, 01 Mar 2024 10:00:00 GMT"), 1_709_287_200);
        assert_eq!(moment(""), 0);
    }

    #[test]
    fn the_answers_of_different_webdav_servers_are_read() {
        let nextcloud = r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:"><d:response>
            <d:href>/dav/M%C3%BAsicas/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/>
            </d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
            <d:response><d:href>/dav/M%C3%BAsicas/R&amp;B%20%231.flac</d:href><d:propstat><d:prop>
            <d:resourcetype/><d:getcontentlength>1234</d:getcontentlength>
            <d:getlastmodified>Fri, 01 Mar 2024 10:00:00 GMT</d:getlastmodified></d:prop>
            </d:propstat></d:response></d:multistatus>"#;
        let all = read_dav(nextcloud);
        assert_eq!(all[0].0, "/dav/Músicas");
        assert!(all[0].1.folder);
        let song = Item {
            name: "R&B #1.flac".into(),
            folder: false,
            size: 1234,
            modified: 1_709_287_200,
        };
        assert_eq!(all[1].1, song);
        let apache = "<D:multistatus xmlns:D=\"DAV:\"><D:response xmlns:lp1=\"DAV:\"><D:href>\
            http://h:80/m/Disco/</D:href><D:propstat><D:prop><lp1:resourcetype><D:collection/>\
            </lp1:resourcetype></D:prop></D:propstat></D:response></D:multistatus>";
        let all = read_dav(apache);
        assert_eq!((all[0].0.as_str(), all[0].1.folder), ("/m/Disco", true));
    }
}
