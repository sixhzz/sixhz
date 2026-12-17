//! The favourites, the playlists, the stars and the plays of the phone, and what keeps them the
//! same as those of the paired PC. See [`crate::sync`] for how the two sides are joined.
//!
//! A song in a list is named by its tags, and its file is looked for when the list is shown: on the
//! phone first, then on the PC. So a list survives files that are moved or renamed.

use crate::app::{App, Page, Sheet};
use crate::client::{self, Pc};
use crate::files;
use crate::library::Track;
use crate::listens::Listen;
use crate::smart::{self, Plays, Rule};
use crate::source::TrackId;
use crate::sync::{self, Ask, Change, Index, List, Rated, Song, Sound, State};
use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LISTS: &str = "lists.json";
/// What was heard on the PC and on its other phones.
pub const PC_LISTENS: &str = "listens-pc.jsonl";
/// After a change, so that a few in a row go together.
const SOON: Duration = Duration::from_secs(4);
/// Between two looks at what changed on the PC, while the app is open.
const OFTEN: Duration = Duration::from_secs(60);

/// What the phone remembers of when it last met the PC. In the same file as the lists: if one is
/// lost so is the other, and lost lists are never taken for lists that the listener deleted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Met {
    /// The name the phone made for itself.
    phone: String,
    /// These as in [`sync::Ask`] and [`sync::Answer`].
    book: u64,
    seal: u64,
    since: usize,
    /// What both had; none before the first time.
    base: Option<State>,
    /// The bytes of the phone's own listens that the PC has.
    sent: u64,
    /// When, in Unix seconds.
    at: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    state: State,
    /// The file each song had here, by its key, for when its tags or its name change.
    links: HashMap<String, TrackId>,
    met: Met,
}

/// The favourites, one of the playlists, or one that makes itself.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Listed {
    Favorites,
    List(usize),
    Smart(Rule),
}

/// A list as the page shows it: each song with its track, when there is a file for it.
#[derive(Default)]
pub struct Shown {
    pub songs: Vec<Song>,
    pub tracks: Vec<Option<Arc<Track>>>,
}

impl Shown {
    /// What can be played.
    pub fn here(&self) -> Vec<Arc<Track>> {
        self.tracks.iter().flatten().cloned().collect()
    }
}

/// What a shown list came from: the version of the lists, the plays, the hour, the list and whether
/// it is for the PC.
type Key = (u64, usize, u64, Listed, bool);

/// How often each song was played, on the phone and on the PC.
#[derive(Default)]
struct Heard {
    plays: Plays,
    known: HashSet<u64>,
    /// The bytes of the phone's own listens that are counted.
    read: u64,
}

impl Heard {
    fn new(dir: &Path) -> Heard {
        let mut heard = Heard::default();
        heard.follow(dir);
        let of_pc = files::listens_after(dir, PC_LISTENS, 0, usize::MAX).0;
        heard.add(of_pc);
        heard
    }

    /// Counts those that are not known yet, and gives them back.
    fn add(&mut self, listens: Vec<Listen>) -> Vec<Listen> {
        let hasher = std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default();
        let mut new = listens;
        new.retain(|l| self.known.insert(hasher.hash_one(sync::listen_key(l))));
        for l in &new {
            self.plays.add(l);
        }
        new
    }

    /// Takes in what was heard on the phone since the last time.
    fn follow(&mut self, dir: &Path) {
        let (new, read) = files::listens_after(dir, files::LISTENS_FILE, self.read, usize::MAX);
        self.read = read;
        self.add(new);
    }
}

/// How one round with the PC ended.
struct Round {
    met: Met,
    /// What the phone had when it began, and what both have since.
    mine: State,
    agreed: State,
    heard: Vec<Listen>,
}

