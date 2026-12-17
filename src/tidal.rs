//! The Tidal account: signing in on their own page, with an application that the listener registered
//! in their name, and listing the favourites.
//!
//! There is no music here. The terms for developers let whole tracks play only in the player of
//! Tidal, so a tap opens the album or the track in their app. The requests follow the public
//! reference, <https://developer.tidal.com>.

use crate::library::Track;
use crate::reach::base64;
use crate::source::TrackId;
use crate::streaming::{Album, ApiError, Shelf, Song, Who, ask, cover_id, is_of, lock, set_cover};
use crate::{lan, vault, web};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const TRACK: &str = "tidal:";
/// Where the listener registers an application.
pub const DASHBOARD: &str = "https://developer.tidal.com/dashboard";
pub const TERMS: &str =
    "https://developer.tidal.com/documentation/guidelines/guidelines-developer-terms";
const PORT: u16 = 8765;
/// The address that the page of Tidal goes back to, on this very device. It is registered too.
pub const RETURN: &str = "http://localhost:8765/";
const SCOPES: &str = "user.read collection.read";
const SECRET: &str = "tidal";
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Session {
    app: String,
    access: String,
    refresh: String,
    /// In Unix seconds.
    ends: u64,
    name: String,
}

/// Where the service is, which the tests change.
#[derive(Clone)]
struct Place {
    login: String,
    token: String,
    api: String,
}

struct State {
    place: Option<Place>,
    session: Option<Session>,
    read: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    place: None,
    session: None,
    read: false,
});
/// Changes when the listener gives up, so that the one waiting ends.
static TURN: AtomicU64 = AtomicU64::new(0);

fn place() -> Place {
    let given = lock(&STATE).place.clone();
    given.unwrap_or_else(|| Place {
        login: "https://login.tidal.com/authorize".into(),
        token: "https://auth.tidal.com/v1/oauth2/token".into(),
        api: "https://openapi.tidal.com/v2".into(),
    })
}

fn session() -> Option<Session> {
    let mut state = lock(&STATE);
    if !state.read {
        state.read = true;
        state.session = vault::load(SECRET).and_then(|t| serde_json::from_str(&t).ok());
    }
    state.session.clone()
}

fn keep(session: &Session) {
    let mut state = lock(&STATE);
    (state.session, state.read) = (Some(session.clone()), true);
    let text = serde_json::to_string(session).unwrap_or_default();
    if let Err(e) = vault::save(SECRET, &text) {
        crate::log::write(&format!("the session of Tidal was not kept: {e}"));
    }
}

pub fn who() -> Option<Who> {
    session().map(|s| Who {
        name: s.name,
        plan: None,
        plays: false,
    })
}

pub fn sign_out() -> anyhow::Result<()> {
    lock(&STATE).session = None;
    vault::clear(SECRET)?;
    Ok(())
}

pub fn give_up() {
    TURN.fetch_add(1, SeqCst);
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

/// 43 letters or more that nobody can guess, as the standard asks of the key of a sign-in.
fn chance() -> Result<String, ApiError> {
    let mut all = String::new();
    for _ in 0..2 {
        let key = lan::random_key().ok_or(ApiError::Other("O sistema não deu uma chave".into()))?;
        all.extend(key.iter().map(|b| format!("{b:02x}")));
    }
    Ok(all)
}

/// What the page of the service is told of the key: its fingerprint.
fn fingerprint(key: &str) -> String {
    let code = base64(&Sha256::digest(key.as_bytes()));
    (code.trim_end_matches('='))
        .replace('+', "-")
        .replace('/', "_")
}

fn form(values: &[(&str, &str)]) -> String {
    let pairs: Vec<String> = (values.iter())
        .map(|(name, value)| format!("{name}={}", web::escape(value)))
        .collect();
    pairs.join("&")
}

/// The value of `name` in the first line of a request.
fn value(line: &str, name: &str) -> Option<String> {
    let query = line.split_whitespace().nth(1)?.split_once('?')?.1;
    let found = (query.split('&')).find_map(|p| p.strip_prefix(name)?.strip_prefix('='))?;
    // Codes have letters, numbers and a few signs.
    let mut bytes = found.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let pair = [bytes.next()?, bytes.next()?];
                u8::from_str_radix(std::str::from_utf8(&pair).ok()?, 16).ok()?
            }
            b => b,
        });
    }
    String::from_utf8(out).ok()
}

