//! Tells Last.fm what was listened to ("scrobbles"), on the PC and on the phone.
//!
//! The listener brings an API key of their own, so none is bundled. What was heard without
//! internet waits in a file. A thread of its own talks to Last.fm; where the account is kept and
//! how the internet is reached is up to each app, see [`Ways`].

use crate::library::Track;
use crate::listens::Listen;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const API: &str = "https://ws.audioscrobbler.com/2.0/";
pub const NEW_KEY: &str = "https://www.last.fm/api/account/create";
const WAITING: &str = "lastfm.json";

/// The rules of Last.fm: what is shorter never counts, and the rest from half of it on, or from
/// this long.
const SHORTEST: f64 = 30.0;
const ENOUGH: f64 = 240.0;
/// How many it takes at once, and how old they may be.
const BATCH: usize = 50;
const OLDEST: u64 = 13 * 86_400;
/// More than anyone hears without internet.
const MOST: usize = 5000;

const RETRY: Duration = Duration::from_secs(60);
/// How often it is asked whether the listener allowed the app, and for how long.
const LOOK: Duration = Duration::from_secs(3);
const ALLOWING: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub key: String,
    pub secret: String,
    /// What Last.fm gives once the listener allowed the app.
    pub session: String,
    pub user: String,
}

/// Posts a form to [`API`]: the status and the answer, none without internet.
type Post = Box<dyn Fn(&str) -> Option<(u16, Vec<u8>)> + Send + Sync>;
type Keep = Box<dyn Fn(Option<&Account>) + Send + Sync>;

/// The parts that are not the same on the PC and on the phone.
pub struct Ways {
    pub post: Post,
    /// Keeps the account where others do not read it, or forgets it.
    pub keep: Keep,
    /// Something to show changed.
    pub news: Box<dyn Fn() + Send + Sync>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Status {
    Off,
    /// Asking Last.fm for the page where the listener allows the app.
    Asking,
    /// The page to open.
    Allow(String),
    Connected(String),
    Failed(String),
}

/// One song as Last.fm wants it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Play {
    at: u64,
    artist: String,
    title: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    album_artist: String,
    #[serde(default)]
    seconds: u64,
}

impl Play {
    fn fields(&self, i: Option<usize>, out: &mut BTreeMap<String, String>) {
        let name = |what: &str| match i {
            Some(i) => format!("{what}[{i}]"),
            None => what.to_string(),
        };
        out.insert(name("artist"), self.artist.clone());
        out.insert(name("track"), self.title.clone());
        if !self.album.is_empty() {
            out.insert(name("album"), self.album.clone());
        }
        if !self.album_artist.is_empty() && self.album_artist != self.artist {
            out.insert(name("albumArtist"), self.album_artist.clone());
        }
        if self.seconds > 0 {
            out.insert(name("duration"), self.seconds.to_string());
        }
        if i.is_some() {
            out.insert(name("timestamp"), self.at.to_string());
        }
    }
}

/// The song of a listen, when it is one that counts.
fn counts(listen: &Listen) -> Option<Play> {
    let enough = listen.length > SHORTEST && listen.heard >= (listen.length / 2.0).min(ENOUGH);
    let named = !listen.artist.trim().is_empty() && !listen.title.trim().is_empty();
    (enough && named).then(|| Play {
        at: listen.at,
        artist: listen.artist.clone(),
        title: listen.title.clone(),
        album: listen.album.clone(),
        album_artist: listen.album_artist.clone(),
        seconds: listen.length as u64,
    })
}

#[derive(Default)]
struct State {
    /// Only in the advanced mode.
    on: bool,
    account: Option<Account>,
    /// A key that the listener just gave, not yet allowed.
    asking: Option<Account>,
    status: Option<Status>,
    waiting: Vec<Play>,
    /// What plays now, until Last.fm was told.
    now: Option<Play>,
    playing: Option<(u64, bool)>,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    ways: Ways,
    file: PathBuf,
}