/// Says what changed here, again and again until nothing is left to tell on either side.
fn round(pc: &Pc, dir: &Path, mut met: Met, mine: State) -> anyhow::Result<Round> {
    let mut now = mine.clone();
    let mut heard = Vec::new();
    let mut strangers = 0;
    loop {
        let (listens, sent) =
            files::listens_after(dir, files::LISTENS_FILE, met.sent, sync::LISTENS);
        let more_here = listens.len() == sync::LISTENS;
        let change = (met.base.as_ref() != Some(&now)).then(|| Change {
            base: met.base.clone().unwrap_or_default(),
            mine: now.clone(),
        });
        let answer = pc.sync(&Ask {
            phone: met.phone.clone(),
            book: met.book,
            seal: met.seal,
            change,
            sound: mine.sound.is_some(),
            listens,
            since: met.since,
        })?;
        if met.book != 0 && answer.book != met.book {
            strangers += 1;
            anyhow::ensure!(strangers < 3, "O PC não manteve as listas");
            met = Met {
                phone: met.phone,
                ..Default::default()
            };
            now = mine.clone();
            continue;
        }
        // Without one the PC has what both had before.
        let agreed = answer.state.or(met.base.take()).unwrap_or(now);
        met = Met {
            book: answer.book,
            seal: answer.seal,
            since: answer.next,
            base: Some(agreed.clone()),
            sent,
            at: unix(),
            phone: met.phone,
        };
        heard.extend(answer.listens);
        if !answer.more && !more_here {
            return Ok(Round {
                met,
                mine,
                agreed,
                heard,
            });
        }
        now = agreed;
    }
}

fn unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub struct Lists {
    dir: PathBuf,
    state: State,
    links: HashMap<String, TrackId>,
    met: Met,
    /// The file could not be read. It is left as it is, and nothing is told to the PC.
    protected: bool,
    own: Index,
    pc: Index,
    /// The files of the favourites and of the songs with stars.
    hearts: HashSet<TrackId>,
    stars: HashMap<TrackId, u8>,
    /// Goes up with each change of the lists or of the libraries.
    version: u64,
    marked: u64,
    /// The list shown last, with the version it is of and whether it is for the PC.
    shown: Option<(Key, Arc<Shown>)>,
    heard: Option<Heard>,
    counting: Option<Receiver<Heard>>,
    counted: Instant,
    working: Option<Receiver<anyhow::Result<Round>>>,
    due: Instant,
    dirty: Option<Instant>,
    trouble: Option<String>,
    /// The songs that wait for a playlist to be chosen.
    pub adding: Vec<Song>,
    /// The name being typed.
    pub name: String,
    /// The song that the finger drags, and where in the list it would go.
    pub dragged: Option<(usize, usize)>,
}