/// Answers the browser, and gives the code when it brings the one of this sign-in.
fn answer(mut stream: TcpStream, state: &str) -> Option<Result<String, ApiError>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut head = [0; 8192];
    let n = stream.read(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head[..n]);
    let line = head.lines().next().unwrap_or_default();
    let ours = value(line, "state").as_deref() == Some(state);
    let code = value(line, "code").filter(|_| ours);
    let refused = ours && value(line, "error").is_some();
    let text = match (&code, refused) {
        (Some(_), _) => "Pronto. Volte ao sixhz.",
        (None, true) => "O Tidal não liberou a conta. Volte ao sixhz.",
        (None, false) => "Esta página é do sixhz.",
    };
    let page = format!(
        "<!doctype html><html lang=\"pt-BR\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\"><title>sixhz</title>\
         <body style=\"font:20px system-ui;text-align:center;padding:20vh 24px\">{text}"
    );
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{page}",
        page.len()
    );
    match code {
        Some(code) => Some(Ok(code)),
        None => refused.then_some(Err(ApiError::Refused(
            "O Tidal não liberou a conta. Tente entrar de novo e permita o acesso.",
        ))),
    }
}

/// Waits for the browser to come back from the page of the service.
fn wait(listeners: &[TcpListener], state: &str, turn: u64) -> Result<String, ApiError> {
    let start = Instant::now();
    while TURN.load(SeqCst) == turn && start.elapsed() < PATIENCE {
        for listener in listeners {
            if let Ok((stream, _)) = listener.accept()
                && let Some(code) = answer(stream, state)
            {
                return code;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(ApiError::Other("O login não foi terminado.".into()))
}

fn read_token(answer: &Value, app: &str, old: Option<&Session>) -> Result<Session, ApiError> {
    let text = |name: &str| answer[name].as_str().filter(|t| !t.is_empty());
    Ok(Session {
        app: app.into(),
        access: text("access_token").ok_or(ApiError::Unreadable)?.into(),
        refresh: (text("refresh_token").map(String::from))
            .or(old.map(|s| s.refresh.clone()))
            .unwrap_or_default(),
        ends: now() + answer["expires_in"].as_u64().unwrap_or(3600),
        name: old.map_or(String::new(), |s| s.name.clone()),
    })
}

fn token(values: &[(&str, &str)]) -> Result<(u16, Value), ApiError> {
    let kind = [("Content-Type", "application/x-www-form-urlencoded")];
    ask("POST", &place().token, &kind, Some(form(values).as_bytes()))
}

/// `open` shows the page of Tidal in the browser of the listener: the password is typed there, and
/// never passes through here.
pub fn sign_in(app: &str, open: impl Fn(&str)) -> Result<(), ApiError> {
    let turn = TURN.fetch_add(1, SeqCst) + 1;
    let mut listeners = Vec::new();
    listeners.extend(TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)));
    listeners.extend(TcpListener::bind((Ipv6Addr::LOCALHOST, PORT)));
    if listeners.is_empty() || listeners.iter().any(|l| l.set_nonblocking(true).is_err()) {
        return Err(ApiError::Other(format!(
            "Outro programa está usando a porta {PORT}, que o login precisa. Feche-o e tente de novo."
        )));
    }
    let (key, state) = (chance()?, chance()?);
    let query = form(&[
        ("response_type", "code"),
        ("client_id", app),
        ("redirect_uri", RETURN),
        ("scope", SCOPES),
        ("code_challenge_method", "S256"),
        ("code_challenge", &fingerprint(&key)),
        ("state", &state),
    ]);
    open(&format!("{}?{query}", place().login));
    let code = wait(&listeners, &state, turn)?;
    let (status, answer) = token(&[
        ("grant_type", "authorization_code"),
        ("client_id", app),
        ("code", &code),
        ("redirect_uri", RETURN),
        ("code_verifier", &key),
    ])?;
    let mut session = match status {
        200 => read_token(&answer, app, None)?,
        400 | 401 => {
            return Err(ApiError::Refused(
                "O Tidal recusou o login. Confira o Client ID e o endereço de retorno no painel \
                 deles.",
            ));
        }
        code => return Err(ApiError::Unexpected(code)),
    };
    let me = get(&session.access, "/users/me")?;
    let about = &me["data"]["attributes"];
    let name = ["firstName", "username", "email"];
    let name = name
        .iter()
        .find_map(|n| about[*n].as_str().filter(|t| !t.is_empty()));
    session.name = name.unwrap_or("Conta Tidal").into();
    keep(&session);
    Ok(())
}

fn get(access: &str, path: &str) -> Result<Value, ApiError> {
    let pass = format!("Bearer {access}");
    let headers = [
        ("Authorization", &*pass),
        ("Accept", "application/vnd.api+json"),
    ];
    match ask("GET", &format!("{}{path}", place().api), &headers, None)? {
        (200, answer) => Ok(answer),
        (401, _) => Err(ApiError::Expired),
        (403, _) => Err(ApiError::Other(
            "O Tidal não deixa este Client ID ver suas favoritas. No painel deles, ligue \
             user.read e collection.read, saia da conta aqui e entre de novo."
                .into(),
        )),
        (code, _) => Err(ApiError::Unexpected(code)),
    }
}

/// The key of now, made anew when the old one is about to end.
fn access() -> Result<String, ApiError> {
    let session = session().ok_or(ApiError::Expired)?;
    if session.ends > now() + 60 {
        return Ok(session.access);
    }
    let (status, answer) = token(&[
        ("grant_type", "refresh_token"),
        ("client_id", &session.app),
        ("refresh_token", &session.refresh),
    ])?;
    match status {
        200 => {
            let new = read_token(&answer, &session.app, Some(&session))?;
            keep(&new);
            Ok(new.access)
        }
        400 | 401 => Err(ApiError::Expired),
        code => Err(ApiError::Unexpected(code)),
    }
}

/// Seconds of a length such as `PT1H2M3S`.
fn length(text: &str) -> f64 {
    let (mut all, mut number) = (0.0, String::new());
    for c in text.trim_start_matches("PT").chars() {
        let unit = match c {
            'H' => 3600.0,
            'M' => 60.0,
            'S' => 1.0,
            c => {
                number.push(c);
                continue;
            }
        };
        all += number.parse::<f64>().unwrap_or(0.0) * unit;
        number.clear();
    }
    all
}

/// The things an answer brings along with what was asked for, by kind and id.
struct Along<'a>(HashMap<(&'a str, &'a str), &'a Value>);

