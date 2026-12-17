//! What Qobuz and Tidal have in common: what their pages show, the state of those pages, and the
//! source of the player. How each one is spoken to is in `qobuz.rs` and `tidal.rs`.
//!
//! The favourites and what is found stay in memory: the terms of both forbid keeping a copy of the
//! catalogue.

use crate::library::Track;
use crate::source::{Media, MusicSource, TrackId};
use crate::{qobuz, tidal, web};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Service {
    #[default]
    Qobuz,
    Tidal,
}

impl Service {
    pub const ALL: [Service; 2] = [Service::Qobuz, Service::Tidal];

    pub fn name(self) -> &'static str {
        match self {
            Service::Qobuz => "Qobuz",
            Service::Tidal => "Tidal",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum ApiError {
    /// The sign-in was not accepted, and why.
    Refused(&'static str),
    /// The saved session is not accepted any more.
    Expired,
    Offline,
    Unexpected(u16),
    /// The answer was not the one that is described.
    Unreadable,
    Other(String),
}

impl ApiError {
    /// Never includes the request, which may carry a password or a key.
    pub fn message(&self, of: Service) -> String {
        let name = of.name();
        match self {
            ApiError::Refused(why) => (*why).into(),
            ApiError::Expired => {
                format!("O {name} não aceitou a sessão guardada. Saia da conta e entre de novo.")
            }
            ApiError::Offline => {
                format!("Não foi possível falar com o {name}. Confira a conexão com a internet.")
            }
            ApiError::Unexpected(code) => {
                format!("O {name} respondeu com o erro {code}. Tente de novo mais tarde.")
            }
            ApiError::Unreadable => {
                format!("O {name} respondeu em um formato que o sixhz não conhece.")
            }
            ApiError::Other(text) => text.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub artist: String,
    /// Such as `24/96`, for albums above CD quality.
    pub badge: Option<String>,
    pub cover: TrackId,
    /// Its page at the service.
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    pub track: Arc<Track>,
    /// As the service puts it, such as `24 bits / 96 kHz`.
    pub quality: String,
    pub hi_res: bool,
    pub url: Option<String>,
}

/// The favourites, or what a search found.
#[derive(Clone, Debug, Default)]
pub struct Shelf {
    pub albums: Vec<Album>,
    pub songs: Vec<Song>,
    pub artists: Vec<String>,
}

/// Whose account it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Who {
    pub name: String,
    pub plan: Option<String>,
    /// Whether the music plays here. Otherwise the service opens.
    pub plays: bool,
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Only addresses of the service itself are opened or downloaded, whatever an answer says.
pub fn is_of(url: &str, domain: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host == domain
        || ((host.strip_suffix(domain)).is_some_and(|h| h.ends_with('.'))
            && (host.chars()).all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
}

/// A request with what only the service may see: it is not taken elsewhere.
pub fn ask(
    method: &str,
    address: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<(u16, Value), ApiError> {
    let mut all = vec![web::STAY];
    all.extend(headers);
    let (status, bytes) = web::request(method, address, &all, body, 20).ok_or(ApiError::Offline)?;
    let answer = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, answer))
}

const COVER: &str = "stream-cover:";

pub fn cover_id(url: Option<&str>) -> TrackId {
    TrackId::new(format!("{COVER}{}", url.unwrap_or_default()))
}

/// Where the covers of the tracks shown so far are.
static COVERS: LazyLock<Mutex<HashMap<TrackId, TrackId>>> = LazyLock::new(Mutex::default);

pub fn set_cover(track: &TrackId, cover: &TrackId) {
    lock(&COVERS).insert(track.clone(), cover.clone());
}

/// The music of Qobuz and the covers of both.
pub struct Online;

impl MusicSource for Online {
    fn owns(&self, id: &TrackId) -> bool {
        id.is_streamed() || id.as_str().starts_with(COVER)
    }

    fn open(&self, id: &TrackId) -> anyhow::Result<Media> {
        match id.as_str().strip_prefix(qobuz::TRACK) {
            Some(track) => qobuz::open(track),
            None => anyhow::bail!("esta música só toca no app do Tidal"),
        }
    }

    fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
        let known = lock(&COVERS).get(id).cloned();
        let url = known.as_ref().unwrap_or(id).as_str().strip_prefix(COVER)?;
        if !is_of(url, "qobuz.com") && !is_of(url, "tidal.com") {
            return None;
        }
        let (status, bytes) = web::request("GET", url, &[web::STAY], None, 8)?;
        (status == 200).then_some(bytes)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Tab {
    #[default]
    Albums,
    Songs,
    Artists,
}

/// What is typed to sign in.
#[derive(Clone, Default)]
pub struct Form {
    /// The id, and the key, of an application that the service gave to the listener.
    pub app: String,
    pub key: String,
    pub email: String,
    pub password: String,
}

enum Got {
    SignedIn,
    Favorites(Shelf),
    Found(Shelf),
    Album(Album, Vec<Song>),
}

type Work = Receiver<Result<Got, ApiError>>;

/// The page of one service.
#[derive(Default)]
pub struct Desk {
    pub service: Service,
    pub form: Form,
    pub tab: Tab,
    pub favorites: Option<Shelf>,
    pub query: String,
    pub found: Option<Shelf>,
    pub album: Option<(Album, Vec<Song>)>,
    pub error: Option<String>,
    work: Option<Work>,
}

impl Desk {
    pub fn new(service: Service) -> Desk {
        Desk {
            service,
            ..Desk::default()
        }
    }

    /// Whose account is open. None is signed in.
    pub fn who(&self) -> Option<Who> {
        match self.service {
            Service::Qobuz => qobuz::who(),
            Service::Tidal => tidal::who(),
        }
    }

    pub fn busy(&self) -> bool {
        self.work.is_some()
    }

    /// Does one thing at a time, on a thread of its own.
    fn start(&mut self, work: impl FnOnce() -> Result<Got, ApiError> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.error = None;
        self.work = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(work());
        });
    }

    /// Whether what was typed may be sent.
    pub fn ready(&self) -> bool {
        let f = &self.form;
        let typed = |t: &str| !t.trim().is_empty();
        !self.busy()
            && typed(&f.app)
            && (self.service == Service::Tidal || (typed(&f.email) && !f.password.is_empty()))
    }

    /// `open` shows a page of the service, where the listener says yes.
    pub fn sign_in(&mut self, open: impl Fn(&str) + Send + 'static) {
        if !self.ready() {
            return;
        }
        let form = Form {
            app: self.form.app.trim().into(),
            key: self.form.key.trim().into(),
            email: self.form.email.trim().into(),
            // It leaves the page here and is never written anywhere.
            password: std::mem::take(&mut self.form.password),
        };
        let service = self.service;
        self.start(move || {
            match service {
                Service::Qobuz => qobuz::sign_in(&form)?,
                Service::Tidal => tidal::sign_in(&form.app, open)?,
            }
            Ok(Got::SignedIn)
        });
    }

    /// Gives up what is being waited for.
    pub fn cancel(&mut self) {
        if self.service == Service::Tidal {
            tidal::give_up();
        }
        self.work = None;
    }

    /// Forgets the account on this device.
    pub fn sign_out(&mut self) {
        let gone = match self.service {
            Service::Qobuz => qobuz::sign_out(),
            Service::Tidal => tidal::sign_out(),
        };
        *self = Desk::new(self.service);
        if let Err(e) = gone {
            self.error = Some(format!("A sessão não foi apagada do cofre: {e}"));
        }
    }

    pub fn refresh(&mut self) {
        if self.busy() {
            return;
        }
        let service = self.service;
        self.start(move || {
            let shelf = match service {
                Service::Qobuz => qobuz::favorites()?,
                Service::Tidal => tidal::favorites()?,
            };
            Ok(Got::Favorites(shelf))
        });
    }

    /// Looks in the whole catalogue for what was typed. Only of Qobuz.
    pub fn search(&mut self) {
        let query = self.query.trim().to_string();
        if query.is_empty() {
            self.found = None;
        } else if !self.busy() {
            self.start(move || qobuz::search(&query).map(Got::Found));
        }
    }

    pub fn open_album(&mut self, album: &Album) {
        if !self.busy() {
            let album = album.clone();
            self.start(move || {
                let songs = qobuz::album(&album)?;
                Ok(Got::Album(album, songs))
            });
        }
    }

    /// What is on the screen: what was found, or the favourites.
    pub fn shown(&self) -> Option<&Shelf> {
        self.found.as_ref().or(self.favorites.as_ref())
    }

    /// Takes what came. True when something did.
    pub fn update(&mut self) -> bool {
        let Some(rx) = &self.work else { return false };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(ApiError::Unreadable),
        };
        self.work = None;
        match result {
            Ok(Got::SignedIn) => *self = Desk::new(self.service),
            Ok(Got::Favorites(shelf)) => self.favorites = Some(shelf),
            Ok(Got::Found(shelf)) => {
                self.found = Some(shelf);
                self.album = None;
            }
            Ok(Got::Album(album, songs)) => self.album = Some((album, songs)),
            // What was on screen stays there.
            Err(e) => self.error = Some(e.message(self.service)),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_addresses_of_the_service_are_trusted() {
        assert!(is_of("https://www.qobuz.com/album/x", "qobuz.com"));
        assert!(is_of("https://qobuz.com/album/x", "qobuz.com"));
        assert!(is_of("https://resources.tidal.com/a.jpg", "tidal.com"));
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
            assert!(!is_of(url, "qobuz.com"), "{url}");
        }
    }
}