impl Lists {
    pub fn open(dir: &Path, ctx: &Context) -> Lists {
        let (mut saved, protected): (Saved, bool) = files::load_at(dir, LISTS);
        if saved.met.phone.is_empty() {
            saved.met.phone = format!("{:016x}", RandomState::new().hash_one(SystemTime::now()));
        }
        let (tx, counting) = mpsc::channel();
        let (folder, ctx) = (dir.to_path_buf(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Heard::new(&folder));
            ctx.request_repaint();
        });
        Lists {
            dir: dir.to_path_buf(),
            state: saved.state,
            links: saved.links,
            met: saved.met,
            protected,
            own: Index::default(),
            pc: Index::default(),
            hearts: HashSet::new(),
            stars: HashMap::new(),
            version: 1,
            marked: 0,
            shown: None,
            heard: None,
            counting: Some(counting),
            counted: Instant::now(),
            working: None,
            due: Instant::now() + SOON,
            dirty: None,
            trouble: None,
            adding: Vec::new(),
            name: String::new(),
            dragged: None,
        }
    }

    pub fn playlists(&self) -> &[List] {
        &self.state.playlists
    }

    /// Goes up when a list, or a file of one, changes.
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn favorites(&self) -> &[Song] {
        &self.state.favorites
    }

    fn songs(&self, list: Listed) -> Option<&Vec<Song>> {
        match list {
            Listed::Favorites => Some(&self.state.favorites),
            Listed::List(i) => self.state.playlists.get(i).map(|l| &l.songs),
            Listed::Smart(_) => None,
        }
    }

    fn songs_mut(&mut self, list: Listed) -> Option<&mut Vec<Song>> {
        match list {
            Listed::Favorites => Some(&mut self.state.favorites),
            Listed::List(i) => self.state.playlists.get_mut(i).map(|l| &mut l.songs),
            Listed::Smart(_) => None,
        }
    }

    /// The listener changed something: it is saved, and goes to the PC soon.
    fn touched(&mut self) {
        self.version += 1;
        self.dirty.get_or_insert_with(Instant::now);
        self.due = Instant::now() + SOON;
    }

    /// Also for the equalizer, which is kept with the settings.
    pub fn soon(&mut self) {
        self.due = Instant::now() + SOON;
    }

    /// The file of a song: the phone's own, or for the PC its own, when there are both.
    fn find(&self, song: &Song, on_pc: bool) -> Option<Arc<Track>> {
        let here = || {
            let link = || self.own.library().track(self.links.get(&song.key())?);
            self.own.find(song).or_else(link)
        };
        let there = || {
            let id = TrackId::new(format!("{}{}", client::PREFIX, song.id));
            let named = || self.pc.library().track(&id);
            named().or_else(|| self.pc.find(song))
        };
        let found = if on_pc {
            there().or_else(here)
        } else {
            here().or_else(there)
        };
        found.cloned()
    }

    /// The phone has a file of its own with the song of this track.
    pub fn has(&self, track: &Track) -> bool {
        self.own.find(&song_of(track)).is_some()
    }

    /// Looks for the files again after a change.
    fn mark(&mut self) {
        if self.marked == self.version {
            return;
        }
        self.marked = self.version;
        let both = |song: &Song| {
            let found = [self.find(song, false), self.find(song, true)];
            found.into_iter().flatten().map(|t| t.id.clone())
        };
        let hearts = self.state.favorites.iter().flat_map(both).collect();
        let stars = (self.state.ratings.iter())
            .flat_map(|r| both(&r.song).map(|id| (id, r.stars)))
            .collect();
        let mut links = HashMap::new();
        for song in songs(&self.state) {
            let key = song.key();
            let file = self.own.find(song).map(|t| t.id.clone());
            if let Some(id) = file.or_else(|| self.links.get(&key).cloned()) {
                links.insert(key, id);
            }
        }
        (self.hearts, self.stars) = (hearts, stars);
        if links != self.links {
            self.links = links;
            self.dirty.get_or_insert_with(Instant::now);
        }
    }

    pub fn shown(&mut self, list: Listed, on_pc: bool) -> Arc<Shown> {
        let plays = self.heard.as_ref().map_or(0, |h| h.plays.total());
        let (plays, hour) = match list {
            Listed::Smart(_) => (plays, unix() / 3600),
            _ => (0, 0),
        };
        let key = (self.version, plays, hour, list, on_pc);
        if let Some((of, shown)) = &self.shown
            && *of == key
        {
            return shown.clone();
        }
        let shown = Arc::new(match list {
            Listed::Smart(rule) => self.smart(rule, on_pc),
            _ => {
                let songs = self.songs(list).cloned().unwrap_or_default();
                let tracks = songs.iter().map(|s| self.find(s, on_pc)).collect();
                Shown { songs, tracks }
            }
        });
        self.shown = Some((key, shown.clone()));
        shown
    }

    /// The songs of the phone and of the PC that fit a rule.
    fn smart(&mut self, rule: Rule, on_pc: bool) -> Shown {
        self.mark();
        let (own, pc) = (self.own.library(), self.pc.library());
        let both = if on_pc { [pc, own] } else { [own, pc] };
        let tracks = both.into_iter().flat_map(|lib| &lib.tracks);
        let none = Plays::default();
        let plays = self.heard.as_ref().map_or(&none, |h| &h.plays);
        let stars = |t: &Track| self.stars.get(&t.id).copied().unwrap_or(0);
        let found = smart::pick(rule, tracks, plays, stars, unix());
        Shown {
            songs: found.iter().map(|t| song_of(t)).collect(),
            tracks: found.into_iter().map(Some).collect(),
        }
    }

    fn save(&mut self) -> anyhow::Result<()> {
        self.dirty = None;
        anyhow::ensure!(
            !self.protected,
            "{LISTS} não pôde ser lido e foi mantido como estava"
        );
        let saved = Saved {
            state: self.state.clone(),
            links: self.links.clone(),
            met: self.met.clone(),
        };
        crate::store::save(&self.dir, LISTS, &saved)
    }

    /// What was heard is counted, and the lists can meet those of the PC.
    pub fn ready(&self) -> bool {
        self.heard.is_some()
    }

    pub fn syncing(&self) -> bool {
        self.working.is_some()
    }

    /// Why the last try did not work, and when both were last the same, in Unix seconds.
    pub fn met(&self) -> (Option<&str>, Option<u64>) {
        let at = self.met.base.is_some().then_some(self.met.at);
        (self.trouble.as_deref(), at)
    }
}

