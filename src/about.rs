//! What the internet knows about an artist or an album: the beginning of the Wikipedia article,
//! who did what on the record from MusicBrainz, and reviews from CritiqueBrainz. Only asked when
//! the listener turned it on, only for the page that is open, and kept on disk so that each is
//! asked about rarely. The PC and the phone are built from this file.

use crate::library::{Album, Artist};
use crate::web::escape;
use crate::widgets::*;
use eframe::egui::{Context, Label, RichText, Ui};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FOLDER: &str = "about";
/// Raised when what is kept changes, so that older answers are asked for again.
const VERSION: u32 = 1;
const DAY: u64 = 24 * 3600;
/// How long an answer counts, and how long nothing found does.
const GOOD: u64 = 60 * DAY;
const EMPTY: u64 = 14 * DAY;
/// MusicBrainz takes one question a second.
const BETWEEN: Duration = Duration::from_millis(1100);
/// A page only leafed past asks nothing.
const CALM: Duration = Duration::from_millis(500);
/// Releases of an album looked through for one that says who played.
const RELEASES: usize = 3;
const BRAINZ: &str = "https://musicbrainz.org/ws/2";

/// What every place that is asked gets, for the listener who decides.
pub const PRIVACY: &str = "O nome do artista e o do álbum vão para o MusicBrainz, a Wikipédia e o \
                           CritiqueBrainz quando você abre a página deles. Nada mais é enviado.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    Artist(String),
    Album {
        title: String,
        artist: String,
        tracks: usize,
    },
}

impl Subject {
    pub fn artist(artist: &Artist) -> Subject {
        Subject::Artist(artist.name.clone())
    }

    pub fn album(album: &Album) -> Subject {
        Subject::Album {
            title: album.title.clone(),
            artist: album.artist.clone(),
            tracks: album.tracks.len(),
        }
    }

    fn file(&self) -> String {
        let text = format!("{self:?}").to_lowercase();
        format!("{:x}.json", md5::compute(text))
    }
}

/// The beginning of an article.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Article {
    pub text: String,
    pub link: String,
    /// Not in the language of the app.
    pub english: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub text: String,
    pub by: String,
    /// Out of five.
    pub stars: Option<f32>,
    pub link: String,
    pub license: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub article: Option<Article>,
    /// What was done, and who did it.
    pub credits: Vec<(String, Vec<String>)>,
    pub label: String,
    pub reviews: Vec<Review>,
    /// The page the credits come from.
    pub link: String,
}

impl Facts {
    fn is_empty(&self) -> bool {
        self.article.is_none() && self.credits.is_empty() && self.reviews.is_empty()
    }
}

/// A place did not answer, so there may be something after all.
#[derive(Debug, PartialEq)]
pub struct Unreachable;

#[derive(Serialize, Deserialize)]
struct Kept {
    version: u32,
    asked: u64,
    facts: Facts,
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

fn kept(path: &Path, now: u64) -> Option<Facts> {
    let kept: Kept = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let good = if kept.facts.is_empty() { EMPTY } else { GOOD };
    (kept.version == VERSION && now.saturating_sub(kept.asked) < good).then_some(kept.facts)
}

fn keep(path: &Path, facts: &Facts, now: u64) {
    let kept = Kept {
        version: VERSION,
        asked: now,
        facts: facts.clone(),
    };
    let save = || -> anyhow::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(path))?;
        crate::files::replace(path, &serde_json::to_vec(&kept)?)?;
        Ok(())
    };
    if let Err(e) = save() {
        crate::log::write(&format!("could not keep what was found: {e}"));
    }
}

/// Puts an answer where the pages find it.
#[cfg(test)]
pub fn plant(dir: &Path, subject: &Subject, facts: &Facts) {
    keep(&dir.join(FOLDER).join(subject.file()), facts, now());
}

type Get<'a> = dyn Fn(&str) -> Option<(u16, Vec<u8>)> + 'a;

/// Asks the places, one question after the other.
struct Asker<'a> {
    /// The status and the answer of an address, None when nothing answered.
    get: &'a Get<'a>,
    /// Waits before a question to MusicBrainz, longer after it refused one so many times.
    wait: &'a dyn Fn(u32),
}