impl<'a> Along<'a> {
    fn of(answer: &'a Value) -> Along<'a> {
        let all = answer["included"].as_array().into_iter().flatten();
        let key = |v: &'a Value| Some(((v["type"].as_str()?, v["id"].as_str()?), v));
        Along(all.filter_map(key).collect())
    }

    /// What `from` points at with the relationship `name`.
    fn near(&self, from: &'a Value, name: &str) -> Vec<&'a Value> {
        let all = from["relationships"][name]["data"].as_array();
        let key = |v: &'a Value| Some((v["type"].as_str()?, v["id"].as_str()?));
        (all.into_iter().flatten().filter_map(key))
            .filter_map(|k| self.0.get(&k).copied())
            .collect()
    }

    fn artist(&self, from: &'a Value) -> String {
        let names = self.near(from, "artists");
        let names: Vec<&str> = (names.iter())
            .filter_map(|a| a["attributes"]["name"].as_str())
            .collect();
        names.join(", ")
    }

    /// The smallest picture that is large enough.
    fn cover(&self, album: &'a Value) -> TrackId {
        let art = self.near(album, "coverArt");
        let files = art
            .first()
            .and_then(|a| a["attributes"]["files"].as_array());
        let mut files: Vec<(u64, &str)> = (files.into_iter().flatten())
            .filter_map(|f| {
                Some((
                    f["meta"]["width"].as_u64().unwrap_or(0),
                    f["href"].as_str()?,
                ))
            })
            .filter(|f| is_of(f.1, "tidal.com"))
            .collect();
        files.sort_unstable();
        let fits = files.iter().find(|f| f.0 >= 600).or(files.last());
        cover_id(fits.map(|f| f.1))
    }
}

fn title(about: &Value) -> String {
    let title = about["title"].as_str().unwrap_or("Sem título");
    match about["version"].as_str().filter(|v| !v.is_empty()) {
        Some(version) => format!("{title} ({version})"),
        None => title.into(),
    }
}

fn quality(about: &Value) -> &'static str {
    let has = |tag: &str| {
        let mut tags = about["mediaTags"].as_array().into_iter().flatten();
        tags.any(|t| t.as_str() == Some(tag))
    };
    match () {
        () if has("HIRES_LOSSLESS") => "Hi-Res",
        () if has("LOSSLESS") => "Lossless",
        () => "",
    }
}

fn read_album(id: &str, album: &Value, along: &Along) -> Album {
    let about = &album["attributes"];
    Album {
        id: id.into(),
        title: title(about),
        artist: along.artist(album),
        badge: Some(quality(about))
            .filter(|q| *q == "Hi-Res")
            .map(String::from),
        cover: along.cover(album),
        url: Some(format!("https://tidal.com/browse/album/{id}")),
    }
}

fn read_song(id: &str, song: &Value, along: &Along) -> Song {
    let about = &song["attributes"];
    let albums = along.near(song, "albums");
    let album = albums.first().copied().unwrap_or(&Value::Null);
    let artist = along.artist(song);
    let track = Track {
        id: TrackId::new(format!("{TRACK}{id}")),
        title: title(about),
        album_artist: artist.clone(),
        artist,
        album: album["attributes"]["title"].as_str().unwrap_or("").into(),
        seconds: length(about["duration"].as_str().unwrap_or("")),
        ..Track::default()
    };
    set_cover(&track.id, &along.cover(album));
    let quality = quality(about);
    Song {
        track: Arc::new(track),
        quality: quality.into(),
        hi_res: quality == "Hi-Res",
        url: Some(format!("https://tidal.com/browse/track/{id}")),
    }
}

/// Every page of a list, in its order.
fn list<T>(
    access: &str,
    path: &str,
    kind: &str,
    read: impl Fn(&str, &Value, &Along) -> T,
) -> Result<Vec<T>, ApiError> {
    const MOST: usize = 5000;
    let (mut found, mut next) = (Vec::new(), path.to_string());
    loop {
        let answer = get(access, &next)?;
        let along = Along::of(&answer);
        let items = answer["data"].as_array().ok_or(ApiError::Unreadable)?;
        for id in items.iter().filter_map(|i| i["id"].as_str()) {
            if let Some(item) = along.0.get(&(kind, id)) {
                found.push(read(id, item, &along));
            }
        }
        let cursor = answer["links"]["meta"]["nextCursor"].as_str();
        match cursor.filter(|c| !c.is_empty() && !items.is_empty() && found.len() < MOST) {
            Some(cursor) => next = format!("{path}&page%5Bcursor%5D={}", web::escape(cursor)),
            None => return Ok(found),
        }
    }
}

pub fn favorites() -> Result<Shelf, ApiError> {
    let access = access()?;
    let path = |what: &str, with: &str| {
        format!("/userCollection{what}/me/relationships/items?include={with}")
    };
    let albums = path("Albums", "items,items.artists,items.coverArt");
    let songs = path(
        "Tracks",
        "items,items.artists,items.albums,items.albums.coverArt",
    );
    let artists = path("Artists", "items");
    Ok(Shelf {
        albums: list(&access, &albums, "albums", read_album)?,
        songs: list(&access, &songs, "tracks", read_song)?,
        artists: list(&access, &artists, "artists", |_, a, _| {
            a["attributes"]["name"].as_str().unwrap_or("").to_string()
        })?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver};

    /// Answers one request after another and returns them whole.
    fn server_for(answers: Vec<(&'static str, String)>) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut all = Vec::new();
                let mut buffer = [0u8; 8192];
                // The body of a form may come after its head.
                loop {
                    let n = stream.read(&mut buffer).unwrap();
                    all.extend_from_slice(&buffer[..n]);
                    let text = String::from_utf8_lossy(&all).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let size = (head.to_lowercase().split_once("content-length: "))
                        .and_then(|h| h.1.lines().next()?.parse().ok())
                        .unwrap_or(0);
                    if body.len() >= size {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&all).into_owned());
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (base, rx)
    }

    #[test]
    fn the_fingerprint_of_the_key_is_that_of_the_standard() {
        // The example of RFC 7636, appendix B.
        let key = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let print = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(fingerprint(key), print);
        assert_eq!(chance().unwrap().len(), 64);
        assert_ne!(chance().unwrap(), chance().unwrap());
        assert_eq!(length("PT1H2M3S"), 3723.0);
        assert_eq!(length("PT3M5.5S"), 185.5);
    }

    /// One test, because all of it shares the session.
    #[test]
    fn the_browser_brings_the_code_and_the_favourites_are_read() {
        let first = r#"{"data":[{"id":"1","type":"albums"},{"id":"gone","type":"albums"}],
            "links":{"meta":{"nextCursor":"a/b"}},"included":[
            {"id":"1","type":"albums","attributes":{"title":"Salas Vazias",
             "mediaTags":["LOSSLESS","HIRES_LOSSLESS"]},"relationships":{
             "artists":{"data":[{"id":"7","type":"artists"}]},
             "coverArt":{"data":[{"id":"p","type":"artworks"}]}}},
            {"id":"7","type":"artists","attributes":{"name":"Lia"}},
            {"id":"p","type":"artworks","attributes":{"files":[
             {"href":"https://resources.tidal.com/1280.jpg","meta":{"width":1280,"height":1280}},
             {"href":"https://evil.org/640.jpg","meta":{"width":640,"height":640}},
             {"href":"https://resources.tidal.com/80.jpg","meta":{"width":80,"height":80}}]}}]}"#;
        let second = r#"{"data":[{"id":"2","type":"albums"}],"links":{},"included":[
            {"id":"2","type":"albums","attributes":{"title":"Outro","version":"Ao vivo"}}]}"#;
        let songs = r#"{"data":[{"id":"9","type":"tracks"}],"included":[
            {"id":"9","type":"tracks","attributes":{"title":"Corredor","duration":"PT3M4S",
             "mediaTags":["LOSSLESS"]},"relationships":{
             "albums":{"data":[{"id":"1","type":"albums"}]},
             "artists":{"data":[{"id":"7","type":"artists"}]}}},
            {"id":"1","type":"albums","attributes":{"title":"Salas Vazias"}},
            {"id":"7","type":"artists","attributes":{"name":"Lia"}}]}"#;
        let artists = r#"{"data":[{"id":"7","type":"artists"}],"included":[
            {"id":"7","type":"artists","attributes":{"name":"Lia"}}]}"#;
        let (base, requests) = server_for(vec![
            (
                "200 OK",
                r#"{"access_token":"A1","refresh_token":"R1","expires_in":10}"#.into(),
            ),
            (
                "200 OK",
                r#"{"data":{"attributes":{"username":"teste"}}}"#.into(),
            ),
            // That one ended already.
            (
                "200 OK",
                r#"{"access_token":"A2","expires_in":86400}"#.into(),
            ),
            ("200 OK", first.into()),
            ("200 OK", second.into()),
            ("200 OK", songs.into()),
            ("200 OK", artists.into()),
        ]);
        let _ = sign_out();
        lock(&STATE).place = Some(Place {
            login: "https://login.example/authorize".into(),
            token: format!("{base}/token"),
            api: base,
        });
        // The browser: it goes to the page, and comes back with the code.
        let opened = |page: &str| {
            let page = page.to_string();
            assert!(page.starts_with("https://login.example/authorize?response_type=code&"));
            assert!(page.contains("client_id=app-1&redirect_uri=http%3A%2F%2Flocalhost%3A8765%2F"));
            assert!(page.contains("scope=user.read%20collection.read"));
            std::thread::spawn(move || {
                let state = page.split("state=").nth(1).unwrap().to_string();
                let visit = |query: &str| {
                    let mut tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, PORT)).unwrap();
                    write!(tcp, "GET /{query} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
                    let mut text = String::new();
                    let _ = tcp.read_to_string(&mut text);
                    text
                };
                // Others may come to that address too.
                assert!(visit("favicon.ico").contains("Esta página"));
                assert!(visit("?code=stolen&state=other").contains("Esta página"));
                assert!(visit(&format!("?code=c%2F1&state={state}")).contains("Pronto"));
            });
        };
        sign_in("app-1", opened).unwrap();
        assert_eq!(who().unwrap().name, "teste");

        let shelf = favorites().unwrap();
        let _ = sign_out();
        lock(&STATE).place = None;
        assert!(who().is_none());
        let titles: Vec<&str> = shelf.albums.iter().map(|a| &*a.title).collect();
        assert_eq!(titles, ["Salas Vazias", "Outro (Ao vivo)"]);
        let album = &shelf.albums[0];
        assert_eq!(
            (&*album.artist, album.badge.as_deref()),
            ("Lia", Some("Hi-Res"))
        );
        assert!(
            album
                .cover
                .as_str()
                .ends_with("https://resources.tidal.com/1280.jpg")
        );
        assert_eq!(
            album.url.as_deref(),
            Some("https://tidal.com/browse/album/1")
        );
        let song = &shelf.songs[0];
        assert_eq!(
            (&*song.track.album, song.track.seconds),
            ("Salas Vazias", 184.0)
        );
        assert_eq!((&*song.quality, song.hi_res), ("Lossless", false));
        assert_eq!(shelf.artists, ["Lia"]);

        let said: Vec<String> = requests.iter().take(7).collect();
        assert!(said[0].contains("code=c%2F1") && said[0].contains("code_verifier="));
        assert!(said[1].starts_with("GET /users/me "));
        assert!(said[2].contains("grant_type=refresh_token") && said[2].contains("R1"));
        assert!(
            said[4]
                .lines()
                .next()
                .unwrap()
                .contains("page%5Bcursor%5D=a%2Fb")
        );
        for r in &said[3..] {
            let (line, rest) = r.split_once("\r\n").unwrap();
            assert!(!line.contains("A2") && rest.contains("Bearer A2"), "{r}");
        }
    }
}