/// Every song that some list names.
fn songs(state: &State) -> impl Iterator<Item = &Song> {
    let lists = state.playlists.iter().flat_map(|l| &l.songs);
    let rated = state.ratings.iter().map(|r| &r.song);
    state.favorites.iter().chain(lists).chain(rated)
}

fn song_of(track: &Track) -> Song {
    Song::of(track, client::token(&track.id).unwrap_or("").to_string())
}

/// Where in `new` each of the playlists of `old` is, by its name.
fn follow(old: &[List], new: &[List], i: usize) -> Option<usize> {
    let name = &old.get(i)?.name;
    let nth = old[..i].iter().filter(|l| l.name == *name).count();
    let same = new.iter().enumerate().filter(|(_, l)| l.name == *name);
    same.map(|(i, _)| i).nth(nth)
}

impl App {
    pub fn is_favorite(&self, track: &Track) -> bool {
        self.lists.hearts.contains(&track.id)
    }

    /// From 1 to 5, 0 without any.
    pub fn stars(&self, track: &Track) -> u8 {
        self.lists.stars.get(&track.id).copied().unwrap_or(0)
    }

    /// How often the song was played, on the phone and on the PC.
    pub fn plays(&self, track: &Track) -> usize {
        let heard = self.lists.heard.as_ref();
        heard.map_or(0, |h| h.plays.count(track))
    }

    /// Whether the song of a list is the one in `track`.
    fn is_song(&self, song: &Song, track: &Track) -> bool {
        let found = |on_pc| {
            self.lists
                .find(song, on_pc)
                .is_some_and(|t| t.id == track.id)
        };
        song.key() == song_of(track).key() || found(false) || found(true)
    }

    pub fn toggle_favorite(&mut self, track: &Track) {
        let mut favorites = self.lists.state.favorites.clone();
        if self.is_favorite(track) {
            favorites.retain(|s| !self.is_song(s, track));
        } else {
            favorites.insert(0, song_of(track));
        }
        self.lists.state.favorites = favorites;
        self.lists.touched();
    }

    pub fn rate(&mut self, track: &Track, stars: u8) {
        let mut ratings = self.lists.state.ratings.clone();
        ratings.retain(|r| !self.is_song(&r.song, track));
        if stars > 0 {
            let song = song_of(track);
            let stars = stars.min(sync::STARS);
            ratings.push(Rated { song, stars });
        }
        self.lists.state.ratings = ratings;
        self.lists.state.tidy();
        self.lists.touched();
    }

    /// The tracks, in this order, wait for the listener to choose a playlist.
    pub fn add_to_list(&mut self, tracks: &[Arc<Track>]) {
        self.lists.adding = tracks.iter().map(|t| song_of(t)).collect();
        self.open(Sheet::AddTo);
    }