pub struct LastFm(Arc<Shared>);

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix() -> u64 {
    (SystemTime::now().duration_since(UNIX_EPOCH)).map_or(0, |d| d.as_secs())
}

impl LastFm {
    pub fn start(dir: &Path, account: Option<Account>, on: bool, ways: Ways) -> LastFm {
        let file = dir.join(WAITING);
        let waiting = (std::fs::read(&file).ok())
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                on,
                account: account.filter(|a| !a.session.is_empty()),
                waiting,
                ..State::default()
            }),
            work: Condvar::new(),
            ways,
            file,
        });
        let worker = shared.clone();
        let _ = std::thread::Builder::new()
            .name("lastfm".into())
            .spawn(move || run(&worker));
        LastFm(shared)
    }

    pub fn set_on(&self, on: bool) {
        lock(&self.0).on = on;
        self.0.work.notify_all();
    }

    pub fn status(&self) -> Status {
        let state = lock(&self.0);
        match (&state.status, &state.account) {
            (Some(status), _) => status.clone(),
            (None, Some(account)) => Status::Connected(account.user.clone()),
            (None, None) => Status::Off,
        }
    }

    /// How many songs wait for the internet.
    pub fn waiting(&self) -> usize {
        lock(&self.0).waiting.len()
    }

    /// Asks Last.fm to let the app in with the key of the listener.
    pub fn connect(&self, key: &str, secret: &str) {
        let mut state = lock(&self.0);
        state.asking = Some(Account {
            key: key.trim().to_lowercase(),
            secret: secret.trim().to_lowercase(),
            ..Account::default()
        });
        state.status = Some(Status::Asking);
        self.0.work.notify_all();
    }

    /// Forgets the account, and what was not sent yet.
    pub fn disconnect(&self) {
        let mut state = lock(&self.0);
        (state.account, state.asking, state.status) = (None, None, None);
        state.waiting.clear();
        state.now = None;
        drop(state);
        let _ = std::fs::remove_file(&self.0.file);
        (self.0.ways.keep)(None);
    }

    /// What ended now.
    pub fn played(&self, listens: &[Listen]) {
        let mut state = lock(&self.0);
        if !state.on || state.account.is_none() {
            return;
        }
        let before = state.waiting.len();
        // What the phone sent of its own was told by the phone.
        let own = listens.iter().filter(|l| l.from.is_empty());
        state.waiting.extend(own.filter_map(counts));
        if state.waiting.len() > before {
            let extra = state.waiting.len().saturating_sub(MOST);
            state.waiting.drain(..extra);
            save(&self.0.file, &state.waiting);
            self.0.work.notify_all();
        }
    }

    /// What plays now, called often. `uid` is its place in the queue.
    pub fn playing(&self, track: Option<(&Track, u64)>, playing: bool) {
        let mut state = lock(&self.0);
        let told = track.map(|(_, uid)| (uid, playing));
        if state.playing == told || !state.on || state.account.is_none() {
            return;
        }
        state.playing = told;
        state.now = (track.filter(|_| playing)).map(|(t, _)| Play {
            at: 0,
            artist: t.artist.clone(),
            title: t.title.clone(),
            album: t.album.clone(),
            album_artist: t.album_artist.clone(),
            seconds: t.seconds as u64,
        });
        if state.now.is_some() {
            self.0.work.notify_all();
        }
    }
}

impl Drop for LastFm {
    fn drop(&mut self) {
        lock(&self.0).stop = true;
        self.0.work.notify_all();
    }
}

fn save(file: &Path, waiting: &[Play]) {
    let text = serde_json::to_vec(waiting).unwrap_or_default();
    if let Err(e) = crate::files::replace(file, &text) {
        crate::log::write(&format!("could not keep the scrobbles: {e}"));
    }
}

/// What to do next.
enum Job {
    Ask(Account),
    Now(Account, Play),
    Send(Account, Vec<Play>),
}

