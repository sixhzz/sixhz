//! Qobuz, with an application id that Qobuz issued to the person using the app: signing in, the
//! favourites, the catalogue and, with the key that comes with the id, the music.
//!
//! Neither comes with the app: the API terms forbid sharing them. Qobuz's own reference is not
//! public, so the requests follow the description in the apis.io catalogue, which is independent
//! and unverified. The tests below use a local server.

use crate::blocks::{BlockFile, PLAY};
use crate::library::Track;
use crate::source::{Media, TrackId};
use crate::streaming::{
    Album, ApiError, Form, Service, Shelf, Song, Who, ask, cover_id, is_of, lock, set_cover,
};
use crate::{vault, web};
use anyhow::anyhow;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, ErrorKind};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const BASE: &str = "https://www.qobuz.com/api.json/0.2";
/// The terms ask for this exact sentence.
pub const NOTICE: &str = "This application uses the Qobuz API but is not certified by Qobuz.";
pub const TERMS: &str = "https://static.qobuz.com/apps/api/QobuzAPI-TermsofUse.pdf";
pub const CONTACT: &str = "api@qobuz.com";
pub const TRACK: &str = "qobuz:";
const SECRET: &str = "qobuz";

/// The best file to ask for, as the service numbers them. It gives a lesser one when there is no
/// such file, or the plan does not have it.
pub const QUALITIES: [(u32, &str); 4] = [
    (27, "Até 24/192"),
    (7, "Até 24/96"),
    (6, "CD (16/44,1)"),
    (5, "MP3 320"),
];

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    app_id: String,
    /// Signs the requests for music. Empty when the listener has none.
    key: String,
    token: String,
    name: String,
    plan: Option<String>,
    quality: u32,
}

struct State {
    /// Where the service is, when a test has one of its own.
    base: Option<String>,
    session: Option<Session>,
    read: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    base: None,
    session: None,
    read: false,
});

fn base() -> String {
    let given = lock(&STATE).base.clone();
    given.unwrap_or_else(|| BASE.into())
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
        crate::log::write(&format!("the session of Qobuz was not kept: {e}"));
    }
}

pub fn who() -> Option<Who> {
    session().map(|s| Who {
        name: s.name,
        plan: s.plan,
        plays: !s.key.is_empty(),
    })
}

pub fn quality() -> u32 {
    let chosen = session().map_or(0, |s| s.quality);
    let known = QUALITIES.iter().any(|q| q.0 == chosen);
    if known { chosen } else { QUALITIES[0].0 }
}

/// From the next track on.
pub fn set_quality(quality: u32) {
    if let Some(session) = session() {
        keep(&Session { quality, ..session });
    }
}

pub fn sign_out() -> anyhow::Result<()> {
    lock(&STATE).session = None;
    vault::clear(SECRET)?;
    Ok(())
}