impl Asker<'_> {
    fn read(&self, address: &str) -> Result<Value, Unreachable> {
        match (self.get)(address) {
            Some((200, body)) => serde_json::from_slice(&body).map_err(|_| Unreachable),
            Some((404, _)) => Ok(Value::Null),
            _ => Err(Unreachable),
        }
    }

    /// MusicBrainz answers 503 to anyone when it has too much to do.
    fn brainz(&self, path: &str) -> Result<Value, Unreachable> {
        for refused in 0..4 {
            (self.wait)(refused);
            match (self.get)(&format!("{BRAINZ}/{path}&fmt=json")) {
                Some((200, body)) => {
                    return serde_json::from_slice(&body).map_err(|_| Unreachable);
                }
                Some((404, _)) => return Ok(Value::Null),
                Some((503 | 429, _)) => {}
                _ => return Err(Unreachable),
            }
        }
        Err(Unreachable)
    }

    fn find(&self, subject: &Subject) -> Result<Facts, Unreachable> {
        match subject {
            Subject::Artist(name) => self.artist(name),
            Subject::Album {
                title,
                artist,
                tracks,
            } => self.album(title, artist, *tracks),
        }
    }

    fn artist(&self, name: &str) -> Result<Facts, Unreachable> {
        let mut facts = Facts::default();
        if folded(name).is_empty() || is_nobody(name) {
            return Ok(facts);
        }
        let query = escape(&format!("artist:{0} OR alias:{0}", quoted(name)));
        let found = self.brainz(&format!("artist/?query={query}&limit=5"))?;
        let Some(id) = list(&found["artists"])
            .find(|a| is_called(a, name))
            .map(id_of)
        else {
            return Ok(facts);
        };
        let about = self.brainz(&format!("artist/{id}?inc=url-rels"))?;
        facts.link = format!("https://musicbrainz.org/artist/{id}");
        facts.article = self.article(&about)?;
        Ok(facts)
    }

    fn album(&self, title: &str, artist: &str, tracks: usize) -> Result<Facts, Unreachable> {
        let mut facts = Facts::default();
        if folded(title).is_empty() || is_nobody(artist) {
            return Ok(facts);
        }
        let Some(id) = self.group(title, artist)? else {
            return Ok(facts);
        };
        facts.link = format!("https://musicbrainz.org/release-group/{id}");
        let about = self.brainz(&format!("release-group/{id}?inc=url-rels"))?;
        facts.article = self.article(&about)?;
        let query = format!("release?release-group={id}&inc=media&limit=50");
        let releases = self.brainz(&query)?;
        let mut releases: Vec<_> = list(&releases["releases"]).collect();
        // The one with as many tracks is most likely the one that is here.
        releases.sort_by_key(|r| {
            let count = |m: &Value| m["track-count"].as_u64().unwrap_or(0);
            let there: u64 = list(&r["media"]).map(count).sum();
            there.abs_diff(tracks as u64)
        });
        for release in releases.into_iter().take(RELEASES) {
            let parts = "artist-rels+labels+recordings+recording-level-rels+work-rels\
                         +work-level-rels";
            let path = format!("release/{}?inc={parts}", id_of(release));
            let release = self.brainz(&path)?;
            if facts.label.is_empty() {
                let label = list(&release["label-info"]).next();
                facts.label = label.map_or(String::new(), |l| text(&l["label"]["name"]));
            }
            facts.credits = credits(&release);
            if !facts.credits.is_empty() {
                break;
            }
        }
        let address = format!(
            "https://critiquebrainz.org/ws/1/review/?release_group={id}&limit=5&sort=popularity"
        );
        // The least of the three: without it the rest is still worth showing.
        facts.reviews = self.read(&address).map_or(Vec::new(), |r| reviews(&r));
        Ok(facts)
    }

    /// The album itself, whatever its edition is called here.
    fn group(&self, title: &str, artist: &str) -> Result<Option<String>, Unreachable> {
        let mut titles = vec![title];
        titles.extend(Some(without_edition(title)).filter(|t| *t != title));
        for title in titles {
            let query = format!(
                "releasegroup:{} AND artist:{}",
                quoted(title),
                quoted(artist)
            );
            let path = format!("release-group/?query={}&limit=8", escape(&query));
            let found = self.brainz(&path)?;
            let here = folded(artist);
            let fits = |g: &&Value| {
                let mut names = list(&g["artist-credit"]).map(|c| folded(&text(&c["name"])));
                let by = names.any(|name| !name.is_empty() && here.contains(&name));
                by && folded(&text(&g["title"])) == folded(title)
            };
            let all: Vec<_> = list(&found["release-groups"]).filter(fits).collect();
            // A single often has the name of its album.
            let album = all.iter().find(|g| g["primary-type"] == "Album");
            if let Some(group) = album.or(all.first()) {
                return Ok(Some(id_of(group)));
            }
        }
        Ok(None)
    }

    /// The article that the Wikidata page of an entry leads to, in Portuguese if there is one.
    fn article(&self, entry: &Value) -> Result<Option<Article>, Unreachable> {
        let page = list(&entry["relations"]).find(|r| r["type"] == "wikidata");
        let page = page.map_or(String::new(), |r| text(&r["url"]["resource"]));
        let item = page.rsplit('/').next().unwrap_or_default();
        let number = item.strip_prefix('Q').unwrap_or_default();
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        let sites = self.read(&format!(
            "https://www.wikidata.org/w/api.php?action=wbgetentities&ids={item}&props=sitelinks\
             &sitefilter=ptwiki%7Cenwiki&format=json"
        ))?;
        let sites = &sites["entities"][item]["sitelinks"];
        for (site, host) in [("ptwiki", "pt"), ("enwiki", "en")] {
            let name = text(&sites[site]["title"]);
            if name.is_empty() {
                continue;
            }
            let found = self.read(&format!(
                "https://{host}.wikipedia.org/w/api.php?action=query&prop=extracts%7Cinfo\
                 &inprop=url&exintro=1&explaintext=1&redirects=1&format=json&formatversion=2\
                 &titles={}",
                escape(&name)
            ))?;
            let page = &found["query"]["pages"][0];
            let (about, link) = (text(&page["extract"]), text(&page["canonicalurl"]));
            if !about.trim().is_empty() && is_safe(&link) {
                return Ok(Some(Article {
                    text: about.trim().to_string(),
                    link,
                    english: host == "en",
                }));
            }
        }
        Ok(None)
    }
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// The id of an entry, as it can go in an address.
fn id_of(entry: &Value) -> String {
    let id = entry["id"].as_str().unwrap_or_default();
    let fits = |c: &char| c.is_ascii_hexdigit() || *c == '-';
    id.chars().filter(fits).collect()
}