fn run(shared: &Shared) {
    // After a failure nothing is sent for a while.
    let mut rest: Option<Instant> = None;
    loop {
        let job = {
            let mut state = lock(shared);
            loop {
                if state.stop {
                    return;
                }
                if let Some(account) = state.asking.take() {
                    break Job::Ask(account);
                }
                let left = rest.map(|t| t.saturating_duration_since(Instant::now()));
                let resting = left.is_some_and(|l| !l.is_zero());
                let account = state.account.clone().filter(|_| state.on && !resting);
                if let Some(account) = account {
                    if let Some(now) = state.now.take() {
                        break Job::Now(account, now);
                    }
                    if !state.waiting.is_empty() {
                        let n = state.waiting.len().min(BATCH);
                        break Job::Send(account, state.waiting[..n].to_vec());
                    }
                }
                let wait = left.filter(|l| !l.is_zero() && !state.waiting.is_empty());
                state = match wait {
                    Some(left) => {
                        let woken = shared.work.wait_timeout(state, left);
                        woken.unwrap_or_else(|e| e.into_inner()).0
                    }
                    None => (shared.work.wait(state)).unwrap_or_else(|e| e.into_inner()),
                };
            }
        };
        match job {
            Job::Ask(account) => ask(shared, account),
            Job::Now(account, play) => {
                let mut fields = BTreeMap::new();
                play.fields(None, &mut fields);
                // It is only for show: never tried again.
                if let Err(Refused::Session) =
                    call(shared, &account, "track.updateNowPlaying", fields)
                {
                    expired(shared, &account);
                }
            }
            Job::Send(account, plays) => {
                rest = None;
                let oldest = unix().saturating_sub(OLDEST);
                let mut fields = BTreeMap::new();
                let fresh = plays.iter().filter(|p| p.at >= oldest);
                for (i, play) in fresh.enumerate() {
                    play.fields(Some(i), &mut fields);
                }
                let sent = match fields.is_empty() {
                    true => Ok(Value::Null),
                    false => call(shared, &account, "track.scrobble", fields),
                };
                match sent {
                    Ok(_) | Err(Refused::Never) => {
                        let mut state = lock(shared);
                        state.waiting.retain(|p| !plays.contains(p));
                        save(&shared.file, &state.waiting);
                    }
                    Err(Refused::Later) => rest = Some(Instant::now() + RETRY),
                    Err(Refused::Session) => expired(shared, &account),
                    Err(Refused::Key(text)) => {
                        let mut state = lock(shared);
                        state.account = None;
                        state.status = Some(Status::Failed(text));
                    }
                }
                (shared.ways.news)();
            }
        }
    }
}

/// The listener took the app away on the site of Last.fm. What waits is kept for the next account.
fn expired(shared: &Shared, account: &Account) {
    let mut state = lock(shared);
    if state.account.as_ref() == Some(account) {
        state.account = None;
        let text = "O Last.fm desconectou o sixhz. Conecte de novo.";
        state.status = Some(Status::Failed(text.into()));
        drop(state);
        (shared.ways.news)();
    }
}