    pub fn put_in_list(&mut self, i: usize) {
        let songs = std::mem::take(&mut self.lists.adding);
        let n = songs.len();
        let Some(list) = self.lists.state.playlists.get_mut(i) else {
            return;
        };
        list.songs.extend(songs);
        let some = crate::widgets::count(n, "música adicionada", "músicas adicionadas");
        let text = format!("{some} a “{}”", list.name);
        self.lists.touched();
        self.notify(text);
    }

    /// Makes a playlist, with what waits to be added. Gives its place.
    pub fn new_list(&mut self, name: &str) -> usize {
        let songs = std::mem::take(&mut self.lists.adding);
        let name = name.trim().to_string();
        self.lists.state.playlists.push(List { name, songs });
        self.lists.touched();
        self.lists.state.playlists.len() - 1
    }

    pub fn rename_list(&mut self, i: usize, name: &str) {
        if let Some(list) = self.lists.state.playlists.get_mut(i) {
            list.name = name.trim().to_string();
            self.lists.touched();
        }
    }

    pub fn delete_list(&mut self, i: usize) {
        if i < self.lists.state.playlists.len() {
            let list = self.lists.state.playlists.remove(i);
            // The pages behind know the others by their place.
            self.pages
                .retain(|p| !matches!(p, Page::List(Listed::List(_))));
            self.lists.touched();
            self.notify(format!("“{}” excluída", list.name));
        }
    }

    pub fn remove_from_list(&mut self, list: Listed, at: usize) {
        if let Some(songs) = self.lists.songs_mut(list)
            && at < songs.len()
        {
            songs.remove(at);
            self.lists.touched();
        }
    }

    /// Moves a song to before the one at `to`.
    pub fn move_in_list(&mut self, list: Listed, at: usize, to: usize) {
        if let Some(songs) = self.lists.songs_mut(list)
            && at < songs.len()
            && to != at
            && to != at + 1
        {
            let song = songs.remove(at);
            let to = if to > at { to - 1 } else { to };
            songs.insert(to.min(songs.len()), song);
            self.lists.touched();
        }
    }

    /// The files of the phone went to other places.
    pub fn follow_moved(&mut self, moved: &HashMap<TrackId, TrackId>) {
        if moved.is_empty() {
            return;
        }
        for id in self.lists.links.values_mut() {
            if let Some(new) = moved.get(id) {
                id.clone_from(new);
            }
        }
        self.lists.dirty.get_or_insert_with(Instant::now);
        let lib = self.lib.clone();
        (self.player).relink(|id| lib.track(moved.get(id)?).cloned());
    }

    /// Everything that happens on each frame for the lists.
    pub fn tick_lists(&mut self, ctx: &Context) {
        for (index, lib) in [
            (&mut self.lists.own, &self.lib),
            (&mut self.lists.pc, &self.pc_lib),
        ] {
            if !index.is_of(lib) {
                *index = Index::new(lib.clone());
                self.lists.version += 1;
            }
        }
        if let Some(rx) = &self.lists.counting
            && let Ok(heard) = rx.try_recv()
        {
            self.lists.heard = Some(heard);
            self.lists.counting = None;
        }
        if self.lists.counted.elapsed() > Duration::from_secs(15)
            && let Some(heard) = &mut self.lists.heard
        {
            self.lists.counted = Instant::now();
            heard.follow(&self.lists.dir);
        }
        self.follow_round();
        self.lists.mark();
        if self.settings.pc.is_some() && !self.lists.protected && self.lists.heard.is_some() {
            let now = Instant::now();
            if self.lists.working.is_none() && now >= self.lists.due {
                self.start_round(ctx);
            }
            let wait = self.lists.due.saturating_duration_since(now);
            ctx.request_repaint_after(wait.max(Duration::from_millis(200)));
        }
        match self.lists.dirty {
            Some(since) if since.elapsed() > Duration::from_secs(1) => self.save_lists(),
            Some(_) => ctx.request_repaint_after(Duration::from_secs(1)),
            None => {}
        }
    }

    /// Writes the lists if they changed since the last time.
    pub fn save_lists(&mut self) {
        if self.lists.dirty.is_some()
            && let Err(e) = self.lists.save()
        {
            crate::log::write(&format!("could not save the lists: {e}"));
            self.notify(format!("Não foi possível salvar suas playlists: {e}"));
        }
    }

