//! Signing in to Qobuz with an application id that Qobuz issued to the person using the app, and
//! listing their favourites.
//!
//! No id comes with the app: the API terms forbid sharing one. Qobuz's own reference is not
//! public, so the requests follow the description in the apis.io catalogue, which is independent
//! and unverified. The tests below use a local server.
//!
//! Favourites stay in memory: the terms forbid indexing the service.

use crate::source::{Media, MusicSource, TrackId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const BASE: &str = "https://www.qobuz.com/api.json/0.2";
/// The terms ask for this exact sentence.
pub const NOTICE: &str = "This application uses the Qobuz API but is not certified by Qobuz.";
pub const TERMS: &str = "https://static.qobuz.com/apps/api/QobuzAPI-TermsofUse.pdf";
pub const CONTACT: &str = "api@qobuz.com";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    app_id: String,
    token: String,
    pub name: String,
    pub plan: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum ApiError {
    Refused,
    /// The saved session is not accepted any more.
    Expired,
    Offline,
    Unexpected(u16),
    /// The answer was not the one the catalogue describes.
    Unreadable,
}

impl ApiError {
    /// Never includes the request, which carries the password hash.
    pub fn message(&self) -> String {
        match self {
            ApiError::Refused => "O Qobuz recusou o login. Confira o app_id, o e-mail e a senha. \
                 Se estiverem certos, o seu app_id pode não ter permissão para entrar assim."
                .into(),
            ApiError::Expired => {
                "O Qobuz não aceitou a sessão guardada. Saia da conta e entre de novo.".into()
            }
            ApiError::Offline => {
                "Não foi possível falar com o Qobuz. Confira a conexão com a internet.".into()
            }
            ApiError::Unexpected(code) => {
                format!("O Qobuz respondeu com o erro {code}. Tente de novo mais tarde.")
            }
            ApiError::Unreadable => {
                "O Qobuz respondeu em um formato que o sixhz não conhece.".into()
            }
        }
    }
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

fn agent(https_only: bool, seconds: u64) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(https_only)
        // Credentials go to this address and nowhere else.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .user_agent("sixhz")
        .build()
        .into()
}

fn login(base: &str, app_id: &str, email: &str, password: &str) -> Result<Session, ApiError> {
    let mut response = agent(base.starts_with("https://"), 20)
        .get(format!("{base}/user/login"))
        .query("app_id", app_id)
        .query("email", email)
        // The service asks for MD5. It is weak, so only HTTPS really protects the password.
        .query("password", format!("{:x}", md5::compute(password)))
        .call()
        .map_err(|_| ApiError::Offline)?;
    match response.status().as_u16() {
        200 => {}
        400 | 401 => return Err(ApiError::Refused),
        code => return Err(ApiError::Unexpected(code)),
    }
    let answer: LoginResponse = response
        .body_mut()
        .read_json()
        .map_err(|_| ApiError::Unreadable)?;
    if answer.user_auth_token.is_empty() {
        return Err(ApiError::Unreadable);
    }
    let user = answer.user;
    Ok(Session {
        app_id: app_id.to_string(),
        token: answer.user_auth_token,
        name: [user.display_name, user.login, user.email]
            .into_iter()
            .flatten()
            .find(|n| !n.is_empty())
            .unwrap_or_else(|| email.to_string()),
        plan: user
            .credential
            .and_then(|c| c.label)
            .filter(|l| !l.is_empty()),
    })
}

pub struct FavoriteAlbum {
    pub title: String,
    pub artist: String,
    /// Such as `24/96`, for albums above CD quality.
    pub badge: Option<String>,
    pub cover: TrackId,
    /// The album's page on Qobuz.
    pub url: Option<String>,
}

pub struct FavoriteTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub seconds: f64,
    pub quality: String,
    pub hi_res: bool,
    pub cover: TrackId,
    pub url: Option<String>,
}