/// Gets the page where the listener allows the app, then waits for them to do it.
fn ask(shared: &Shared, mut account: Account) {
    let say = |status: Option<Status>| {
        let mut state = lock(shared);
        // Another key, or none, was chosen meanwhile.
        let same = state.asking.is_none() && state.status.is_some() && !state.stop;
        if same {
            state.status = status;
        }
        drop(state);
        (shared.ways.news)();
        same
    };
    let failed = |why| {
        let text = match why {
            Refused::Key(text) => text,
            Refused::Later => "Sem resposta do Last.fm. Confira a internet e tente de novo.".into(),
            _ => "O Last.fm recusou o pedido. Tente de novo.".into(),
        };
        say(Some(Status::Failed(text)));
    };
    let token = match call(shared, &account, "auth.getToken", BTreeMap::new()) {
        Ok(answer) => answer["token"].as_str().unwrap_or_default().to_string(),
        Err(why) => return failed(why),
    };
    let page = format!(
        "https://www.last.fm/api/auth/?api_key={}&token={token}",
        account.key
    );
    if !say(Some(Status::Allow(page))) {
        return;
    }
    let since = Instant::now();
    while since.elapsed() < ALLOWING {
        {
            let state = lock(shared);
            if state.stop || state.asking.is_some() || state.status.is_none() {
                return;
            }
            drop(shared.work.wait_timeout(state, LOOK));
        }
        let fields = BTreeMap::from([("token".to_string(), token.clone())]);
        match call(shared, &account, "auth.getSession", fields) {
            Ok(answer) => {
                let session = &answer["session"];
                account.session = session["key"].as_str().unwrap_or_default().into();
                account.user = session["name"].as_str().unwrap_or_default().into();
                if account.session.is_empty() {
                    return failed(Refused::Never);
                }
                if say(None) {
                    lock(shared).account = Some(account.clone());
                    (shared.ways.keep)(Some(&account));
                    (shared.ways.news)();
                }
                return;
            }
            // Not allowed yet.
            Err(Refused::Never | Refused::Later) => {}
            Err(why) => return failed(why),
        }
    }
    say(Some(Status::Failed(
        "O Last.fm não recebeu a permissão a tempo. Tente de novo.".into(),
    )));
}

#[derive(Debug)]
enum Refused {
    /// No internet, or Last.fm is busy.
    Later,
    /// The listener has to allow the app again.
    Session,
    /// The key or its secret is wrong.
    Key(String),
    /// It would be refused again.
    Never,
}

/// The signature that proves the secret: every field by name, then the secret, through MD5.
fn sign(fields: &BTreeMap<String, String>, secret: &str) -> String {
    let mut text = String::new();
    for (name, value) in fields {
        text.push_str(name);
        text.push_str(value);
    }
    text.push_str(secret);
    format!("{:x}", md5::compute(text))
}

fn call(
    shared: &Shared,
    account: &Account,
    method: &str,
    mut fields: BTreeMap<String, String>,
) -> Result<Value, Refused> {
    fields.insert("method".into(), method.into());
    fields.insert("api_key".into(), account.key.clone());
    if !account.session.is_empty() {
        fields.insert("sk".into(), account.session.clone());
    }
    let signature = sign(&fields, &account.secret);
    fields.insert("api_sig".into(), signature);
    fields.insert("format".into(), "json".into());
    let form: Vec<String> = (fields.iter())
        .map(|(name, value)| format!("{}={}", crate::web::escape(name), crate::web::escape(value)))
        .collect();
    let Some((status, answer)) = (shared.ways.post)(&form.join("&")) else {
        return Err(Refused::Later);
    };
    let answer: Value = serde_json::from_slice(&answer).unwrap_or_default();
    match answer["error"].as_i64() {
        None if status == 200 => Ok(answer),
        None if status == 429 || status >= 500 => Err(Refused::Later),
        Some(8 | 11 | 16 | 29) => Err(Refused::Later),
        Some(9) => Err(Refused::Session),
        Some(4 | 10 | 26) => Err(Refused::Key(
            "O Last.fm não reconhece essa API key. Confira e tente de novo.".into(),
        )),
        Some(13) => Err(Refused::Key(
            "O segredo não é o dessa API key. Confira e tente de novo.".into(),
        )),
        _ => Err(Refused::Never),
    }
}