#[derive(Deserialize)]
struct LoginResponse {
    user_auth_token: String,
    #[serde(default)]
    user: User,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct User {
    display_name: Option<String>,
    login: Option<String>,
    email: Option<String>,
    credential: Option<Credential>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Credential {
    label: Option<String>,
}

/// An address of the service with its values.
fn address(method: &str, values: &[(&str, &str)]) -> String {
    let pairs: Vec<String> = (values.iter())
        .map(|(name, value)| format!("{name}={}", web::escape(value)))
        .collect();
    format!("{}/{method}?{}", base(), pairs.join("&"))
}

pub fn sign_in(form: &Form) -> Result<(), ApiError> {
    // The service asks for MD5. It is weak, so only HTTPS really protects the password.
    let password = format!("{:x}", md5::compute(&form.password));
    let values = [
        ("app_id", &*form.app),
        ("email", &*form.email),
        ("password", &*password),
    ];
    let (status, answer) = ask("GET", &address("user/login", &values), &[], None)?;
    match status {
        200 => {}
        400 | 401 => {
            return Err(ApiError::Refused(
                "O Qobuz recusou o login. Confira o app_id, o e-mail e a senha. Se estiverem \
                 certos, o seu app_id pode não ter permissão para entrar assim.",
            ));
        }
        code => return Err(ApiError::Unexpected(code)),
    }
    let answer: LoginResponse = serde_json::from_value(answer).map_err(|_| ApiError::Unreadable)?;
    if answer.user_auth_token.is_empty() {
        return Err(ApiError::Unreadable);
    }
    let user = answer.user;
    keep(&Session {
        app_id: form.app.clone(),
        key: form.key.clone(),
        token: answer.user_auth_token,
        name: [user.display_name, user.login, user.email]
            .into_iter()
            .flatten()
            .find(|n| !n.is_empty())
            .unwrap_or_else(|| form.email.clone()),
        plan: (user.credential.and_then(|c| c.label)).filter(|l| !l.is_empty()),
        quality: QUALITIES[0].0,
    });
    Ok(())
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ApiName {
    name: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ApiImage {
    small: Option<String>,
    medium: Option<String>,
    large: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ApiAlbum {
    id: Value,
    title: Option<String>,
    version: Option<String>,
    url: Option<String>,
    artist: Option<ApiName>,
    image: Option<ApiImage>,
    genre: Option<ApiName>,
    release_date_original: Option<String>,
    maximum_bit_depth: Option<u32>,
    maximum_sampling_rate: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ApiTrack {
    id: Value,
    title: Option<String>,
    version: Option<String>,
    performer: Option<ApiName>,
    album: Option<ApiAlbum>,
    duration: Option<f64>,
    track_number: Option<u32>,
    media_number: Option<u32>,
    maximum_bit_depth: Option<u32>,
    maximum_sampling_rate: Option<f64>,
}

/// Some ids are numbers, and others words.
fn id(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn name(n: Option<ApiName>) -> Option<String> {
    n.and_then(|n| n.name).filter(|n| !n.is_empty())
}

fn full_title(title: Option<String>, version: Option<String>) -> String {
    let title = title.unwrap_or_else(|| "Sem título".into());
    match version.filter(|v| !v.is_empty()) {
        Some(v) => format!("{title} ({v})"),
        None => title,
    }
}

/// Bits and Hz; the service gives kHz.
fn resolution(bits: Option<u32>, khz: Option<f64>) -> Option<(u32, u32)> {
    let hz = (khz? * 1000.0).round();
    (hz > 0.0).then_some((bits?, hz as u32))
}

fn above_cd((bits, rate): (u32, u32)) -> bool {
    bits > 16 || rate > 48_000
}

impl From<ApiAlbum> for Album {
    fn from(a: ApiAlbum) -> Self {
        let image = a.image.and_then(|i| i.large.or(i.medium).or(i.small));
        Album {
            id: id(&a.id),
            title: full_title(a.title, a.version),
            artist: name(a.artist).unwrap_or_default(),
            badge: resolution(a.maximum_bit_depth, a.maximum_sampling_rate)
                .filter(|r| above_cd(*r))
                .map(|(bits, rate)| format!("{bits}/{}", crate::output::khz(rate))),
            cover: cover_id(image.as_deref()),
            url: a.url.filter(|u| is_of(u, "qobuz.com")),
        }
    }
}

/// `of` is the album, when the track comes without one because it was asked for.
fn song(mut t: ApiTrack, of: Option<&Album>) -> Song {
    let mut album = t.album.take().unwrap_or_default();
    let resolution = resolution(t.maximum_bit_depth, t.maximum_sampling_rate);
    let genre = name(album.genre.take()).unwrap_or_default();
    let year = (album.release_date_original.as_ref()).and_then(|d| d.get(..4)?.parse().ok());
    let album = of.cloned().unwrap_or_else(|| album.into());
    let track = Track {
        id: TrackId::new(format!("{TRACK}{}", id(&t.id))),
        title: full_title(t.title, t.version),
        artist: name(t.performer).unwrap_or_else(|| album.artist.clone()),
        album: album.title,
        album_artist: album.artist,
        genre,
        year,
        disc: t.media_number.unwrap_or(1),
        number: t.track_number.unwrap_or(0),
        seconds: t.duration.unwrap_or(0.0),
        rate: resolution.map_or(0, |r| r.1),
        bits: resolution.map(|r| r.0),
        codec: "FLAC".into(),
        ..Track::default()
    };
    set_cover(&track.id, &album.cover);
    Song {
        track: Arc::new(track),
        quality: resolution.map_or(String::new(), |(bits, rate)| {
            format!("{bits} bits / {} kHz", crate::output::khz(rate))
        }),
        hi_res: resolution.is_some_and(above_cd),
        url: album.url,
    }
}

fn call(method: &str, values: &[(&str, &str)]) -> Result<Value, ApiError> {
    let session = session().ok_or(ApiError::Expired)?;
    let mut all = vec![("app_id", &*session.app_id)];
    all.extend(values);
    // The token goes in a header, never in the address.
    let headers = [("X-User-Auth-Token", &*session.token)];
    match ask("GET", &address(method, &all), &headers, None)? {
        (200, answer) => Ok(answer),
        (401, _) => Err(ApiError::Expired),
        (code, _) => Err(ApiError::Unexpected(code)),
    }
}

/// An entry that cannot be read is left out.
fn items<T: DeserializeOwned>(answer: &mut Value) -> Option<(usize, Vec<T>)> {
    let Value::Array(items) = answer["items"].take() else {
        return None;
    };
    let count = items.len();
    let read = items.into_iter().map(serde_json::from_value);
    Some((count, read.filter_map(Result::ok).collect()))
}

/// Reads one kind of favourite, page by page.
fn list<T: DeserializeOwned>(kind: &str) -> Result<Vec<T>, ApiError> {
    const MOST: usize = 5000;
    let (mut found, mut offset) = (Vec::new(), 0);
    loop {
        let from = offset.to_string();
        let values = [("type", kind), ("limit", "100"), ("offset", &*from)];
        let mut answer = call("favorite/getUserFavorites", &values)?;
        let total = answer[kind]["total"].as_u64().unwrap_or(0) as usize;
        // The service may send fewer than asked for, so count what really came.
        let (count, read) = items(&mut answer[kind]).ok_or(ApiError::Unreadable)?;
        offset += count;
        found.extend(read);
        if count == 0 || offset >= total.min(MOST) {
            return Ok(found);
        }
    }
}

pub fn favorites() -> Result<Shelf, ApiError> {
    let albums: Vec<ApiAlbum> = list("albums")?;
    let songs: Vec<ApiTrack> = list("tracks")?;
    let artists: Vec<ApiName> = list("artists")?;
    Ok(Shelf {
        albums: albums.into_iter().map(Into::into).collect(),
        songs: songs.into_iter().map(|t| song(t, None)).collect(),
        artists: artists.into_iter().filter_map(|a| name(Some(a))).collect(),
    })
}

pub fn search(query: &str) -> Result<Shelf, ApiError> {
    let mut answer = call("catalog/search", &[("query", query), ("limit", "50")])?;
    let albums = items::<ApiAlbum>(&mut answer["albums"]);
    let songs = items::<ApiTrack>(&mut answer["tracks"]);
    if albums.is_none() && songs.is_none() {
        return Err(ApiError::Unreadable);
    }
    let artists = items::<ApiName>(&mut answer["artists"]).unwrap_or_default();
    Ok(Shelf {
        albums: (albums.unwrap_or_default().1.into_iter())
            .map(Into::into)
            .collect(),
        songs: (songs.unwrap_or_default().1.into_iter())
            .map(|t| song(t, None))
            .collect(),
        artists: (artists.1.into_iter())
            .filter_map(|a| name(Some(a)))
            .collect(),
    })
}

pub fn album(album: &Album) -> Result<Vec<Song>, ApiError> {
    let mut answer = call("album/get", &[("album_id", &*album.id), ("limit", "500")])?;
    let (_, songs) = items::<ApiTrack>(&mut answer["tracks"]).ok_or(ApiError::Unreadable)?;
    Ok(songs.into_iter().map(|t| song(t, Some(album))).collect())
}

/// Where the file of a track is for a while, and what it is.
struct File {
    url: String,
    ext: &'static str,
}

fn sign(format: &str, track: &str, moment: &str, key: &str) -> String {
    let all = format!("trackgetFileUrlformat_id{format}intentstreamtrack_id{track}{moment}{key}");
    format!("{:x}", md5::compute(all))
}

fn file(track: &str, quality: u32) -> anyhow::Result<File> {
    let said = |e: ApiError| anyhow!(e.message(Service::Qobuz));
    let key = session().ok_or_else(|| said(ApiError::Expired))?.key;
    let since = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let (format, moment) = (quality.to_string(), since.as_secs().to_string());
    let signed = sign(&format, track, &moment, &key);
    let values = [
        ("request_ts", &*moment),
        ("request_sig", &*signed),
        ("track_id", track),
        ("format_id", &*format),
        ("intent", "stream"),
    ];
    let answer = match call("track/getFileUrl", &values) {
        Err(ApiError::Unexpected(400)) => anyhow::bail!(
            "O Qobuz não aceitou a assinatura do pedido. Confira o app_secret, saindo da conta e \
             entrando de novo."
        ),
        answer => answer.map_err(said)?,
    };
    let safe = |u: &&str| u.starts_with("https://") || !base().starts_with("https://");
    let url = answer["url"].as_str().filter(safe);
    if answer["sample"].as_bool() == Some(true) || url.is_none() {
        anyhow::bail!("O seu plano do Qobuz não libera esta música inteira.");
    }
    let is_mp3 = answer["mime_type"].as_str() == Some("audio/mpeg");
    Ok(File {
        url: url.unwrap_or_default().into(),
        ext: if is_mp3 { "mp3" } else { "flac" },
    })
}

/// The music, read over the network as it plays. Nothing of it is kept.
pub fn open(track: &str) -> anyhow::Result<Media> {
    let quality = quality();
    let found = file(track, quality)?;
    let size = (web::size(&found.url, 20))
        .ok_or_else(|| anyhow!(ApiError::Offline.message(Service::Qobuz)))?;
    let (track, url) = (track.to_string(), Mutex::new(Some(found.url)));
    let fetch = move |from: u64, count: usize| {
        let known = lock(&url).clone();
        let address = match known {
            Some(address) => address,
            // The old one ended, as after a long pause.
            None => {
                let new = file(&track, quality).map_err(io::Error::other)?.url;
                *lock(&url) = Some(new.clone());
                new
            }
        };
        let range = format!("bytes={from}-{}", from + count.max(1) as u64 - 1);
        match web::request("GET", &address, &[("Range", &*range)], None, 30) {
            Some((206, bytes)) => Ok((from, bytes)),
            Some((200, bytes)) => Ok((0, bytes)),
            Some(_) => {
                *lock(&url) = None;
                Err(ErrorKind::PermissionDenied.into())
            }
            None => Err(ErrorKind::TimedOut.into()),
        }
    };
    Ok(Media {
        stream: Box::new(BlockFile::new(Arc::new(fetch), size, PLAY)),
        extension: Some(found.ext.into()),
        part: None,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::streaming::Desk;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::MutexGuard;
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    /// The session is one for the whole app, so these tests take turns.
    static ALONE: Mutex<()> = Mutex::new(());

    /// Answers with what `say` gives for each request, and returns them whole.
    fn server(
        say: impl Fn(usize, &str) -> (&'static str, String, Vec<u8>) + Send + 'static,
    ) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (i, stream) in listener.incoming().flatten().enumerate() {
                let mut stream: TcpStream = stream;
                let mut buffer = [0u8; 4096];
                let n = stream.read(&mut buffer).unwrap_or(0);
                let asked = String::from_utf8_lossy(&buffer[..n]).into_owned();
                let (status, headers, body) = say(i, &asked);
                let _ = tx.send(asked);
                let length = body.len();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\n{headers}Content-Length: {length}\r\n\
                     Connection: close\r\n\r\n"
                );
                let _ = stream.write_all(&body);
            }
        });
        (base, rx)
    }

    /// One answer after another.
    fn in_order(answers: Vec<(&'static str, String)>) -> (String, Receiver<String>) {
        server(move |i, _| {
            let (status, body) = answers.get(i).cloned().unwrap_or(("404 X", String::new()));
            let headers = "Location: http://127.0.0.1:9/elsewhere\r\n";
            (status, headers.into(), body.into_bytes())
        })
    }

    /// Signed in, at that address, until it is let go of.
    struct Signed(#[allow(dead_code)] MutexGuard<'static, ()>);

    impl Drop for Signed {
        fn drop(&mut self) {
            let mut state = lock(&STATE);
            (state.base, state.session, state.read) = (None, None, true);
        }
    }

    fn at(base: &str, session: Option<Session>) -> Signed {
        let alone = lock(&ALONE);
        let mut state = lock(&STATE);
        (state.base, state.session, state.read) = (Some(base.into()), session, true);
        Signed(alone)
    }

    fn session() -> Session {
        Session {
            app_id: "123".into(),
            key: "key".into(),
            token: "tok".into(),
            name: "Teste".into(),
            plan: Some("Studio".into()),
            quality: 27,
        }
    }

    const ALBUM: &str = r#"{"id":"x1","title":"Salas Vazias","version":null,
        "artist":{"id":1,"name":"Lia Monteverde"},"maximum_bit_depth":24,
        "release_date_original":"2019-03-01",
        "maximum_sampling_rate":96.0,"url":"https://www.qobuz.com/album/x",
        "image":{"small":"https://static.qobuz.com/s.jpg","large":"https://static.qobuz.com/l.jpg"}}"#;

    fn answers() -> Vec<(&'static str, String)> {
        let track = format!(
            r#"{{"id":7,"title":"Corredor","version":"Ao vivo","duration":184,"album":{ALBUM},
            "performer":{{"name":"Lia"}},"maximum_bit_depth":16,"maximum_sampling_rate":44.1}}"#
        );
        vec![
            // Two pages of albums; the second also has an entry that makes no sense.
            (
                "200 OK",
                format!(r#"{{"albums":{{"total":3,"items":[{ALBUM}]}}}}"#),
            ),
            (
                "200 OK",
                r#"{"albums":{"total":3,"items":[{"title":"Outro"},{"title":[1]}]}}"#.into(),
            ),
            (
                "200 OK",
                format!(r#"{{"tracks":{{"total":1,"items":[{track}]}}}}"#),
            ),
            (
                "200 OK",
                r#"{"artists":{"total":1,"items":[{"id":1,"name":"Oto Verli"}]}}"#.into(),
            ),
        ]
    }

    /// A page that is signed in and has favourites, for the tests of the window.
    pub fn sample() -> (Desk, impl Drop) {
        let (base, _requests) = in_order(answers());
        let signed = at(&base, Some(session()));
        let mut favorites = favorites().unwrap();
        for a in &mut favorites.albums {
            a.cover = cover_id(None);
        }
        for s in &favorites.songs {
            set_cover(&s.track.id, &cover_id(None));
        }
        let mut desk = Desk::new(Service::Qobuz);
        desk.favorites = Some(favorites);
        (desk, signed)
    }

    #[test]
    fn favourites_are_read_page_by_page() {
        let (base, requests) = in_order(answers());
        let _signed = at(&base, Some(session()));
        let f = favorites().unwrap();
        assert_eq!(f.albums.len(), 2);
        let a = &f.albums[0];
        assert_eq!((&*a.id, &*a.title), ("x1", "Salas Vazias"));
        assert_eq!(a.artist, "Lia Monteverde");
        assert_eq!(a.badge.as_deref(), Some("24/96"));
        assert!((a.cover.as_str()).ends_with("https://static.qobuz.com/l.jpg"));
        assert_eq!(f.albums[1].badge, None);
        let s = &f.songs[0];
        let t = &s.track;
        assert_eq!((&*t.title, &*t.artist), ("Corredor (Ao vivo)", "Lia"));
        assert_eq!((t.id.as_str(), t.year), ("qobuz:7", Some(2019)));
        assert_eq!((&*s.quality, s.hi_res), ("16 bits / 44,1 kHz", false));
        assert_eq!(f.artists, ["Oto Verli"]);

        let requests: Vec<String> = requests.iter().take(4).collect();
        assert!(requests[0].starts_with("GET /favorite/getUserFavorites?"));
        assert!(requests[0].contains("type=albums") && requests[0].contains("offset=0"));
        assert!(requests[1].contains("type=albums") && requests[1].contains("offset=1"));
        for r in &requests {
            // The token goes in a header, never in the address.
            let (line, headers) = r.split_once("\r\n").unwrap();
            assert!(!line.contains("tok"), "{line}");
            assert!(headers.to_lowercase().contains("x-user-auth-token: tok"));
            assert!(!headers.to_lowercase().contains("sixhz-stay"));
        }
    }

    #[test]
    fn failed_favourites_are_explained_and_keep_what_was_there() {
        let run = |status, body: &str| {
            let (base, _requests) = in_order(vec![(status, body.to_string())]);
            let _signed = at(&base, Some(session()));
            favorites().err().unwrap()
        };
        assert_eq!(run("401 Unauthorized", "{}"), ApiError::Expired);
        assert_eq!(run("500 Error", "{}"), ApiError::Unexpected(500));
        assert_eq!(run("200 OK", "{}"), ApiError::Unreadable);

        let (mut desk, _signed) = sample();
        desk.refresh();
        while desk.busy() {
            std::thread::sleep(Duration::from_millis(5));
            desk.update();
        }
        assert!(desk.error.is_some());
        assert_eq!(desk.shown().unwrap().albums.len(), 2);
    }

    const GOOD: &str = r#"{"user_auth_token":"tok","user":{"id":1,"display_name":"Teste",
        "credential":{"label":"Studio"}}}"#;

    fn form() -> Form {
        Form {
            app: "123".into(),
            key: "key".into(),
            email: "a+b@example.com".into(),
            password: "password".into(),
        }
    }

    #[test]
    fn failures_are_told_apart() {
        let run = |status, body: &str| {
            let (base, _request) = in_order(vec![(status, body.into())]);
            let _signed = at(&base, None);
            sign_in(&form()).err().unwrap()
        };
        let refused = r#"{"status":"error","code":401,"message":"no"}"#;
        assert!(matches!(
            run("401 Unauthorized", refused),
            ApiError::Refused(_)
        ));
        assert!(matches!(
            run("400 Bad Request", refused),
            ApiError::Refused(_)
        ));
        assert_eq!(run("503 Unavailable", "{}"), ApiError::Unexpected(503));
        assert_eq!(run("200 OK", "<html>"), ApiError::Unreadable);
        let nothing = r#"{"user_auth_token":""}"#;
        assert_eq!(run("200 OK", nothing), ApiError::Unreadable);
        // A redirect is an error: the credentials must not follow it.
        assert_eq!(run("302 Found", ""), ApiError::Unexpected(302));
        let _signed = at("http://127.0.0.1:9", None);
        assert_eq!(sign_in(&form()).err(), Some(ApiError::Offline));
    }

    #[test]
    fn the_session_is_kept_in_the_vault_until_sign_out() {
        let (base, request) = in_order(vec![("200 OK", GOOD.into())]);
        let _signed = at(&base, None);
        let mut desk = Desk::new(Service::Qobuz);
        assert!(!desk.ready() && desk.who().is_none());
        desk.form = form();
        desk.sign_in(|_| {});
        assert!(desk.form.password.is_empty(), "the form kept the password");
        while desk.busy() {
            std::thread::sleep(Duration::from_millis(5));
            desk.update();
        }
        assert_eq!(desk.error, None);
        let line = request.recv().unwrap();
        assert!(line.starts_with("GET /user/login?app_id=123&"), "{line}");
        // The plus sign must be escaped, or it would arrive as a space.
        assert!(line.contains("email=a%2Bb"), "{line}");
        // MD5 of "password", a published value; the plain text must not be sent.
        assert!(line.contains("password=5f4dcc3b5aa765d61d8327deb882cf99"));
        // As after the app opens again.
        let again = || {
            lock(&STATE).read = false;
            who()
        };
        let account = again().unwrap();
        assert_eq!((&*account.name, account.plays), ("Teste", true));
        assert_eq!(account.plan.as_deref(), Some("Studio"));
        set_quality(6);
        again();
        assert_eq!(quality(), 6);
        desk.sign_out();
        assert_eq!(again(), None);
    }

    #[test]
    fn music_is_asked_for_signed_and_read_in_parts_also_after_its_address_ends() {
        let music: Vec<u8> = (0..1_300_000u32).map(|i| (i % 251) as u8).collect();
        let whole = music.clone();
        let place = Arc::new(Mutex::new(String::new()));
        let here = place.clone();
        let (base, requests) = server(move |i, asked| {
            let line = asked.lines().next().unwrap();
            if line.contains("/track/getFileUrl") {
                let here = lock(&here).clone();
                let body = format!(r#"{{"url":"{here}/file{i}","mime_type":"audio/flac"}}"#);
                return ("200 OK", String::new(), body.into_bytes());
            }
            // The first address works only for the question of the size.
            let range = asked.to_lowercase();
            let range = range.split("range: bytes=").nth(1).unwrap();
            let (from, to) = range.lines().next().unwrap().split_once('-').unwrap();
            let from: usize = from.parse().unwrap();
            let to = (to.trim().parse::<usize>().unwrap() + 1).min(music.len());
            if line.contains("/file0") && to > 1 {
                return ("403 Forbidden", String::new(), Vec::new());
            }
            let headers = format!("Content-Range: bytes {from}-{}/{}\r\n", to - 1, music.len());
            ("206 Partial Content", headers, music[from..to].to_vec())
        });
        *lock(&place) = base.clone();
        let _signed = at(&base, Some(session()));
        let mut media = open("77").unwrap();
        assert_eq!(media.extension.as_deref(), Some("flac"));
        assert_eq!(media.stream.byte_len(), Some(whole.len() as u64));
        media.stream.seek(SeekFrom::Start(1_000_000)).unwrap();
        let mut rest = Vec::new();
        media.stream.read_to_end(&mut rest).unwrap();
        assert!(rest == whole[1_000_000..], "the parts are not the file");

        let first = requests.recv().unwrap();
        let line = first.lines().next().unwrap();
        let value = |name: &str| {
            let rest = line.split(&format!("{name}=")).nth(1).unwrap();
            rest.split(['&', ' ']).next().unwrap().to_string()
        };
        assert_eq!(
            (value("track_id"), value("format_id")),
            ("77".into(), "27".into())
        );
        let signed = format!(
            "trackgetFileUrlformat_id27intentstreamtrack_id77{}key",
            value("request_ts")
        );
        let signed = format!("{:x}", md5::compute(signed));
        assert_eq!(value("request_sig"), signed);
        // The place of the file is told nothing of the account.
        for r in requests.try_iter().filter(|r| r.contains("/file")) {
            assert!(!r.contains("tok"), "{r}");
        }
    }

    #[test]
    fn a_plan_without_the_music_and_a_wrong_key_are_explained() {
        let run = |status, body: &str| {
            let (base, _requests) = in_order(vec![(status, body.into())]);
            let _signed = at(&base, Some(session()));
            open("1").err().unwrap().to_string()
        };
        let sample = r#"{"url":"https://x/y","sample":true}"#;
        assert!(run("200 OK", sample).contains("plano"));
        assert!(run("400 Bad Request", "{}").contains("app_secret"));
        assert!(run("401 Unauthorized", "{}").contains("entre de novo"));
    }

    #[test]
    fn the_catalogue_is_searched_and_an_album_opens() {
        let found = format!(r#"{{"albums":{{"items":[{ALBUM}]}},"tracks":{{"items":[]}}}}"#);
        let inside = r#"{"tracks":{"items":[{"id":8,"title":"Um","track_number":1,
            "maximum_bit_depth":24,"maximum_sampling_rate":96}]}}"#;
        let (base, requests) = in_order(vec![("200 OK", found), ("200 OK", inside.into())]);
        let _signed = at(&base, Some(session()));
        let shelf = search("salas & cia").unwrap();
        let songs = album(&shelf.albums[0]).unwrap();
        let t = &songs[0].track;
        assert_eq!((&*t.album, &*t.artist), ("Salas Vazias", "Lia Monteverde"));
        assert_eq!((t.number, t.bits, songs[0].hi_res), (1, Some(24), true));
        assert!(requests.recv().unwrap().contains("query=salas%20%26%20cia"));
        assert!(requests.recv().unwrap().contains("album_id=x1"));
    }
}
