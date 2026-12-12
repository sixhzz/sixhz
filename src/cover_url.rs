//! Finds a public address of an album's cover for Discord, which only shows images it can fetch.
//!
//! Deezer is asked first, then the Apple Music shop; only the artist and album names are sent.
//! The answers, "no cover" included, are kept so that an album is seldom asked about twice.

use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CACHE: &str = "cover-urls.json";
/// Raised when what is kept changes, so that older answers are asked for again.
const CACHE_VERSION: u32 = 1;
const DEEZER: &str = "https://api.deezer.com/search";
const ITUNES: &str = "https://itunes.apple.com/search";
/// A cover may be added to the services later.
const MISSING_FOR: u64 = 7 * 24 * 3600;
const FAILED_FOR: u64 = 10 * 60;
const TIMEOUT: Duration = Duration::from_secs(5);
/// Discord refuses longer image addresses.
const LONGEST_URL: usize = 256;

/// The album looked for.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub artist: String,
    pub album: String,
    pub title: String,
}

impl Query {
    /// `None` when there is too little to find the album by.
    pub fn new(artist: &str, album: &str, title: &str) -> Option<Query> {
        let (artist, album) = (artist.trim(), album.trim());
        if normal(artist).is_empty() || normal(album).is_empty() || artist == "Artista desconhecido"
        {
            return None;
        }
        Some(Query {
            artist: artist.into(),
            album: album.into(),
            title: title.trim().into(),
        })
    }

    /// The same for every track of an album.
    pub fn key(&self) -> String {
        format!("{}\u{1f}{}", normal(&self.artist), normal(&self.album))
    }

    /// A single is often missed by the album search.
    fn is_single(&self) -> bool {
        normal(&self.album) == normal(&self.title)
    }
}

/// Lower case, without accents, punctuation or extra spaces: "Beyoncé!" is "beyonce".
pub fn normal(text: &str) -> String {
    let folded = crate::library::fold(&text.replace('&', " and "));
    let spaced: String = (folded.chars())
        .filter(|&c| c != '\'')
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Percent-encoding of everything but letters, digits and `-._~`.
pub fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            encoded.push(char::from(b));
        } else {
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    encoded
}

/// A quote in a name would end Deezer's quoted field early.
fn bare(name: &str) -> String {
    name.replace('"', " ")
}

fn deezer_albums(query: &Query) -> String {
    let (artist, album) = (bare(&query.artist), bare(&query.album));
    let search = format!("artist:\"{artist}\" album:\"{album}\"");
    format!("{DEEZER}/album?q={}", encode(&search))
}

fn deezer_tracks(query: &Query) -> String {
    let (artist, title) = (bare(&query.artist), bare(&query.title));
    let search = format!("artist:\"{artist}\" track:\"{title}\"");
    format!("{DEEZER}/track?q={}", encode(&search))
}

fn itunes(query: &Query) -> String {
    let term = encode(&format!("{} {}", query.artist, query.album));
    format!("{ITUNES}?term={term}&entity=album&limit=10&country=BR")
}

/// The service could not be reached or answered with an error.
#[derive(Debug, PartialEq)]
pub struct Unreachable;

/// One album a service knows.
#[derive(Debug, PartialEq)]
struct Candidate {
    artist: String,
    album: String,
    image: String,
}

/// Only addresses Discord can fetch. Deezer gives an empty picture id for albums without one.
fn usable(url: &str) -> Option<String> {
    let fits = url.starts_with("https://") && url.len() <= LONGEST_URL;
    (fits && !url.contains("/cover//")).then(|| url.to_string())
}

fn json(body: &str) -> Result<Value, Unreachable> {
    let value: Value = serde_json::from_str(body).map_err(|_| Unreachable)?;
    // Deezer answers its errors, such as too many questions, with 200.
    match value.get("error") {
        Some(_) => Err(Unreachable),
        None => Ok(value),
    }
}

fn deezer(body: &str, of_tracks: bool) -> Result<Vec<Candidate>, Unreachable> {
    let value = json(body)?;
    let items = value["data"].as_array().ok_or(Unreachable)?;
    let read = |item: &Value| {
        let album = if of_tracks { &item["album"] } else { item };
        let image = [&album["cover_xl"], &album["cover_big"]]
            .into_iter()
            .find_map(|url| usable(url.as_str()?))?;
        Some(Candidate {
            artist: item["artist"]["name"].as_str()?.into(),
            album: album["title"].as_str()?.into(),
            image,
        })
    };
    Ok(items.iter().filter_map(read).collect())
}