    pub fn sync_now(&mut self) {
        self.lists.due = Instant::now();
    }

    fn sound(&self) -> Option<Sound> {
        self.settings.sync_sound.then(|| Sound {
            equalizer: self.settings.equalizer.clone(),
            presets: self.settings.presets.clone(),
        })
    }

    fn start_round(&mut self, ctx: &Context) {
        let Some(pc) = self.settings.pc.clone() else {
            return;
        };
        let mine = State {
            sound: self.sound(),
            ..self.lists.state.clone()
        };
        let (dir, met) = (self.lists.dir.clone(), self.lists.met.clone());
        let (tx, rx) = mpsc::channel();
        self.lists.working = Some(rx);
        self.lists.due = Instant::now() + OFTEN;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(round(&pc, &dir, met, mine));
            ctx.request_repaint();
        });
    }

    fn follow_round(&mut self) {
        let Some(rx) = &self.lists.working else {
            return;
        };
        let done = match rx.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("A sincronização parou")),
        };
        self.lists.working = None;
        match done {
            Ok(_) if self.settings.pc.is_none() => {}
            Ok(round) => {
                self.lists.trouble = None;
                self.take_round(round);
            }
            Err(e) => self.lists.trouble = Some(e.to_string()),
        }
    }

    fn take_round(&mut self, round: Round) {
        // Kept first: what the PC told counts as known once `met` is written.
        let new = match &mut self.lists.heard {
            Some(heard) => heard.add(round.heard),
            None => round.heard,
        };
        let kept =
            new.is_empty() || files::add_listens_to(&self.lists.dir, PC_LISTENS, &new).is_ok();
        // The listener may have changed something meanwhile.
        let now = State {
            sound: self.sound(),
            ..self.lists.state.clone()
        };
        let mut state = if now == round.mine {
            round.agreed
        } else {
            sync::merge(&round.mine, &now, &round.agreed)
        };
        if let Some(sound) = state.sound.take().filter(|_| now.sound.is_some()) {
            if sound.presets != self.settings.presets {
                self.settings.presets = sound.presets;
                self.changed();
            }
            if sound.equalizer != self.settings.equalizer {
                self.set_equalizer(sound.equalizer);
            }
        }
        if state != self.lists.state {
            let old = std::mem::replace(&mut self.lists.state, state);
            let new = &self.lists.state.playlists;
            let place = |i| follow(&old.playlists, new, i);
            self.pages.retain_mut(|page| match page {
                Page::List(Listed::List(i)) => place(*i).map(|new| *i = new).is_some(),
                _ => true,
            });
            self.sheets.retain_mut(|sheet| match sheet {
                Sheet::ListName(Some(i)) | Sheet::DeleteList(i) => {
                    place(*i).map(|new| *i = new).is_some()
                }
                _ => true,
            });
            self.lists.dragged = None;
            self.lists.version += 1;
        }
        let since = self.lists.met.since;
        self.lists.met = round.met;
        if !kept {
            self.lists.met.since = since;
        }
        self.lists.dirty.get_or_insert_with(Instant::now);
        // Songs of the PC that its library, as it was last read here, does not have yet.
        let known = |s: &Song| s.id.is_empty() || self.lists.find(s, true).is_some();
        if !self.link.asked && !songs(&self.lists.state).all(known) {
            self.load_pc();
        }
    }
}

/// How long ago that was, in words.
pub fn ago(at: u64) -> String {
    let seconds = unix().saturating_sub(at);
    let some = |n: u64, one, many| format!("há {}", crate::widgets::count(n as usize, one, many));
    match seconds {
        0..60 => "agora há pouco".into(),
        60..3600 => some(seconds / 60, "minuto", "minutos"),
        3600..86_400 => some(seconds / 3600, "hora", "horas"),
        _ => some(seconds / 86_400, "dia", "dias"),
    }
}