fn is_safe(link: &str) -> bool {
    link.starts_with("https://")
}

/// A name as one phrase of a search.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace(['"', '\\'], " "))
}

/// Only its letters and digits, for comparing names written in different ways.
fn folded(name: &str) -> String {
    let lower = name.to_lowercase();
    lower.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn is_nobody(artist: &str) -> bool {
    let nobody = [
        "artistadesconhecido",
        "unknownartist",
        "váriosartistas",
        "variousartists",
        "vários",
        "various",
    ];
    nobody.contains(&folded(artist).as_str())
}

fn is_called(artist: &Value, name: &str) -> bool {
    let aliases = list(&artist["aliases"]).map(|a| text(&a["name"]));
    let mut names = std::iter::once(text(&artist["name"])).chain(aliases);
    names.any(|n| folded(&n) == folded(name))
}

/// "Kind of Blue (Legacy Edition)" without its end.
fn without_edition(title: &str) -> &str {
    let end = title.trim_end();
    for (open, close) in [('(', ')'), ('[', ']')] {
        if end.ends_with(close)
            && let Some(at) = end.rfind(open)
            && at > 0
        {
            return end[..at].trim_end();
        }
    }
    end
}

/// What people did, in the order it is shown, and the words for it.
const WORK: [(&[&str], &str); 13] = [
    (&["vocal"], "Voz"),
    (&["instrument"], ""),
    (&["performer", "performing orchestra"], "Interpretação"),
    (&["conductor"], "Regência"),
    (&["composer", "writer"], "Composição"),
    (&["lyricist"], "Letra"),
    (
        &["arranger", "instrument arranger", "vocal arranger"],
        "Arranjo",
    ),
    (&["producer"], "Produção"),
    (&["engineer", "audio", "sound", "recording"], "Gravação"),
    (&["mix"], "Mixagem"),
    (&["mastering"], "Masterização"),
    (&["photography"], "Fotografia"),
    (
        &["design", "graphic design", "art direction", "illustration"],
        "Arte da capa",
    ),
];

const INSTRUMENTS: [(&str, &str); 34] = [
    ("acoustic guitar", "Violão"),
    ("classical guitar", "Violão"),
    ("electric guitar", "Guitarra"),
    ("guitar", "Guitarra"),
    ("guitars", "Guitarra"),
    ("bass guitar", "Baixo"),
    ("electric bass guitar", "Baixo"),
    ("bass", "Baixo"),
    ("double bass", "Contrabaixo"),
    ("piano", "Piano"),
    ("electric piano", "Piano elétrico"),
    ("keyboard", "Teclado"),
    ("organ", "Órgão"),
    ("Hammond organ", "Órgão"),
    ("synthesizer", "Sintetizador"),
    ("drums (drum set)", "Bateria"),
    ("drums", "Bateria"),
    ("percussion", "Percussão"),
    ("trumpet", "Trompete"),
    ("trombone", "Trombone"),
    ("saxophone", "Saxofone"),
    ("alto saxophone", "Sax alto"),
    ("tenor saxophone", "Sax tenor"),
    ("soprano saxophone", "Sax soprano"),
    ("baritone saxophone", "Sax barítono"),
    ("flute", "Flauta"),
    ("clarinet", "Clarinete"),
    ("violin", "Violino"),
    ("viola", "Viola de arco"),
    ("cello", "Violoncelo"),
    ("harmonica", "Gaita"),
    ("accordion", "Acordeão"),
    ("cavaquinho", "Cavaquinho"),
    ("harp", "Harpa"),
];

/// One kind of work: its place in [`WORK`], the words for it, and the people with how often.
type Done = (usize, String, Vec<(String, usize)>);

/// Who did what on a release, from what is said of it, of its recordings and of their works.
fn credits(release: &Value) -> Vec<(String, Vec<String>)> {
    let mut relations: Vec<&Value> = list(&release["relations"]).collect();
    for track in list(&release["media"]).flat_map(|m| list(&m["tracks"])) {
        for relation in list(&track["recording"]["relations"]) {
            relations.push(relation);
            relations.extend(list(&relation["work"]["relations"]));
        }
    }
    let mut all: Vec<Done> = Vec::new();
    for relation in relations {
        let (kind, name) = (text(&relation["type"]), text(&relation["artist"]["name"]));
        let place = (WORK.iter()).position(|(kinds, _)| kinds.contains(&kind.as_str()));
        let Some(place) = place.filter(|_| !name.is_empty()) else {
            continue;
        };
        let mut words = vec![WORK[place].1.to_string()];
        if kind == "instrument" {
            words = list(&relation["attributes"])
                .map(text)
                .filter(|a| !["guest", "solo", "additional"].contains(&a.as_str()))
                .map(|a| {
                    let known = INSTRUMENTS.iter().find(|i| i.0 == a);
                    known.map_or(a, |i| i.1.to_string())
                })
                .collect();
        }
        for word in words {
            let at = all.iter().position(|d| d.0 == place && d.1 == word);
            let at = at.unwrap_or_else(|| {
                all.push((place, word, Vec::new()));
                all.len() - 1
            });
            let people = &mut all[at].2;
            match people.iter_mut().find(|p| p.0 == name) {
                Some(person) => person.1 += 1,
                None => people.push((name.clone(), 1)),
            }
        }
    }
    // Stable, so what comes first on the record stays first.
    all.sort_by_key(|d| d.0);
    let names = |mut people: Vec<(String, usize)>| {
        people.sort_by_key(|p| std::cmp::Reverse(p.1));
        people.into_iter().map(|p| p.0).collect()
    };
    all.into_iter()
        .map(|(_, word, people)| (word, names(people)))
        .collect()
}

fn reviews(answer: &Value) -> Vec<Review> {
    let read = |r: &Value| {
        let last = &r["last_revision"];
        let words = text(&last["text"]);
        (!words.trim().is_empty()).then(|| Review {
            text: without_marks(words.trim()),
            by: text(&r["user"]["display_name"]),
            stars: last["rating"].as_f64().map(|s| s as f32),
            link: format!("https://critiquebrainz.org/review/{}", id_of(r)),
            license: text(&r["license_id"]),
        })
    };
    list(&answer["reviews"]).filter_map(read).collect()
}

/// Reviews come in Markdown, of which only the emphasis is common.
fn without_marks(words: &str) -> String {
    words.replace("\r\n", "\n").replace('*', "")
}

/// What there is to show.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Looking,
    Found(Arc<Facts>),
    Failed,
}

