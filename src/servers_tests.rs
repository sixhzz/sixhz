//! Servers made up here, on this computer only, with the answers of the real ones.

use super::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Instant;

const PASSWORD: &str = "segredo Ã§&=";

struct Asked {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: String,
}

type Answer = (u16, Vec<u8>);

fn plain(text: &str) -> String {
    // Only what the addresses of these tests have.
    let text = text.replace("%20", " ").replace("%C3%A7", "Ã§");
    text.replace("%26", "&").replace("%3D", "=")
}

/// Answers on a port of its own until the tests end; the address comes back.
fn serve(answer: impl Fn(&Asked) -> Answer + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answer = answer.clone();
            std::thread::spawn(move || while talk(&stream, &*answer).is_some() {});
        }
    });
    address
}

fn talk(stream: &TcpStream, answer: &dyn Fn(&Asked) -> Answer) -> Option<()> {
    let mut read = BufReader::new(stream);
    let mut line = || {
        let mut line = String::new();
        read.read_line(&mut line).ok().filter(|n| *n > 0)?;
        Some(line.trim().to_string())
    };
    let first = line()?;
    let mut headers = HashMap::new();
    while let Some((name, value)) = line()?.split_once(": ") {
        headers.insert(name.to_lowercase(), value.to_string());
    }
    let length = headers
        .get("content-length")
        .map_or(0, |n| n.parse().unwrap());
    let mut body = vec![0; length];
    read.read_exact(&mut body).ok()?;
    let mut parts = first.split(' ');
    let (method, target) = (parts.next()?.to_string(), parts.next()?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let pairs = query.split('&').filter_map(|p| p.split_once('='));
    let asked = Asked {
        method,
        path: plain(path),
        query: pairs.map(|(a, b)| (a.into(), plain(b))).collect(),
        headers,
        body: String::from_utf8(body).ok()?,
    };
    let (mut status, mut bytes) = answer(&asked);
    if let Some(range) = asked.headers.get("range").filter(|_| status == 200) {
        let (from, to) = range.strip_prefix("bytes=")?.split_once('-')?;
        let to = to.parse::<usize>().ok()?.min(bytes.len() - 1);
        bytes = bytes[from.parse().ok()?..=to].to_vec();
        status = 206;
    }
    let head = format!(
        "HTTP/1.1 {status} .\r\nContent-Length: {}\r\n\r\n",
        bytes.len()
    );
    (&*stream).write_all(head.as_bytes()).ok()?;
    (&*stream).write_all(&bytes).ok()
}

fn wav(title: &str) -> Vec<u8> {
    let mut info = b"INFO".to_vec();
    for (name, text) in [("INAM", title), ("IART", "Ana"), ("IPRD", "Mar")] {
        let mut text = text.as_bytes().to_vec();
        text.resize(text.len() / 2 * 2 + 2, 0);
        info.extend_from_slice(name.as_bytes());
        info.extend_from_slice(&(text.len() as u32).to_le_bytes());
        info.append(&mut text);
    }
    let sound: Vec<u8> = (0..700_000).map(|i| (i / 3 % 251) as u8).collect();
    let mut out = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
    out.extend_from_slice(&96_000u32.to_le_bytes());
    out.extend_from_slice(&384_000u32.to_le_bytes());
    out.extend_from_slice(b"\x04\0\x10\0");
    for (name, part) in [(b"LIST", &info), (b"data", &sound)] {
        out.extend_from_slice(name);
        out.extend_from_slice(&(part.len() as u32).to_le_bytes());
        out.extend_from_slice(part);
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    out
}

fn image() -> Vec<u8> {
    let mut png = Vec::new();
    let pixel = image::RgbImage::new(1, 1);
    let mut to = std::io::Cursor::new(&mut png);
    pixel.write_to(&mut to, image::ImageFormat::Png).unwrap();
    png
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sixhz-servers-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait(servers: &Servers) -> Option<String> {
    let start = Instant::now();
    loop {
        let reading = |s: &(Server, Status)| matches!(s.1, Status::Reading(_));
        match servers.adding() {
            Some(Err(e)) => return Some(e),
            None if !servers.list().iter().any(reading) => return None,
            _ => assert!(start.elapsed() < Duration::from_secs(60), "it never ends"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn all_of(servers: &Servers, id: &TrackId) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut media = MusicSource::open(servers, id).unwrap();
    media.stream.read_to_end(&mut bytes).unwrap();
    bytes
}

fn subsonic(asked: &Asked) -> Answer {
    let q = |name: &str| asked.query.get(name).cloned().unwrap_or_default();
    let fails = |code: u32| {
        let error = json!({ "code": code, "message": "no" });
        let all = json!({ "subsonic-response": { "status": "failed", "error": error } });
        (200, all.to_string().into_bytes())
    };
    let token = format!("{:x}", md5::compute(format!("{PASSWORD}{}", q("s"))));
    if q("u") != "ana" || q("t") != token {
        return fails(40);
    }
    let offset: usize = q("songOffset").parse().unwrap_or(0);
    let mut answer = match asked.path.as_str() {
        "/rest/getAlbumList2.view" if q("offset") == "0" => json!({
            "albumList2": { "album": [{ "id": "al1", "artist": "VÃ¡rios", "name": "Mar" }] }
        }),
        "/rest/getAlbumList2.view" => json!({ "albumList2": {} }),
        "/rest/search3.view" => {
            let all: Vec<Value> = (offset..703.min(offset + 500))
                .map(|i| {
                    json!({
                        "id": format!("s{i}"), "title": format!("Faixa {i}"), "album": "Mar",
                        "albumId": "al1", "artist": "Ana", "track": i, "duration": 3,
                        "size": wav("um").len(), "suffix": if i == 1 { "opus" } else { "wav" },
                        "coverArt": "capa", "created": "2024-03-01T10:00:00Z",
                        "samplingRate": 96000, "bitDepth": 24, "bitRate": 4608
                    })
                })
                .collect();
            json!({ "searchResult3": { "song": all } })
        }
        "/rest/stream.view" if q("format") == "raw" => return (200, wav("um")),
        "/rest/stream.view" => return (200, b"mp3 made on the way".to_vec()),
        "/rest/getCoverArt.view" if q("id") == "capa" => return (200, image()),
        _ => return fails(70),
    };
    answer["status"] = "ok".into();
    (
        200,
        json!({ "subsonic-response": answer })
            .to_string()
            .into_bytes(),
    )
}

#[test]
fn a_subsonic_server_gives_its_tracks_sound_and_covers() {
    let dir = folder("subsonic");
    let address = serve(subsonic);
    let servers = Servers::open(&dir, || {});
    servers.add(Kind::Subsonic, &address, "ana", "errada".into());
    assert!(wait(&servers).unwrap().contains("recusou"));
    assert!(servers.list().is_empty(), "nothing stays of a failed one");
    servers.add(
        Kind::Subsonic,
        &format!("{address}/"),
        "ana",
        PASSWORD.into(),
    );
    assert_eq!(wait(&servers), None);
    let tracks = servers.tracks();
    assert_eq!(tracks.len(), 703, "two pages");
    let t = &tracks[0];
    assert_eq!(
        (&*t.title, &*t.artist, &*t.album_artist),
        ("Faixa 0", "Ana", "VÃ¡rios")
    );
    assert_eq!((t.rate, t.bits, &*t.codec), (96_000, Some(24), "WAV"));
    assert_eq!(t.added, 1_709_287_200);
    assert!(
        t.id.path().is_none() && t.id.file().is_none(),
        "never taken for a file"
    );
    assert!(all_of(&servers, &t.id) == wav("um"));
    assert_eq!(all_of(&servers, &tracks[1].id), b"mp3 made on the way");
    assert_eq!(servers.cover(&t.id), Some(image()));

    // The next start of the app has everything, without the password in the file.
    let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
    assert!(!text.contains("segredo"));
    let again = Servers::open(&dir, || {});
    assert_eq!(again.tracks().len(), 703);
    assert!(all_of(&again, &t.id) == wav("um"));
    let id = again.list()[0].0.id.clone();
    again.remove(&id);
    assert!(again.tracks().is_empty() && again.list().is_empty());
    assert_eq!(vault::load(&format!("server-{id}")), None);
    assert!(MusicSource::open(&again, &t.id).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

fn jellyfin(asked: &Asked) -> Answer {
    let told = asked.headers.get("authorization").cloned();
    let told = told.unwrap_or_default();
    if asked.path == "/Users/AuthenticateByName" {
        let sent: Value = serde_json::from_str(&asked.body).unwrap();
        assert!(told.starts_with("MediaBrowser ") && told.contains("DeviceId="));
        if sent != json!({ "Username": "ana", "Pw": PASSWORD }) {
            return (401, Vec::new());
        }
        let answer = json!({ "AccessToken": "chave", "User": { "Id": "u1" } });
        return (200, answer.to_string().into_bytes());
    }
    if !told.contains("Token=\"chave\"") {
        return (401, Vec::new());
    }
    let song = json!({
        "Id": "j1", "Name": "Onda", "Album": "Mar", "AlbumId": "a1", "AlbumArtist": "Ana",
        "Artists": ["Ana", "Rui"], "IndexNumber": 2, "ProductionYear": 2020,
        "RunTimeTicks": 35_000_000, "AlbumPrimaryImageTag": "x", "Genres": ["MPB"],
        "MediaSources": [{ "Container": "flac", "Size": 5000, "Bitrate": 900_000, "MediaStreams": [
            { "Type": "EmbeddedImage" },
            { "Type": "Audio", "Codec": "flac", "SampleRate": 44100, "BitDepth": 16 }
        ]}]
    });
    match asked.path.as_str() {
        "/Users/u1/Items" => {
            let first = asked.query["StartIndex"] == "0";
            let items = if first { vec![song] } else { Vec::new() };
            (200, json!({ "Items": items }).to_string().into_bytes())
        }
        "/Audio/j1/stream" => (200, vec![7; 5000]),
        "/Items/a1/Images/Primary" => (200, image()),
        _ => (404, Vec::new()),
    }
}

#[test]
fn a_jellyfin_server_gives_a_key_that_is_kept_instead_of_the_password() {
    let dir = folder("jellyfin");
    let servers = Servers::open(&dir, || {});
    let address = serve(jellyfin);
    servers.add(Kind::Jellyfin, &address, "ana", "errada".into());
    assert!(wait(&servers).unwrap().contains("recusou"));
    servers.add(Kind::Jellyfin, &address, "ana", PASSWORD.into());
    assert_eq!(wait(&servers), None);
    let id = servers.list()[0].0.id.clone();
    let kept = vault::load(&format!("server-{id}")).unwrap();
    assert!(kept.starts_with("chave u1 ") && !kept.contains("segredo"));
    let t = &servers.tracks()[0];
    assert_eq!(
        (&*t.title, &*t.artist, &*t.album_artist),
        ("Onda", "Ana, Rui", "Ana")
    );
    assert_eq!((t.number, t.year, t.seconds), (2, Some(2020), 3.5));
    assert_eq!((t.rate, t.bits, &*t.codec), (44_100, Some(16), "FLAC"));
    assert_eq!(all_of(&servers, &t.id), vec![7; 5000]);
    assert_eq!(servers.cover(&t.id), Some(image()));
    servers.remove(&id);
    let _ = std::fs::remove_dir_all(dir);
}

fn dav(asked: &Asked) -> Answer {
    let right = format!(
        "Basic {}",
        reach::base64(format!("ana:{PASSWORD}").as_bytes())
    );
    if asked.headers.get("authorization") != Some(&right) {
        return (401, Vec::new());
    }
    let row = |path: &str, size: Option<usize>| {
        let kind = match size {
            Some(n) => format!(
                "<D:resourcetype/><D:getcontentlength>{n}</D:getcontentlength>\
                 <D:getlastmodified>Fri, 01 Mar 2024 10:00:00 GMT</D:getlastmodified>"
            ),
            None => "<D:resourcetype><D:collection/></D:resourcetype>".into(),
        };
        format!(
            "<D:response><D:href>{path}</D:href><D:propstat><D:prop>{kind}</D:prop></D:propstat>\
             </D:response>"
        )
    };
    let all = |rows: &[String]| {
        let rows = rows.concat();
        let xml = format!("<D:multistatus xmlns:D=\"DAV:\">{rows}</D:multistatus>");
        (207, xml.into_bytes())
    };
    match (&*asked.method, &*asked.path) {
        ("PROPFIND", "/dav/") => all(&[row("/dav/", None), row("/dav/O%20Mar/", None)]),
        ("PROPFIND", "/dav/O Mar/") => all(&[
            row("/dav/O%20Mar/", None),
            row("/dav/O%20Mar/1.wav", Some(wav("um").len())),
            row("/dav/O%20Mar/quebrada.flac", Some(10)),
            row("/dav/O%20Mar/cover.png", Some(image().len())),
            row("/dav/O%20Mar/notas.txt", Some(10)),
        ]),
        ("GET", "/dav/O Mar/1.wav") => (200, wav("um")),
        ("GET", "/dav/O Mar/quebrada.flac") => (200, b"0123456789".to_vec()),
        ("GET", "/dav/O Mar/cover.png") => (200, image()),
        _ => (404, Vec::new()),
    }
}

#[test]
fn a_webdav_folder_becomes_a_library_by_its_tags() {
    let dir = folder("webdav");
    let reads = Arc::new(AtomicUsize::new(0));
    let seen = reads.clone();
    let address = serve(move |asked| {
        seen.fetch_add((asked.method == "GET") as usize, SeqCst);
        dav(asked)
    });
    let servers = Servers::open(&dir, || {});
    let address = format!("{address}/dav/");
    servers.add(Kind::WebDav, &address, "ana", "errada".into());
    assert!(wait(&servers).unwrap().contains("recusou"));
    servers.add(Kind::WebDav, &address, "ana", PASSWORD.into());
    assert_eq!(wait(&servers), None);
    let tracks = servers.tracks();
    assert_eq!(tracks.len(), 2);
    let t = &tracks[0];
    assert_eq!((&*t.title, &*t.artist, &*t.album), ("um", "Ana", "Mar"));
    assert_eq!((t.rate, t.bits, &*t.codec), (96_000, Some(16), "WAV"));
    assert_eq!(
        tracks[1].title, "quebrada",
        "by its name when the tags are not read"
    );
    assert!(all_of(&servers, &t.id) == wav("um"));
    assert_eq!(
        servers.cover(&t.id),
        Some(image()),
        "the image of the folder"
    );

    // What did not change is not read again; what failed is.
    let before = reads.load(SeqCst);
    let id = servers.list()[0].0.id.clone();
    servers.refresh(&id);
    assert_eq!(wait(&servers), None);
    assert_eq!(servers.tracks().len(), 2);
    assert!(reads.load(SeqCst) - before <= 4, "only the broken one");
    servers.remove(&id);
    let _ = std::fs::remove_dir_all(dir);
}

/// One message of SMB, with its length before it.
fn frame(from: &mut TcpStream) -> Option<Vec<u8>> {
    let mut length = [0; 4];
    from.read_exact(&mut length).ok()?;
    let mut message = vec![0; u32::from_be_bytes(length) as usize];
    from.read_exact(&mut message).ok()?;
    Some(message)
}

/// The server of the tests wraps its part of the sign-in as if the client had; Windows and Samba
/// answer a plain one plainly. This goes between and takes the wrapping off.
fn plainly(server: std::net::SocketAddr) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let there = TcpStream::connect(server).unwrap();
            let ways = [(&client, &there, false), (&there, &client, true)];
            for (from, to, answers) in ways {
                let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
                std::thread::spawn(move || {
                    while let Some(mut message) = frame(&mut from) {
                        if answers && message[12..14] == [1, 0] {
                            let start = message.windows(8).position(|w| w == b"NTLMSSP\0");
                            let token = start.map_or(Vec::new(), |at| message[at..].to_vec());
                            message.truncate(72);
                            message[70..72].copy_from_slice(&(token.len() as u16).to_le_bytes());
                            message.extend_from_slice(&token);
                        }
                        let length = (message.len() as u32).to_be_bytes();
                        if to.write_all(&[&length[..], &message].concat()).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    address
}

#[test]
fn a_network_folder_is_read_without_windows() {
    let dir = folder("smb");
    let run = tokio::runtime::Runtime::new().unwrap();
    let sound = wav("rede");
    let there = run.block_on(async {
        let file = gfeh_smb_emulator::Entry::file("1.wav", sound.clone());
        let server = gfeh_smb_emulator::Smb::builder().share("musica");
        server.entry("musica", file).start().await.unwrap()
    });
    let servers = Servers::open(&dir, || {});
    let port = plainly(there.addr());
    let address = format!(r"\\{port}\musica");
    servers.add(Kind::Smb, &address, "", String::new());
    assert_eq!(wait(&servers), None);
    let t = servers.tracks()[0].clone();
    assert_eq!((&*t.title, &*t.artist, t.rate), ("rede", "Ana", 96_000));
    assert!(all_of(&servers, &t.id) == sound);
    servers.remove(&servers.list()[0].0.id.clone());
    servers.add(Kind::Smb, &format!("{port}/outra"), "", String::new());
    assert!(wait(&servers).is_some(), "there is no such folder");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn addresses_are_understood_as_people_write_them() {
    let of = |kind, text: &str| Server::new(kind, text, "ana").map(|s| s.address).ok();
    let http = |text: &str| of(Kind::Subsonic, text);
    assert_eq!(
        http(" 10.0.0.2:4533/ ").as_deref(),
        Some("http://10.0.0.2:4533")
    );
    assert_eq!(
        http("https://m.com/nd/").as_deref(),
        Some("https://m.com/nd")
    );
    assert_eq!(http("ftp://m.com"), None);
    assert_eq!(http(""), None);
    assert_eq!(
        of(Kind::Smb, r"\\nas\Musicas\").as_deref(),
        Some("nas/Musicas")
    );
    assert_eq!(
        of(Kind::Smb, "smb://nas/m/rock").as_deref(),
        Some("nas/m/rock")
    );
    assert_eq!(of(Kind::Smb, "nas"), None);
    let exposed = |text: &str| Server::new(Kind::Subsonic, text, "").unwrap().is_exposed();
    assert!(exposed("http://m.com") && exposed("172.40.0.1"));
    assert!(!exposed("https://m.com") && !exposed("172.16.0.1") && !exposed("nas:4533"));
}