fn deezer_album_list(body: &str) -> Result<Vec<Candidate>, Unreachable> {
    deezer(body, false)
}

fn deezer_track_list(body: &str) -> Result<Vec<Candidate>, Unreachable> {
    deezer(body, true)
}

fn itunes_list(body: &str) -> Result<Vec<Candidate>, Unreachable> {
    let value = json(body)?;
    let items = value["results"].as_array().ok_or(Unreachable)?;
    let read = |item: &Value| {
        let small = item["artworkUrl100"].as_str()?;
        Some(Candidate {
            artist: item["artistName"].as_str()?.into(),
            album: item["collectionName"].as_str()?.into(),
            image: usable(&small.replace("100x100bb", "600x600bb"))?,
        })
    };
    Ok(items.iter().filter_map(read).collect())
}

/// Up to the first guest: "A (feat. B)" and "A feat. B" are "A".
fn without_guests(text: &str) -> &str {
    // ASCII lower case keeps the byte positions.
    let lower = text.to_ascii_lowercase();
    let marks = [
        "(feat",
        "[feat",
        " feat.",
        " feat ",
        "(ft.",
        "[ft.",
        " ft. ",
        " featuring ",
    ];
    let cut = marks.iter().filter_map(|m| lower.find(m)).min();
    text[..cut.unwrap_or(text.len())].trim()
}

/// Without the parts in brackets and the shop's " - Single" or " - EP".
fn main_part(text: &str) -> String {
    let (mut kept, mut depth) = (String::new(), 0usize);
    for c in text.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            c if depth == 0 => kept.push(c),
            _ => {}
        }
    }
    let kept = normal(&kept);
    let kept = kept.strip_suffix(" single").unwrap_or(&kept);
    kept.strip_suffix(" ep").unwrap_or(kept).to_string()
}

/// The artist of a result is the one asked for, alone or first of several.
fn same_artist(asked: &str, found: &str) -> bool {
    let asked = normal(asked);
    let first = found.split([',', '&', ';']).next().unwrap_or(found);
    !asked.is_empty() && (normal(found) == asked || normal(without_guests(first)) == asked)
}

/// How well a result's album fits the one asked for: 0 not at all, 3 the same name.
fn album_fit(asked: &str, found: &str) -> u8 {
    if normal(asked) == normal(found) {
        3
    } else if normal(without_guests(asked)) == normal(without_guests(found)) {
        2
    } else if !main_part(asked).is_empty() && main_part(asked) == main_part(found) {
        1
    } else {
        0
    }
}

/// The cover of the result that fits best, the services' order breaking ties.
fn best(query: &Query, found: Vec<Candidate>) -> Option<String> {
    (found.into_iter())
        .filter(|c| same_artist(&query.artist, &c.artist))
        .map(|c| (album_fit(&query.album, &c.album), c.image))
        .filter(|(fit, _)| *fit > 0)
        .rev()
        .max_by_key(|(fit, _)| *fit)
        .map(|(_, image)| image)
}

type Ask<'a> = dyn FnMut(&str) -> Result<String, Unreachable> + 'a;
type Reader = fn(&str) -> Result<Vec<Candidate>, Unreachable>;

/// Deezer's albums, its songs for a single, then the Apple Music shop. `Err` when nothing was
/// found and a service could not be reached.
fn search(query: &Query, ask: &mut Ask) -> Result<Option<String>, Unreachable> {
    let mut tries: Vec<(String, Reader)> = vec![(deezer_albums(query), deezer_album_list)];
    if query.is_single() {
        tries.push((deezer_tracks(query), deezer_track_list));
    }
    tries.push((itunes(query), itunes_list));
    let mut failed = false;
    for (url, read) in tries {
        match ask(&url).and_then(|body| read(&body)) {
            Ok(found) => {
                if let Some(image) = best(query, found) {
                    return Ok(Some(image));
                }
            }
            Err(Unreachable) => failed = true,
        }
    }
    if failed { Err(Unreachable) } else { Ok(None) }
}

fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .timeout_global(Some(TIMEOUT))
        .user_agent(format!("sixhz/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn ask_web(agent: &ureq::Agent, url: &str) -> Result<String, Unreachable> {
    let mut response = agent.get(url).call().map_err(|_| Unreachable)?;
    (response.body_mut().with_config().limit(1 << 20))
        .read_to_string()
        .map_err(|_| Unreachable)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Answer {
    url: Option<String>,
    /// Unix seconds.
    at: u64,
    /// A service could not be reached, so there may be a cover after all.
    #[serde(default)]
    failed: bool,
}

impl Answer {
    fn holds(&self, now: u64) -> bool {
        let age = now.saturating_sub(self.at);
        match (&self.url, self.failed) {
            (Some(_), _) => true,
            (None, true) => age < FAILED_FOR,
            (None, false) => age < MISSING_FOR,
        }
    }
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    version: u32,
    answers: HashMap<String, Answer>,
}

impl Cache {
    pub fn load(dir: &Path) -> Cache {
        let read = std::fs::read(dir.join(CACHE)).ok();
        let cache: Option<Cache> = read.and_then(|b| serde_json::from_slice(&b).ok());
        cache
            .filter(|c| c.version == CACHE_VERSION)
            .unwrap_or_default()
    }

    pub fn save(&mut self, dir: &Path) -> anyhow::Result<()> {
        self.version = CACHE_VERSION;
        let saved = serde_json::to_vec(self)?;
        std::fs::create_dir_all(dir)?;
        crate::store::replace(&dir.join(CACHE), &saved)?;
        Ok(())
    }
}

/// The kept answer while it holds, else a new search, which is then kept.
fn look(query: &Query, cache: &mut Cache, dir: &Path, now: u64, ask: &mut Ask) -> Option<String> {
    let key = query.key();
    if let Some(answer) = cache.answers.get(&key).filter(|a| a.holds(now)) {
        return answer.url.clone();
    }
    let found = search(query, ask);
    let answer = Answer {
        failed: found.is_err(),
        url: found.unwrap_or_default(),
        at: now,
    };
    let url = answer.url.clone();
    cache.answers.insert(key, answer);
    if let Err(e) = cache.save(dir) {
        crate::log::write(&format!("could not keep the cover addresses: {e}"));
    }
    url
}

fn unix_seconds() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}

/// One question at a time; after a run of skipped tracks only the latest one matters.
fn work(queries: &Receiver<Query>, dir: &Path, answer: impl Fn(String, Option<String>)) {
    let mut cache = Cache::load(dir);
    let agent = agent();
    while let Ok(mut query) = queries.recv() {
        while let Ok(newer) = queries.try_recv() {
            query = newer;
        }
        let url = look(&query, &mut cache, dir, unix_seconds(), &mut |url: &str| {
            ask_web(&agent, url)
        });
        answer(query.key(), url);
    }
}

/// Looks for covers on a thread of its own and remembers the last answer.
pub struct Finder {
    to: Sender<Query>,
    from: Receiver<(String, Option<String>)>,
    /// The album being looked for.
    asked: Option<String>,
    known: Option<(String, Option<String>)>,
}

impl Finder {
    pub fn start(dir: PathBuf, ctx: Context) -> Option<Finder> {
        let (to, queries) = mpsc::channel();
        let (answers, from) = mpsc::channel();
        let answer = move |key: String, url: Option<String>| {
            if answers.send((key, url)).is_ok() {
                ctx.request_repaint();
            }
        };
        let spawned = std::thread::Builder::new()
            .name("cover-urls".into())
            .spawn(move || work(&queries, &dir, answer));
        match spawned {
            Ok(_) => Some(Finder::with(to, from)),
            Err(e) => {
                crate::log::write(&format!("could not start looking for covers: {e}"));
                None
            }
        }
    }

    fn with(to: Sender<Query>, from: Receiver<(String, Option<String>)>) -> Finder {
        Finder {
            to,
            from,
            asked: None,
            known: None,
        }
    }

    /// Takes in what the thread found; true when it answers the album last asked about.
    pub fn poll(&mut self) -> bool {
        let mut news = false;
        while let Ok((key, url)) = self.from.try_recv() {
            if self.asked.as_ref() == Some(&key) {
                self.asked = None;
                self.known = Some((key, url));
                news = true;
            }
        }
        news
    }

    /// The address of the cover when known; otherwise it is looked for and [`Finder::poll`]
    /// tells when it is.
    pub fn url(&mut self, query: &Query) -> Option<String> {
        let key = query.key();
        if let Some((known, url)) = &self.known
            && *known == key
        {
            return url.clone();
        }
        if self.asked.as_ref() != Some(&key) {
            self.asked = Some(key);
            // A thread that ended finds nothing more.
            let _ = self.to.send(query.clone());
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of_blue() -> Query {
        Query::new("Miles Davis", "Kind of Blue", "So What").unwrap()
    }

    fn candidate(artist: &str, album: &str, image: &str) -> Candidate {
        Candidate {
            artist: artist.into(),
            album: album.into(),
            image: image.into(),
        }
    }

    const DEEZER_ALBUMS: &str = r#"{"data":[
        {"title":"Kind of Blue (Legacy Edition)","cover_xl":"https://cdn-images.dzcdn.net/images/cover/b/1000x1000.jpg","artist":{"name":"Miles Davis"}},
        {"title":"Kind of Blue","cover_xl":null,"cover_big":"https://cdn-images.dzcdn.net/images/cover/a/500x500.jpg","artist":{"name":"Miles Davis"}},
        {"title":"Kind of Blue","cover_xl":"https://cdn-images.dzcdn.net/images/cover//1000x1000.jpg","artist":{"name":"Miles Davis"}}
    ],"total":3}"#;

    const DEEZER_TRACKS: &str = r#"{"data":[{"title":"Flor","artist":{"name":"Anavitória"},
        "album":{"title":"Flor","cover_xl":"https://cdn-images.dzcdn.net/images/cover/f/1000x1000.jpg"}}]}"#;

    const ITUNES_ALBUMS: &str = r#"{"resultCount":2,"results":[
        {"artistName":"Miles Davis","collectionName":"Kind of Blue","artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/x/100x100bb.jpg"},
        {"artistName":"Miles Davis","collectionName":"Milestones","artworkUrl100":"http://is1.mzstatic.com/image/thumb/y/100x100bb.jpg"}
    ]}"#;

    #[test]
    fn the_questions_are_encoded_into_the_addresses() {
        assert_eq!(encode("a b&c/ã~"), "a%20b%26c%2F%C3%A3~");
        let query = Query::new("Beyoncé", "Lemonade \"Live\"", "Hold Up").unwrap();
        assert_eq!(
            deezer_albums(&query),
            "https://api.deezer.com/search/album?q=artist%3A%22Beyonc%C3%A9%22%20album%3A%22Lemonade%20%20Live%20%22"
        );
        assert_eq!(
            deezer_tracks(&query),
            "https://api.deezer.com/search/track?q=artist%3A%22Beyonc%C3%A9%22%20track%3A%22Hold%20Up%22"
        );
        assert_eq!(
            itunes(&kind_of_blue()),
            "https://itunes.apple.com/search?term=Miles%20Davis%20Kind%20of%20Blue&entity=album&limit=10&country=BR"
        );
    }

    #[test]
    fn an_unknown_artist_or_no_album_is_not_looked_for() {
        assert!(Query::new("Artista desconhecido", "Kind of Blue", "So What").is_none());
        assert!(Query::new("Miles Davis", " ", "So What").is_none());
        assert!(Query::new("?!", "Kind of Blue", "So What").is_none());
        assert_eq!(
            kind_of_blue().key(),
            Query::new("MILES DAVIS", "kind of blue!", "x")
                .unwrap()
                .key()
        );
    }

    #[test]
    fn names_match_without_case_accents_or_punctuation() {
        assert_eq!(normal("  Beyoncé — Lemonade!! "), "beyonce lemonade");
        assert_eq!(normal("Simon & Garfunkel"), "simon and garfunkel");
        assert_eq!(normal("Don’t Stop"), "dont stop");
        let query = Query::new("Anavitória", "N", "x").unwrap();
        let found = vec![candidate("ANAVITORIA", "n.", "https://a/1.jpg")];
        assert_eq!(best(&query, found).as_deref(), Some("https://a/1.jpg"));
    }

    #[test]
    fn the_same_name_wins_over_an_edition_and_guests_are_left_out() {
        let found = vec![
            candidate(
                "Miles Davis",
                "Kind of Blue (Legacy Edition)",
                "https://a/legacy.jpg",
            ),
            candidate("Miles Davis", "Kind Of Blue", "https://a/plain.jpg"),
        ];
        assert_eq!(
            best(&kind_of_blue(), found).as_deref(),
            Some("https://a/plain.jpg")
        );
        let legacy = vec![candidate(
            "Miles Davis",
            "Kind of Blue (Legacy Edition)",
            "https://a/l.jpg",
        )];
        assert_eq!(
            best(&kind_of_blue(), legacy).as_deref(),
            Some("https://a/l.jpg")
        );
        let song = Query::new("Anitta", "Envolver (feat. Justin Quiles)", "Envolver").unwrap();
        let found = vec![candidate(
            "Anitta feat. Justin Quiles",
            "Envolver - Single",
            "https://a/e.jpg",
        )];
        assert_eq!(best(&song, found).as_deref(), Some("https://a/e.jpg"));
        let duo = vec![candidate(
            "Miles Davis & John Coltrane",
            "Kind of Blue",
            "https://a/d.jpg",
        )];
        assert!(best(&kind_of_blue(), duo).is_some(), "first of several");
    }

    #[test]
    fn a_result_of_another_artist_or_album_is_never_used() {
        let found = vec![
            candidate(
                "Miles Davis Tribute Band",
                "Kind of Blue",
                "https://a/1.jpg",
            ),
            candidate("Bill Evans", "Kind of Blue", "https://a/2.jpg"),
            candidate("Miles Davis", "Bitches Brew", "https://a/3.jpg"),
        ];
        assert_eq!(best(&kind_of_blue(), found), None);
    }

    #[test]
    fn deezer_answers_are_read_with_the_biggest_cover() {
        let found = deezer_album_list(DEEZER_ALBUMS).unwrap();
        assert_eq!(found.len(), 2, "an album without a picture is left out");
        assert!(found[0].image.ends_with("/b/1000x1000.jpg"));
        assert_eq!(
            found[1].image,
            "https://cdn-images.dzcdn.net/images/cover/a/500x500.jpg"
        );
        assert_eq!(
            best(&kind_of_blue(), found).as_deref(),
            Some("https://cdn-images.dzcdn.net/images/cover/a/500x500.jpg")
        );
        let tracks = deezer_track_list(DEEZER_TRACKS).unwrap();
        assert_eq!(
            tracks,
            vec![candidate(
                "Anavitória",
                "Flor",
                "https://cdn-images.dzcdn.net/images/cover/f/1000x1000.jpg"
            )]
        );
        let busy = r#"{"error":{"type":"Exception","message":"Quota limit exceeded","code":4}}"#;
        assert_eq!(deezer_album_list(busy), Err(Unreachable));
        assert_eq!(deezer_album_list("<html>"), Err(Unreachable));
        assert_eq!(
            deezer_album_list(r#"{"data":[],"total":0}"#),
            Ok(Vec::new())
        );
    }

    #[test]
    fn apple_answers_are_read_with_a_bigger_picture_and_https_only() {
        let found = itunes_list(ITUNES_ALBUMS).unwrap();
        assert_eq!(
            found,
            vec![candidate(
                "Miles Davis",
                "Kind of Blue",
                "https://is1-ssl.mzstatic.com/image/thumb/x/600x600bb.jpg"
            )]
        );
        assert_eq!(
            itunes_list(r#"{"resultCount":0,"results":[]}"#),
            Ok(Vec::new())
        );
    }

    /// A web that answers from canned bodies and writes down what it was asked.
    fn web<'a>(
        asked: &'a mut Vec<String>,
        answers: &'a [(&'a str, Result<&'a str, Unreachable>)],
    ) -> impl FnMut(&str) -> Result<String, Unreachable> + 'a {
        move |url| {
            asked.push(url.to_string());
            let (_, body) = answers
                .iter()
                .find(|(start, _)| url.starts_with(start))
                .unwrap();
            match body {
                Ok(body) => Ok(body.to_string()),
                Err(Unreachable) => Err(Unreachable),
            }
        }
    }

    const NOTHING: &str = r#"{"data":[],"results":[]}"#;

    #[test]
    fn deezer_is_asked_first_then_its_songs_for_a_single_then_apple() {
        let mut asked = Vec::new();
        let answers = [(DEEZER, Ok(DEEZER_ALBUMS)), (ITUNES, Ok(ITUNES_ALBUMS))];
        let found = search(&kind_of_blue(), &mut web(&mut asked, &answers));
        assert!(found.unwrap().unwrap().contains("dzcdn"));
        assert_eq!(asked.len(), 1);

        let mut asked = Vec::new();
        let answers = [
            ("https://api.deezer.com/search/album", Ok(NOTHING)),
            (DEEZER, Ok(DEEZER_TRACKS)),
            (ITUNES, Ok(NOTHING)),
        ];
        let single = Query::new("Anavitória", "Flor", "Flor").unwrap();
        let found = search(&single, &mut web(&mut asked, &answers));
        assert!(found.unwrap().unwrap().ends_with("/f/1000x1000.jpg"));
        assert!(asked[1].starts_with("https://api.deezer.com/search/track"));

        let mut asked = Vec::new();
        let answers = [(DEEZER, Err(Unreachable)), (ITUNES, Ok(ITUNES_ALBUMS))];
        let found = search(&kind_of_blue(), &mut web(&mut asked, &answers));
        assert!(
            found.unwrap().unwrap().contains("mzstatic"),
            "Apple when Deezer is down"
        );
        assert_eq!(asked.len(), 2, "no song search for an album");
    }

    #[test]
    fn nothing_found_differs_from_a_service_out_of_reach() {
        let mut asked = Vec::new();
        let answers = [(DEEZER, Ok(NOTHING)), (ITUNES, Ok(NOTHING))];
        assert_eq!(
            search(&kind_of_blue(), &mut web(&mut asked, &answers)),
            Ok(None)
        );
        let answers = [(DEEZER, Ok(NOTHING)), (ITUNES, Err(Unreachable))];
        assert_eq!(
            search(&kind_of_blue(), &mut web(&mut asked, &answers)),
            Err(Unreachable)
        );
    }

    #[test]
    fn answers_are_kept_and_asked_again_after_a_week_or_ten_minutes_offline() {
        let dir = crate::decode::tests::temp("cover-urls");
        let _ = std::fs::remove_dir_all(&dir);
        let mut cache = Cache::load(&dir);
        let (t0, mut asked) = (1_700_000_000, Vec::new());
        let missing = [(DEEZER, Ok(NOTHING)), (ITUNES, Ok(NOTHING))];
        let mut ask = web(&mut asked, &missing);
        assert_eq!(look(&kind_of_blue(), &mut cache, &dir, t0, &mut ask), None);
        let mut kept = Cache::load(&dir);
        assert_eq!(kept, cache, "kept on disk");
        assert_eq!(
            look(
                &kind_of_blue(),
                &mut kept,
                &dir,
                t0 + MISSING_FOR - 1,
                &mut ask
            ),
            None
        );
        drop(ask);
        assert_eq!(asked.len(), 2, "not asked again within a week");

        let mut asked = Vec::new();
        let down = [(DEEZER, Err(Unreachable)), (ITUNES, Err(Unreachable))];
        let late = t0 + MISSING_FOR;
        assert_eq!(
            look(
                &kind_of_blue(),
                &mut kept,
                &dir,
                late,
                &mut web(&mut asked, &down)
            ),
            None
        );
        assert_eq!(
            look(
                &kind_of_blue(),
                &mut kept,
                &dir,
                late + FAILED_FOR - 1,
                &mut web(&mut asked, &down)
            ),
            None
        );
        assert_eq!(
            asked.len(),
            2,
            "out of reach: asked again only after ten minutes"
        );

        let mut asked = Vec::new();
        let up = [(DEEZER, Ok(DEEZER_ALBUMS))];
        let later = late + FAILED_FOR;
        let url = look(
            &kind_of_blue(),
            &mut kept,
            &dir,
            later,
            &mut web(&mut asked, &up),
        );
        assert!(url.is_some());
        let mut years = Cache::load(&dir);
        let mut never =
            |_: &str| -> Result<String, Unreachable> { panic!("a found cover is kept") };
        assert_eq!(
            look(
                &kind_of_blue(),
                &mut years,
                &dir,
                later + (1 << 30),
                &mut never
            ),
            url
        );
        std::fs::write(dir.join(CACHE), r#"{"version":0,"answers":{}}"#).unwrap();
        assert_eq!(
            Cache::load(&dir),
            Cache::default(),
            "an older version is dropped"
        );
    }

    #[test]
    fn the_finder_keeps_the_answer_for_the_album_and_asks_once() {
        let (to, queries) = mpsc::channel();
        let (answers, from) = mpsc::channel();
        let mut finder = Finder::with(to, from);
        assert_eq!(finder.url(&kind_of_blue()), None);
        assert_eq!(finder.url(&kind_of_blue()), None);
        assert_eq!(queries.try_iter().count(), 1, "asked once");
        answers
            .send(("other".into(), Some("https://a/other.jpg".into())))
            .unwrap();
        assert!(!finder.poll(), "an answer for another album");
        answers
            .send((kind_of_blue().key(), Some("https://a/k.jpg".into())))
            .unwrap();
        assert!(finder.poll());
        let next_track = Query::new("Miles Davis", "Kind of Blue", "Blue in Green").unwrap();
        assert_eq!(finder.url(&next_track).as_deref(), Some("https://a/k.jpg"));
        assert_eq!(queries.try_iter().count(), 0);
    }
}