/// When MusicBrainz was last asked, by any page.
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

/// Waits until MusicBrainz may be asked again.
fn pause(refused: u32) {
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    let between = BETWEEN + Duration::from_secs(2) * refused.pow(2);
    if let Some(left) = last.and_then(|l| between.checked_sub(l.elapsed())) {
        std::thread::sleep(left);
    }
    *last = Some(Instant::now());
}

/// What was found about the page that is open.
#[derive(Default)]
pub struct Lookup {
    subject: Option<Subject>,
    state: State,
    job: Option<Receiver<State>>,
    /// Tells the thread that looks that nobody waits any more.
    stop: Arc<AtomicBool>,
    /// The whole article, and the reviews that are open.
    whole: bool,
    open: Vec<usize>,
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Lookup {
    #[cfg(test)]
    pub fn is_there(&self) -> bool {
        matches!(self.state, State::Found(_))
    }

    /// Looks for this, unless it is what is there already.
    pub fn follow(&mut self, ctx: &Context, dir: &Path, subject: Subject) {
        if self.subject.as_ref() != Some(&subject) {
            let path = dir.join(FOLDER).join(subject.file());
            *self = Lookup::default();
            self.start(ctx, path, &subject);
            self.subject = Some(subject);
        }
        if let Some(job) = &self.job {
            match job.try_recv() {
                Ok(state) => (self.state, self.job) = (state, None),
                Err(TryRecvError::Disconnected) => (self.state, self.job) = (State::Failed, None),
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    fn start(&mut self, ctx: &Context, path: PathBuf, subject: &Subject) {
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        let (ctx, subject, stop) = (ctx.clone(), subject.clone(), self.stop.clone());
        std::thread::spawn(move || {
            let state = match kept(&path, now()) {
                Some(facts) => State::Found(facts.into()),
                None => {
                    std::thread::sleep(CALM);
                    look(&subject, &path, &stop)
                }
            };
            let _ = tx.send(state);
            ctx.request_repaint();
        });
    }

    /// The part of the page with it. `button` draws one and says whether it was used. Gives the
    /// link that the listener wants to open.
    pub fn show(&mut self, ui: &mut Ui, button: fn(&mut Ui, &str) -> bool) -> Option<String> {
        let facts = match &self.state {
            State::Looking => {
                muted(ui, "Procurando na internet…");
                return None;
            }
            State::Failed => {
                muted(ui, "Não deu para consultar agora. Veja se há internet.");
                if button(ui, "Tentar de novo") {
                    *self = Lookup::default();
                }
                return None;
            }
            State::Found(facts) => facts.clone(),
        };
        if facts.is_empty() {
            muted(ui, "Nada encontrado no MusicBrainz nem na Wikipédia.");
            return None;
        }
        let mut link = None;
        if let Some(article) = &facts.article {
            let short = shortened(&article.text, 420).filter(|_| !self.whole);
            let words = short.as_ref().unwrap_or(&article.text);
            ui.add(Label::new(RichText::new(words).size(15.0)).wrap());
            ui.add_space(6.0);
            muted(
                ui,
                match article.english {
                    true => "Da Wikipédia em inglês, CC BY-SA 4.0",
                    false => "Da Wikipédia, CC BY-SA 4.0",
                },
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if short.is_some() && button(ui, "Ler mais") {
                    self.whole = true;
                }
                if button(ui, "Abrir na Wikipédia") {
                    link = Some(article.link.clone());
                }
            });
            ui.add_space(14.0);
        }
        let label =
            (!facts.label.is_empty()).then(|| ("Gravadora".to_string(), vec![facts.label.clone()]));
        if !facts.credits.is_empty() || label.is_some() {
            ui.label(RichText::new("Créditos").font(bold(17.0)));
            ui.add_space(4.0);
            for (work, people) in facts.credits.iter().chain(&label) {
                let mut words = eframe::egui::text::LayoutJob::default();
                let plain = |ink| eframe::egui::TextFormat::simple(body(15.0), ink);
                words.append(&format!("{work}: "), 0.0, plain(theme().muted));
                words.append(&people.join(", "), 0.0, plain(theme().text));
                ui.add(Label::new(words).wrap());
            }
            ui.add_space(4.0);
            if button(ui, "Abrir no MusicBrainz") {
                link = Some(facts.link.clone());
            }
            ui.add_space(14.0);
        }
        if !facts.reviews.is_empty() {
            ui.label(RichText::new("Resenhas").font(bold(17.0)));
        }
        for (i, review) in facts.reviews.iter().enumerate() {
            ui.add_space(6.0);
            let name = match review.by.as_str() {
                "" => "Sem nome",
                name => name,
            };
            let mut by = vec![name.to_string()];
            by.extend(review.stars.map(|s| format!("nota {s:.0} de 5")));
            by.push("CritiqueBrainz".into());
            by.extend(Some(review.license.clone()).filter(|l| !l.is_empty()));
            muted(ui, &by.join(" · "));
            let open = self.open.contains(&i);
            let short = shortened(&review.text, 320).filter(|_| !open);
            let words = short.as_ref().unwrap_or(&review.text);
            ui.add(Label::new(RichText::new(words).size(15.0)).wrap());
            ui.push_id(("review", i), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if short.is_some() && button(ui, "Ler a resenha toda") {
                        self.open.push(i);
                    }
                    if button(ui, "Abrir a resenha") {
                        link = Some(review.link.clone());
                    }
                });
            });
        }
        link.filter(|l| is_safe(l))
    }
}