/// What both are: 32 digits from 0 to f.
pub fn valid(text: &str) -> bool {
    let text = text.trim();
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::temp;
    use std::sync::mpsc;

    fn listen(title: &str, length: f64, heard: f64) -> Listen {
        Listen {
            at: unix() - 100,
            heard,
            length,
            title: title.into(),
            artist: "Elis & Tom".into(),
            album: "Elis".into(),
            album_artist: "Elis".into(),
            ..Listen::default()
        }
    }

    #[test]
    fn what_counts_follows_the_rules() {
        let is = |length, heard| counts(&listen("Águas", length, heard)).is_some();
        assert!(is(200.0, 100.0) && is(1200.0, 240.0) && is(31.0, 16.0));
        assert!(!is(200.0, 99.0) && !is(30.0, 30.0));
        assert!(
            counts(&Listen {
                artist: " ".into(),
                ..listen("A", 200.0, 200.0)
            })
            .is_none()
        );
    }

    #[test]
    fn the_signature_is_the_one_of_the_documentation() {
        let fields = [
            ("method", "auth.getSession"),
            ("api_key", "xxxxxxxx"),
            ("token", "yyyyyy"),
        ];
        let fields = fields.map(|(a, b)| (a.to_string(), b.to_string())).into();
        let plain = "api_keyxxxxxxxxmethodauth.getSessiontokenyyyyyyilovecher";
        assert_eq!(
            sign(&fields, "ilovecher"),
            format!("{:x}", md5::compute(plain))
        );
        assert!(valid(" 0123456789abcdef0123456789ABCDEF ") && !valid("0123"));
    }

    #[test]
    fn it_connects_and_keeps_what_has_no_internet() {
        let dir = temp("lastfm");
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, forms) = mpsc::channel::<String>();
        let (kept_tx, kept) = mpsc::channel();
        // Not allowed at first, then allowed; the first scrobble finds no internet.
        let looks = Mutex::new(0);
        let post = move |form: &str| {
            tx.send(form.to_string()).unwrap();
            let ok = |text: &str| Some((200, text.as_bytes().to_vec()));
            if form.contains("auth.getToken") {
                return ok(r#"{"token":"abc"}"#);
            }
            let mut n = looks.lock().unwrap();
            *n += 1;
            if form.contains("auth.getSession") {
                return match *n {
                    1 => Some((403, br#"{"error":14,"message":"x"}"#.to_vec())),
                    _ => ok(r#"{"session":{"name":"ana","key":"s1"}}"#),
                };
            }
            match form.contains("updateNowPlaying") {
                true => ok("{}"),
                false => None,
            }
        };
        let ways = Ways {
            post: Box::new(post),
            keep: Box::new(move |a| kept_tx.send(a.cloned()).unwrap()),
            news: Box::new(|| {}),
        };
        let fm = LastFm::start(&dir, None, true, ways);
        assert_eq!(fm.status(), Status::Off);
        fm.played(&[listen("antes", 200.0, 200.0)]);
        assert_eq!(fm.waiting(), 0);
        fm.connect("KEY", "secret");
        let wait = Duration::from_secs(20);
        assert!(forms.recv_timeout(wait).unwrap().contains("api_key=key"));
        let account = kept.recv_timeout(wait).unwrap().unwrap();
        assert_eq!((&*account.user, &*account.session), ("ana", "s1"));
        assert_eq!(fm.status(), Status::Connected("ana".into()));
        fm.playing(
            Some((
                &Track {
                    title: "Sol".into(),
                    ..Track::default()
                },
                1,
            )),
            true,
        );
        fm.played(&[listen("Águas", 200.0, 200.0), listen("curta", 200.0, 5.0)]);
        let last = loop {
            let form = forms.recv_timeout(wait).unwrap();
            if form.contains("track.scrobble") {
                break form;
            }
        };
        assert!(last.contains("track%5B0%5D=%C3%81guas") && last.contains("sk=s1"));
        assert!(last.contains("artist%5B0%5D=Elis%20%26%20Tom") && !last.contains("curta"));
        // It is still there for the next time the app opens.
        drop(fm);
        let quiet = Ways {
            post: Box::new(|_| Some((200, br#"{"scrobbles":{}}"#.to_vec()))),
            keep: Box::new(|_| {}),
            news: Box::new(|| {}),
        };
        let fm = LastFm::start(&dir, Some(account), true, quiet);
        let since = Instant::now();
        while fm.waiting() > 0 || std::fs::read_to_string(dir.join(WAITING)).unwrap() != "[]" {
            assert!(since.elapsed() < wait);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
