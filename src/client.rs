//! The phone's side of [`crate::link`]: finds the PCs on the network, pairs with the code, reads
//! the library and opens its files over HTTP, in byte ranges, so that the decoder reads them as if
//! from a disk. Plain HTTP on the local network, with the same key checks as the browser page.
//!
//! The Android app is built with this file; the Windows tests build it too, against the real
//! server of [`crate::remote`].

use crate::library::Track;
use crate::link::{self, Here, Listing};
use crate::source::{Media, MusicSource, TrackId};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use symphonia::core::io::MediaSource;

/// Ids of the PC's tracks start with this, then the token.
pub const PREFIX: &str = "pc:";
const CONNECT: Duration = Duration::from_secs(4);
const READ: Duration = Duration::from_secs(15);
const MAX_HEAD: usize = 16 * 1024;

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
    let mut answer = ask(address, "POST", "/", None, extra, body.as_bytes())?;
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
        ask(self.socket()?, "GET", path, Some(&self.key), extra, &[])
    }

    /// The whole library, each track named by its token.
    pub fn library(&self) -> Result<Listing> {
        let mut answer = self.get(link::LIBRARY, "")?;
        answer.expect(200)?;
        let body = answer.body()?;
        Ok(serde_json::from_slice(&body)?)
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

/// The tracks of the paired PC, for the player and the covers. The PC can change while they play.
#[derive(Clone, Default)]
pub struct PcFiles(pub Arc<RwLock<Option<Pc>>>);

impl PcFiles {
    fn pc(&self) -> Option<Pc> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl MusicSource for PcFiles {
    fn owns(&self, id: &TrackId) -> bool {
        id.as_str().starts_with(PREFIX)
    }

    fn open(&self, id: &TrackId) -> Result<Media> {
        let pc = self
            .pc()
            .ok_or_else(|| anyhow!("o celular não está ligado a um PC"))?;
        let token = token(id).ok_or_else(|| anyhow!("faixa inválida"))?;
        Ok(Media {
            stream: Box::new(pc.file(token)?),
            extension: None,
        })
    }

    fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        self.pc()?.cover(token(id)?)
    }
}

/// A file on the PC. Reads go on along one response; a seek starts another at the new place.
pub struct RemoteFile {
    pc: Pc,
    token: String,
    position: u64,
    length: u64,
    body: Option<Answer>,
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
            404 => bail!("o arquivo não está mais no PC"),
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

/// One request on its own connection.
fn ask(
    address: SocketAddr,
    method: &str,
    path: &str,
    key: Option<&str>,
    extra: &str,
    body: &[u8],
) -> Result<Answer> {
    let unreachable = |_| anyhow!("o PC não respondeu. Ele precisa estar ligado e na mesma rede");
    let stream = TcpStream::connect_timeout(&address, CONNECT).map_err(unreachable)?;
    stream.set_read_timeout(Some(READ))?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