fn muted(ui: &mut Ui, words: &str) {
    let words = RichText::new(words).color(theme().muted);
    ui.add(Label::new(words).wrap());
}

/// Asks the internet, until `stop`, and keeps what it says.
fn look(subject: &Subject, path: &Path, stop: &AtomicBool) -> State {
    let get = |address: &str| {
        let headers = [("Accept", "application/json")];
        let answer = || crate::web::request("GET", address, &headers, None, 20);
        (!stop.load(Relaxed)).then(answer).flatten()
    };
    let wait = |refused| {
        if !stop.load(Relaxed) {
            pause(refused);
        }
    };
    let asker = Asker {
        get: &get,
        wait: &wait,
    };
    match asker.find(subject) {
        Ok(facts) => {
            keep(path, &facts, now());
            State::Found(facts.into())
        }
        Err(Unreachable) => State::Failed,
    }
}

/// The beginning of a long text, up to the end of a word. None for one that is short enough.
fn shortened(text: &str, most: usize) -> Option<String> {
    // A little over is not worth a button.
    text.char_indices().nth(most + 80)?;
    let (end, _) = text.char_indices().nth(most)?;
    let cut = text[..end].rfind(char::is_whitespace).unwrap_or(end);
    let words = text[..cut].trim_end_matches([' ', ',', '.', ';', '\n']);
    Some(format!("{words}…"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const GROUP: &str = "8e8a594f-2175-38c7-a871-abb68ec363e7";

    fn answer(address: &str) -> Option<(u16, Vec<u8>)> {
        let rest = address.strip_prefix(BRAINZ).unwrap_or(address);
        let groups = format!(
            r#"{{"release-groups":[
            {{"id":"00","title":"Azul de Mentira","primary-type":"Single",
              "artist-credit":[{{"name":"Ana Lia"}}]}},
            {{"id":"{GROUP}","title":"Azul de mentira","primary-type":"Album",
              "artist-credit":[{{"name":"Ana Lia"}}]}}]}}"#
        );
        let body = if rest.starts_with("/release-group/?query=") {
            match rest.contains("Deluxe") {
                true => r#"{"release-groups":[]}"#,
                false => &groups,
            }
        } else if rest.starts_with(&format!("/release-group/{GROUP}?inc=url-rels")) {
            r#"{"relations":[{"type":"discogs","url":{"resource":"https://x/1"}},
                {"type":"wikidata","url":{"resource":"https://www.wikidata.org/wiki/Q283221"}}]}"#
        } else if rest.starts_with("/release?release-group=") {
            r#"{"releases":[{"id":"aa","media":[{"track-count":12}]},
                {"id":"bb","media":[{"track-count":5}]},{"id":"cc","media":[{"track-count":5}]}]}"#
        } else if rest.starts_with("/release/bb?") {
            r#"{"label-info":[{"label":{"name":"Selo Azul"}}],"media":[]}"#
        } else if rest.starts_with("/release/cc?") {
            r#"{"label-info":[{"label":{"name":"Outro"}}],
                "relations":[{"type":"mastering","artist":{"name":"Mia"}},
                  {"type":"misc","artist":{"name":"Ninguém"}}],
                "media":[{"tracks":[
                  {"recording":{"relations":[
                    {"type":"instrument","attributes":["trumpet"],"artist":{"name":"Ana Lia"}},
                    {"type":"instrument","attributes":["guest","kazoo"],"artist":{"name":"Zeca"}},
                    {"type":"producer","artist":{"name":"Téo"}},
                    {"type":"performance","work":{"relations":[
                      {"type":"composer","artist":{"name":"Téo"}}]}}]}},
                  {"recording":{"relations":[
                    {"type":"producer","artist":{"name":"Bia"}},
                    {"type":"producer","artist":{"name":"Bia"}}]}}]}]}"#
        } else if rest.starts_with("/artist/?query=") {
            r#"{"artists":[{"id":"01","name":"Ana Liana"},
                {"id":"02","name":"Ana L.","aliases":[{"name":"ANA LIA"}]}]}"#
        } else if rest.starts_with("/artist/02?") {
            r#"{"relations":[{"type":"wikidata",
                "url":{"resource":"https://www.wikidata.org/wiki/Q7"}}]}"#
        } else if address.contains("wbgetentities&ids=Q283221") {
            r#"{"entities":{"Q283221":{"sitelinks":{"enwiki":{"title":"Blue & Lie"}}}}}"#
        } else if address.contains("wbgetentities&ids=Q7") {
            r#"{"entities":{"Q7":{"sitelinks":{"ptwiki":{"title":"Ana Lia"},
                "enwiki":{"title":"Ana Lia"}}}}}"#
        } else if address.contains("wikipedia.org") {
            let here = address.starts_with("https://pt.");
            assert!(here || address.ends_with("&titles=Blue%20%26%20Lie"));
            r#"{"query":{"pages":[{"extract":"Um texto.\n","canonicalurl":"https://w/x"}]}}"#
        } else if address.starts_with("https://critiquebrainz.org/") {
            r#"{"reviews":[{"id":"c1","license_id":"CC BY-SA 3.0","user":{"display_name":"Rui"},
                "last_revision":{"text":"Um disco *azul*.","rating":4}},
                {"id":"c2","last_revision":{"text":null,"rating":5}}]}"#
        } else {
            panic!("{address}");
        };
        Some((200, body.into()))
    }

    #[test]
    fn an_album_is_found_under_the_name_of_its_edition() {
        let asked = RefCell::new(Vec::new());
        let get = |address: &str| {
            asked.borrow_mut().push(address.to_string());
            answer(address)
        };
        let asker = Asker {
            get: &get,
            wait: &|_| {},
        };
        let facts = asker
            .album("Azul de Mentira (Deluxe)", "Ana Lia", 5)
            .unwrap();
        let article = facts.article.clone().unwrap();
        assert_eq!((&*article.text, article.english), ("Um texto.", true));
        assert_eq!(facts.label, "Selo Azul");
        let credits: Vec<_> = (facts.credits.iter())
            .map(|(work, people)| format!("{work}: {}", people.join(", ")))
            .collect();
        assert_eq!(
            credits,
            [
                "Trompete: Ana Lia",
                "kazoo: Zeca",
                "Composição: Téo",
                "Produção: Bia, Téo",
                "Masterização: Mia"
            ]
        );
        assert_eq!(facts.reviews.len(), 1);
        assert_eq!(facts.reviews[0].text, "Um disco azul.");
        assert_eq!(facts.reviews[0].stars, Some(4.0));
        assert!(facts.link.ends_with(GROUP));
        let asked = asked.borrow();
        assert!(!asked.iter().any(|a| a.contains("/release/aa")));
    }

    #[test]
    fn an_artist_is_found_by_another_name_and_never_taken_for_someone_else() {
        let asker = Asker {
            get: &answer,
            wait: &|_| {},
        };
        let facts = asker.artist("Ana Lia").unwrap();
        assert!(!facts.article.unwrap().english);
        assert_eq!(asker.artist("Ana"), Ok(Facts::default()));
        let silent = Asker {
            get: &|a| panic!("{a}"),
            wait: &|_| {},
        };
        assert_eq!(silent.artist("Artista desconhecido"), Ok(Facts::default()));
        let compilation = silent.album("Mix", "Vários artistas", 3);
        assert_eq!(compilation, Ok(Facts::default()));
    }

    #[test]
    fn a_busy_place_is_asked_again_and_a_silent_one_is_told_apart_from_nothing() {
        let (times, waits) = (RefCell::new(0), RefCell::new(Vec::new()));
        let get = |address: &str| {
            *times.borrow_mut() += 1;
            if *times.borrow() <= 2 {
                return Some((503, Vec::new()));
            }
            answer(address)
        };
        let asker = Asker {
            get: &get,
            wait: &|refused| waits.borrow_mut().push(refused),
        };
        assert!(asker.artist("Ana Lia").unwrap().article.is_some());
        assert_eq!(*waits.borrow(), [0, 1, 2, 0]);
        let offline = Asker {
            get: &|_| None,
            wait: &|_| {},
        };
        assert_eq!(offline.artist("Ana Lia"), Err(Unreachable));
    }

    #[test]
    fn what_was_found_is_kept_and_what_was_not_for_a_shorter_time() {
        let dir = std::env::temp_dir().join("sixhz-about");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(Subject::Artist("Ana".into()).file());
        assert_eq!(kept(&path, 100), None);
        let facts = Facts {
            article: Some(Article::default()),
            ..Facts::default()
        };
        keep(&path, &facts, 100);
        assert_eq!(kept(&path, 100 + 30 * DAY), Some(facts));
        assert_eq!(kept(&path, 100 + 61 * DAY), None);
        keep(&path, &Facts::default(), 100);
        assert_eq!(kept(&path, 100 + 5 * DAY), Some(Facts::default()));
        assert_eq!(kept(&path, 100 + 30 * DAY), None);
    }

    #[test]
    fn names_and_long_texts_are_read_well() {
        assert_eq!(without_edition("Azul (Remaster) [2011]"), "Azul (Remaster)");
        assert_eq!(without_edition("(What's the Story)"), "(What's the Story)");
        assert_eq!(quoted(r#"a "b" \c"#), r#""a  b   c""#);
        assert_eq!(shortened("curto", 10), None);
        let long = "palavra, ".repeat(60);
        let short = shortened(&long, 100).unwrap();
        assert!(short.ends_with("palavra…") && short.chars().count() <= 101);
        assert!(shortened(&"é".repeat(600), 100).is_some());
    }
}