#[derive(Default)]
pub struct Favorites {
    pub albums: Vec<FavoriteAlbum>,
    pub tracks: Vec<FavoriteTrack>,
    pub artists: Vec<String>,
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
    title: Option<String>,
    version: Option<String>,
    url: Option<String>,
    artist: Option<ApiName>,
    image: Option<ApiImage>,
    maximum_bit_depth: Option<u32>,
    maximum_sampling_rate: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ApiTrack {
    title: Option<String>,
    version: Option<String>,
    performer: Option<ApiName>,
    album: Option<ApiAlbum>,
    duration: Option<f64>,
    maximum_bit_depth: Option<u32>,
    maximum_sampling_rate: Option<f64>,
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

/// Only addresses of Qobuz itself are opened or downloaded, whatever the answer says.
fn trusted(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host == "qobuz.com"
        || (host.ends_with(".qobuz.com")
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
}

const COVER: &str = "qobuz-cover:";

fn cover_id(image: Option<ApiImage>) -> TrackId {
    let url = image.and_then(|i| i.large.or(i.medium).or(i.small));
    TrackId::new(format!("{COVER}{}", url.unwrap_or_default()))
}

impl From<ApiAlbum> for FavoriteAlbum {
    fn from(a: ApiAlbum) -> Self {
        FavoriteAlbum {
            title: full_title(a.title, a.version),
            artist: name(a.artist).unwrap_or_default(),
            badge: resolution(a.maximum_bit_depth, a.maximum_sampling_rate)
                .filter(|r| above_cd(*r))
                .map(|(bits, rate)| format!("{bits}/{}", crate::output::khz(rate))),
            cover: cover_id(a.image),
            url: a.url.filter(|u| trusted(u)),
        }
    }
}

impl From<ApiTrack> for FavoriteTrack {
    fn from(t: ApiTrack) -> Self {
        let album = t.album.unwrap_or_default();
        let resolution = resolution(t.maximum_bit_depth, t.maximum_sampling_rate);
        FavoriteTrack {
            title: full_title(t.title, t.version),
            artist: name(t.performer)
                .or_else(|| name(album.artist))
                .unwrap_or_default(),
            album: full_title(album.title, album.version),
            seconds: t.duration.unwrap_or(0.0),
            quality: resolution.map_or(String::new(), |(bits, rate)| {
                format!("{bits} bits / {} kHz", crate::output::khz(rate))
            }),
            hi_res: resolution.is_some_and(above_cd),
            cover: cover_id(album.image),
            url: album.url.filter(|u| trusted(u)),
        }
    }
}

/// Reads one kind of favourite, page by page. An entry that cannot be read is left out.
fn list<T: DeserializeOwned>(
    agent: &ureq::Agent,
    base: &str,
    session: &Session,
    kind: &str,
) -> Result<Vec<T>, ApiError> {
    const PAGE: usize = 100;
    const MOST: usize = 5000;
    let (mut found, mut offset) = (Vec::new(), 0);
    loop {
        let mut response = agent
            .get(format!("{base}/favorite/getUserFavorites"))
            .query("app_id", &session.app_id)
            .query("type", kind)
            .query("limit", PAGE.to_string())
            .query("offset", offset.to_string())
            .header("X-User-Auth-Token", &session.token)
            .call()
            .map_err(|_| ApiError::Offline)?;
        match response.status().as_u16() {
            200 => {}
            401 => return Err(ApiError::Expired),
            code => return Err(ApiError::Unexpected(code)),
        }
        let mut answer: Value = response
            .body_mut()
            .read_json()
            .map_err(|_| ApiError::Unreadable)?;
        let total = answer[kind]["total"].as_u64().unwrap_or(0) as usize;
        let Value::Array(items) = answer[kind]["items"].take() else {
            return Err(ApiError::Unreadable);
        };
        // The service may send fewer than asked for, so count what really came.
        offset += items.len();
        let last = items.is_empty() || offset >= total.min(MOST);
        found.extend(
            items
                .into_iter()
                .filter_map(|i| serde_json::from_value(i).ok()),
        );
        if last {
            return Ok(found);
        }
    }
}

fn favorites(base: &str, session: &Session) -> Result<Favorites, ApiError> {
    let agent = agent(base.starts_with("https://"), 20);
    let albums: Vec<ApiAlbum> = list(&agent, base, session, "albums")?;
    let tracks: Vec<ApiTrack> = list(&agent, base, session, "tracks")?;
    let artists: Vec<ApiName> = list(&agent, base, session, "artists")?;
    Ok(Favorites {
        albums: albums.into_iter().map(Into::into).collect(),
        tracks: tracks.into_iter().map(Into::into).collect(),
        artists: artists.into_iter().filter_map(|a| name(Some(a))).collect(),
    })
}

/// Covers of favourites. There is no audio here.
pub struct QobuzCovers;

impl MusicSource for QobuzCovers {
    fn owns(&self, id: &TrackId) -> bool {
        id.as_str().starts_with(COVER)
    }

    fn open(&self, _: &TrackId) -> anyhow::Result<Media> {
        anyhow::bail!("o sixhz ainda não toca o catálogo do Qobuz")
    }

    fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        let url = id.as_str().strip_prefix(COVER).filter(|u| trusted(u))?;
        let mut response = agent(true, 8).get(url).call().ok()?;
        if response.status().as_u16() != 200 {
            return None;
        }
        response.body_mut().read_to_vec().ok()
    }
}

/// Keeps the session in the Windows Credential Manager, tied to the Windows account.
struct Vault(&'static str);

impl Vault {
    fn entry(&self) -> keyring::Result<keyring::Entry> {
        keyring::Entry::new(self.0, "qobuz")
    }

    fn load(&self) -> Option<Session> {
        let text = self.entry().ok()?.get_password().ok()?;
        serde_json::from_str(&text).ok()
    }

    fn save(&self, session: &Session) -> anyhow::Result<()> {
        self.entry()?
            .set_password(&serde_json::to_string(session)?)?;
        Ok(())
    }

    fn clear(&self) -> anyhow::Result<()> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

const VAULT: Vault = Vault(if cfg!(test) { "sixhz-test" } else { "sixhz" });

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Tab {
    #[default]
    Albums,
    Tracks,
    Artists,
}

/// The account page's state.
pub struct Account {
    pub tab: Tab,
    pub favorites: Option<Favorites>,
    loading: Option<Receiver<Result<Favorites, ApiError>>>,
    pub app_id: String,
    pub email: String,
    pub password: String,
    pub session: Option<Session>,
    pub error: Option<String>,
    waiting: Option<Receiver<Result<Session, ApiError>>>,
    base: String,
}

impl Account {
    /// As it was left, with the session from the vault of Windows.
    pub fn load() -> Account {
        Account {
            session: VAULT.load(),
            ..Account::closed()
        }
    }

    /// Nothing is read: the basic mode does not show it.
    pub fn closed() -> Account {
        Account {
            tab: Tab::default(),
            favorites: None,
            loading: None,
            app_id: String::new(),
            email: String::new(),
            password: String::new(),
            session: None,
            error: None,
            waiting: None,
            base: BASE.into(),
        }
    }

    pub fn busy(&self) -> bool {
        self.waiting.is_some()
    }

    pub fn loading(&self) -> bool {
        self.loading.is_some()
    }

    /// Asks for the favourites, unless that is already happening.
    pub fn refresh(&mut self) {
        let Some(session) = self.session.clone().filter(|_| !self.loading()) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let base = self.base.clone();
        self.error = None;
        self.loading = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(favorites(&base, &session));
        });
    }

    fn update_favorites(&mut self) {
        let Some(rx) = &self.loading else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(ApiError::Unreadable),
        };
        self.loading = None;
        match result {
            Ok(f) => self.favorites = Some(f),
            // What was on screen stays there.
            Err(e) => self.error = Some(e.message()),
        }
    }

    pub fn ready(&self) -> bool {
        !self.busy()
            && !self.app_id.trim().is_empty()
            && !self.email.trim().is_empty()
            && !self.password.is_empty()
    }

    pub fn sign_in(&mut self) {
        if !self.ready() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let base = self.base.clone();
        let app_id = self.app_id.trim().to_string();
        let email = self.email.trim().to_string();
        // The password leaves the form here and is never written anywhere.
        let password = std::mem::take(&mut self.password);
        self.error = None;
        self.waiting = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(login(&base, &app_id, &email, &password));
        });
    }

    pub fn update(&mut self) {
        self.update_favorites();
        let Some(rx) = &self.waiting else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(ApiError::Offline),
        };
        self.waiting = None;
        match result {
            Ok(session) => {
                if let Err(e) = VAULT.save(&session) {
                    self.error = Some(format!(
                        "Você entrou, mas o Windows não guardou a sessão ({e}). \
                         Será preciso entrar de novo na próxima vez."
                    ));
                }
                self.app_id.clear();
                self.email.clear();
                self.session = Some(session);
            }
            Err(e) => self.error = Some(e.message()),
        }
    }

    /// Forgets the session and the application id on this computer.
    pub fn sign_out(&mut self) {
        match VAULT.clear() {
            Ok(()) => {
                self.session = None;
                self.favorites = None;
                self.loading = None;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("O Windows não apagou a sessão: {e}")),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers one request and returns its first line.
    fn server(status: &'static str, body: &'static str) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let n = stream.read(&mut buffer).unwrap();
            let text = String::from_utf8_lossy(&buffer[..n]).into_owned();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Location: http://127.0.0.1:9/elsewhere\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let _ = tx.send(text.lines().next().unwrap_or_default().to_string());
        });
        (base, rx)
    }

    /// Answers one request after another and returns them whole.
    fn server_for(answers: Vec<(&'static str, String)>) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0u8; 4096];
                let n = stream.read(&mut buffer).unwrap();
                let _ = tx.send(String::from_utf8_lossy(&buffer[..n]).into_owned());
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

    fn session() -> Session {
        Session {
            app_id: "123".into(),
            token: "tok".into(),
            name: "Teste".into(),
            plan: Some("Studio".into()),
        }
    }

    const ALBUM: &str = r#"{"id":"x","title":"Salas Vazias","version":null,
        "artist":{"id":1,"name":"Lia Monteverde"},"maximum_bit_depth":24,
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

    /// An account that is signed in and has favourites, for the interface tests.
    pub fn sample() -> Account {
        let (base, _requests) = server_for(answers());
        let mut favorites = favorites(&base, &session()).unwrap();
        for a in &mut favorites.albums {
            a.cover = TrackId::new(COVER);
        }
        Account {
            session: Some(session()),
            favorites: Some(favorites),
            base: "http://127.0.0.1:9".into(),
            ..Account::load()
        }
    }

    #[test]
    fn favourites_are_read_page_by_page() {
        let (base, requests) = server_for(answers());
        let f = favorites(&base, &session()).unwrap();
        assert_eq!(f.albums.len(), 2);
        let a = &f.albums[0];
        assert_eq!(
            (a.title.as_str(), a.artist.as_str()),
            ("Salas Vazias", "Lia Monteverde")
        );
        assert_eq!(a.badge.as_deref(), Some("24/96"));
        assert_eq!(
            a.cover.as_str(),
            "qobuz-cover:https://static.qobuz.com/l.jpg"
        );
        assert_eq!(f.albums[1].badge, None);
        let t = &f.tracks[0];
        assert_eq!(
            (t.title.as_str(), t.artist.as_str()),
            ("Corredor (Ao vivo)", "Lia")
        );
        assert_eq!(
            (t.quality.as_str(), t.hi_res),
            ("16 bits / 44,1 kHz", false)
        );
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
        }
    }

    #[test]
    fn failed_favourites_are_explained_and_keep_what_was_there() {
        let run = |status, body: &str| {
            let (base, _requests) = server_for(vec![(status, body.to_string())]);
            favorites(&base, &session()).err().unwrap()
        };
        assert_eq!(run("401 Unauthorized", "{}"), ApiError::Expired);
        assert_eq!(run("500 Error", "{}"), ApiError::Unexpected(500));
        assert_eq!(run("200 OK", "{}"), ApiError::Unreadable);

        let mut a = sample();
        a.refresh();
        while a.loading() {
            std::thread::sleep(Duration::from_millis(5));
            a.update();
        }
        assert!(a.error.is_some());
        assert_eq!(a.favorites.unwrap().albums.len(), 2);
    }

    #[test]
    fn only_addresses_of_qobuz_are_trusted() {
        assert!(trusted("https://www.qobuz.com/album/x"));
        assert!(trusted("https://static.qobuz.com/images/a.jpg"));
        for url in [
            "http://www.qobuz.com/a",
            "https://qobuz.com.example.org/a",
            "https://notqobuz.com/a",
            "https://user@evil.org#.qobuz.com",
            "https://evil.org@www.qobuz.com/a",
            "https://evil.org:1\\.qobuz.com/a",
            "file:///C:/a.exe",
            "",
        ] {
            assert!(!trusted(url), "{url}");
        }
    }

    const GOOD: &str = r#"{"user_auth_token":"tok","user":{"id":1,"display_name":"Teste",
        "credential":{"label":"Studio"}}}"#;

    #[test]
    fn a_good_login_sends_what_the_catalogue_describes() {
        let (base, request) = server("200 OK", GOOD);
        let s = login(&base, "123", "a+b@example.com", "password").unwrap();
        assert_eq!((s.token.as_str(), s.name.as_str()), ("tok", "Teste"));
        assert_eq!(s.plan.as_deref(), Some("Studio"));
        let line = request.recv().unwrap();
        assert!(line.starts_with("GET /user/login?"), "{line}");
        assert!(line.contains("app_id=123"));
        // The plus sign must be escaped, or it would arrive as a space.
        assert!(line.contains("email=a%2Bb"), "{line}");
        // MD5 of "password", a published value; the plain text must not be sent.
        assert!(line.contains("password=5f4dcc3b5aa765d61d8327deb882cf99"));
    }

    #[test]
    fn failures_are_told_apart() {
        let run = |status, body| {
            let (base, _request) = server(status, body);
            login(&base, "1", "a@example.com", "secret").err().unwrap()
        };
        let refused = r#"{"status":"error","code":401,"message":"no"}"#;
        assert_eq!(run("401 Unauthorized", refused), ApiError::Refused);
        assert_eq!(run("400 Bad Request", refused), ApiError::Refused);
        assert_eq!(run("503 Unavailable", "{}"), ApiError::Unexpected(503));
        assert_eq!(run("200 OK", "<html>"), ApiError::Unreadable);
        assert_eq!(
            run("200 OK", r#"{"user_auth_token":""}"#),
            ApiError::Unreadable
        );
        // A redirect is an error: the credentials must not follow it.
        assert_eq!(run("302 Found", ""), ApiError::Unexpected(302));
        let nobody = login("http://127.0.0.1:9", "1", "a@example.com", "secret");
        assert_eq!(nobody.err(), Some(ApiError::Offline));
    }

    /// One test, because both parts use the same entry in the Credential Manager.
    #[test]
    fn the_session_is_kept_by_windows_until_sign_out() {
        VAULT.clear().unwrap();
        let (base, _request) = server("200 OK", GOOD);
        let mut a = Account::load();
        assert!(a.session.is_none());
        a.base = base;
        assert!(!a.ready());
        a.app_id = "123".into();
        a.email = "a@example.com".into();
        a.password = "password".into();
        a.sign_in();
        assert!(a.password.is_empty(), "the form kept the password");
        while a.busy() {
            std::thread::sleep(Duration::from_millis(5));
            a.update();
        }
        assert_eq!(a.error, None);
        assert_eq!(Account::load().session.unwrap().name, "Teste");
        a.sign_out();
        assert!(Account::load().session.is_none());
    }
}
