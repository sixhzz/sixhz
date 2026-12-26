//! What was listened to, measured while it plays, and the numbers made from it.

use crate::library::{Library, Track, fold};
use crate::source::TrackId;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// Less than this is someone looking for a song, not listening to it.
const IGNORED: f64 = 5.0;
/// From here on it counts as a play.
const PLAY: f64 = 30.0;

/// One track, heard once. It has the names too, so moving or deleting the file loses nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listen {
    /// When it began, in Unix seconds.
    pub at: u64,
    /// Seconds that were really heard: no pauses and nothing that was skipped.
    pub heard: f64,
    pub length: f64,
    pub id: TrackId,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    /// The phone it was heard on, as that phone calls itself; empty when it was here.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub from: String,
}

impl Listen {
    pub fn new(track: &Track, at: u64) -> Listen {
        Listen {
            at,
            heard: 0.0,
            length: track.seconds,
            id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            album_artist: track.album_artist.clone(),
            from: String::new(),
        }
    }

    /// Half is enough for a track that is shorter than a minute.
    pub fn is_play(&self) -> bool {
        self.heard >= PLAY || (self.length > 0.0 && self.heard >= self.length / 2.0)
    }

    /// The same song from a single and from its album is one song.
    pub fn song(&self) -> (String, String) {
        (fold(&self.title), fold(&self.album_artist))
    }
}

struct Current {
    uid: u64,
    generation: u64,
    position: f64,
    listen: Listen,
}

/// Follows the position the output reports and turns it into [`Listen`]s.
#[derive(Default)]
pub struct Meter {
    current: Option<Current>,
    done: Vec<Listen>,
}

impl Meter {
    /// `generation` changes with every seek, skip or resume; a jump between two is not listening.
    pub fn advance(
        &mut self,
        uid: u64,
        generation: u64,
        position: f64,
        begin: impl FnOnce() -> Option<Listen>,
    ) {
        if let Some(c) = &mut self.current
            && c.uid == uid
            // Back at the beginning, by repeating or by hand: that is another listen.
            && !(position < 1.0 && c.position > 3.0)
        {
            if c.generation == generation {
                c.listen.heard += (position - c.position).max(0.0);
            }
            c.generation = generation;
            c.position = position;
            return;
        }
        self.finish();
        self.current = begin().map(|listen| Current {
            uid,
            generation,
            position,
            listen,
        });
    }

    pub fn finish(&mut self) {
        let listen = self.current.take().map(|c| c.listen);
        self.done.extend(listen.filter(|l| l.heard >= IGNORED));
    }

    pub fn take(&mut self) -> Vec<Listen> {
        std::mem::take(&mut self.done)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Period {
    Month(i32, u32),
    Year(i32),
    All,
}

impl Period {
    fn has(self, day: NaiveDate) -> bool {
        match self {
            Period::Month(y, m) => (day.year(), day.month()) == (y, m),
            Period::Year(y) => day.year() == y,
            Period::All => true,
        }
    }
}

fn local<Z: TimeZone>(at: u64, zone: &Z) -> DateTime<Z> {
    let utc = DateTime::from_timestamp(at as i64, 0).unwrap_or_default();
    utc.with_timezone(zone)
}

/// This month, every year with music, newest first, and everything when that is more than a year.
pub fn periods<Z: TimeZone>(listens: &[Listen], zone: &Z, today: NaiveDate) -> Vec<Period> {
    let mut years: Vec<i32> = listens.iter().map(|l| local(l.at, zone).year()).collect();
    years.push(today.year());
    years.sort_unstable_by(|a, b| b.cmp(a));
    years.dedup();
    let mut all = vec![Period::Month(today.year(), today.month())];
    all.extend(years.iter().map(|&y| Period::Year(y)));
    if years.len() > 1 {
        all.push(Period::All);
    }
    all
}

/// A song, an artist or an album, with how much it was heard.
pub struct Top {
    pub name: String,
    pub artist: String,
    pub plays: usize,
    pub seconds: f64,
    /// Different songs heard.
    songs: HashSet<(String, String)>,
    last: Listen,
    /// The track in the library, if it is still there. For an artist or album, one of its tracks.
    pub track: Option<Arc<Track>>,
}

impl Top {
    fn add(&mut self, l: &Listen) {
        self.plays += l.is_play() as usize;
        self.seconds += l.heard;
        self.songs.insert(l.song());
    }
}

pub struct Recap {
    pub seconds: f64,
    pub plays: usize,
    pub song_count: usize,
    pub artist_count: usize,
    pub songs: Vec<Top>,
    pub artists: Vec<Top>,
    pub albums: Vec<Top>,
    /// Seconds heard in each hour of the day.
    pub hours: [f64; 24],
    pub days: usize,
    /// The most days in a row with music.
    pub streak: usize,
    pub best_day: Option<(NaiveDate, f64)>,
    pub first_day: Option<NaiveDate>,
}

impl Recap {
    /// Each person on a track counts the whole listen as theirs; `lib` tells who they are.
    pub fn new<Z: TimeZone>(listens: &[Listen], period: Period, zone: &Z, lib: &Library) -> Recap {
        let mut songs: HashMap<(String, String), Top> = HashMap::new();
        let mut artists: HashMap<String, Top> = HashMap::new();
        let mut albums: HashMap<(String, String), Top> = HashMap::new();
        let mut days: BTreeMap<NaiveDate, f64> = BTreeMap::new();
        let mut hours = [0.0; 24];
        let (mut seconds, mut plays) = (0.0, 0);
        for l in listens {
            let time = local(l.at, zone);
            let day = time.date_naive();
            if !period.has(day) {
                continue;
            }
            seconds += l.heard;
            plays += l.is_play() as usize;
            hours[time.hour() as usize] += l.heard;
            *days.entry(day).or_default() += l.heard;
            let new = |name: &str, artist: &str| Top {
                name: name.to_string(),
                artist: artist.to_string(),
                plays: 0,
                seconds: 0.0,
                songs: HashSet::new(),
                last: l.clone(),
                track: None,
            };
            songs
                .entry(l.song())
                .or_insert_with(|| new(&l.title, &l.artist))
                .add(l);
            let line = if l.artist.is_empty() {
                &l.album_artist
            } else {
                &l.artist
            };
            for name in lib.people_of(line) {
                artists
                    .entry(fold(&name))
                    .or_insert_with(|| new(&name, ""))
                    .add(l);
            }
            if !l.album.is_empty() {
                albums
                    .entry((fold(&l.album), fold(&l.album_artist)))
                    .or_insert_with(|| new(&l.album, &l.album_artist))
                    .add(l);
            }
        }
        let mut streak = 0;
        let mut run = 0;
        let mut before: Option<NaiveDate> = None;
        for &day in days.keys() {
            run = if before.and_then(|d| d.succ_opt()) == Some(day) {
                run + 1
            } else {
                1
            };
            streak = streak.max(run);
            before = Some(day);
        }
        // A song skipped every time was not one of the most played.
        let played = |mut tops: Vec<Top>| {
            tops.retain(|t| t.plays > 0);
            tops.sort_by(|a, b| {
                (b.plays.cmp(&a.plays))
                    .then(b.seconds.total_cmp(&a.seconds))
                    .then(a.name.cmp(&b.name))
            });
            tops
        };
        let (song_count, artist_count) = (songs.len(), artists.len());
        let mut songs = played(songs.into_values().collect());
        songs.truncate(50);
        let mut artists = played(artists.into_values().collect());
        // Songs are ranked by plays and artists by time, so short songs do not decide everything.
        artists.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
        artists.truncate(5);
        // A single would only repeat the list of songs.
        let mut albums = played(albums.into_values().filter(|a| a.songs.len() > 1).collect());
        albums.truncate(5);
        Recap {
            seconds,
            plays,
            song_count,
            artist_count,
            songs,
            artists,
            albums,
            hours,
            days: days.len(),
            streak,
            first_day: days.keys().next().copied(),
            best_day: days.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)),
        }
    }

    /// Finds the tracks in the first of the libraries that has them, by name when the file has
    /// moved. The phone has two: its own and that of the PC.
    pub fn find(&mut self, libs: &[&Library]) {
        let mut names: HashMap<(String, String), &Arc<Track>> = HashMap::new();
        for t in libs.iter().flat_map(|lib| &lib.tracks) {
            names
                .entry((fold(&t.title), fold(&t.album_artist)))
                .or_insert(t);
        }
        for top in (self.songs.iter_mut())
            .chain(&mut self.artists)
            .chain(&mut self.albums)
        {
            let id = &top.last.id;
            top.track = (libs.iter().find_map(|lib| lib.track(id)))
                .or_else(|| names.get(&top.last.song()).copied())
                .cloned();
        }
    }
}

pub const MONTHS: [&str; 12] = [
    "janeiro",
    "fevereiro",
    "março",
    "abril",
    "maio",
    "junho",
    "julho",
    "agosto",
    "setembro",
    "outubro",
    "novembro",
    "dezembro",
];

/// "março de 2026", "2026" or "todo o tempo".
pub fn period_name(period: Period) -> String {
    match period {
        Period::Month(y, m) => format!("{} de {y}", MONTHS[m as usize - 1]),
        Period::Year(y) => y.to_string(),
        Period::All => "todo o tempo".into(),
    }
}

/// "2 de março", with the year when the period does not say it.
pub fn date(day: NaiveDate, period: Period) -> String {
    let text = format!("{} de {}", day.day(), MONTHS[day.month0() as usize]);
    match period {
        Period::All => format!("{text} de {}", day.year()),
        _ => text,
    }
}

pub fn minutes_heard(seconds: f64) -> u64 {
    (seconds / 60.0).round().max(1.0) as u64
}

/// 12345 as "12.345".
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push('.');
        }
        text.push(c);
    }
    text
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use chrono::{FixedOffset, Utc};

    fn listen(title: &str, artist: &str, album: &str, at: &str, heard: f64) -> Listen {
        Listen {
            at: DateTime::parse_from_rfc3339(at).unwrap().timestamp() as u64,
            heard,
            length: 180.0,
            id: TrackId::new(format!("C:/m/{title}.flac")),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: artist.into(),
            from: String::new(),
        }
    }

    #[test]
    fn only_what_is_heard_is_measured() {
        let mut m = Meter::default();
        let begin = |title: &'static str| {
            move || {
                Some(Listen {
                    title: title.into(),
                    ..Default::default()
                })
            }
        };
        for i in 0..=10 {
            m.advance(1, 1, i as f64, begin("a"));
        }
        // A seek forward, then five more seconds.
        for i in 100..=105 {
            m.advance(1, 2, i as f64, begin("a"));
        }
        // Back a little: hearing a part again is still listening.
        for i in 50..=52 {
            m.advance(1, 3, i as f64, begin("a"));
        }
        assert!(m.take().is_empty(), "the track has not ended");
        // The same entry from the start, as when a track repeats.
        for i in 0..=7 {
            m.advance(1, 3, i as f64, begin("a"));
        }
        // Skipped after two seconds.
        for i in 0..=2 {
            m.advance(2, 4, i as f64, begin("b"));
        }
        m.advance(3, 5, 0.0, begin("c"));
        m.finish();
        let heard: Vec<(String, f64)> = m.take().into_iter().map(|l| (l.title, l.heard)).collect();
        assert_eq!(heard, [("a".into(), 17.0), ("a".into(), 7.0)]);
        assert!(m.take().is_empty());
    }

    #[test]
    fn a_recap_ranks_and_counts() {
        let all = [
            listen("Maré", "Ana", "Céu", "2026-03-01T10:00:00Z", 180.0),
            listen("Maré", "Ana", "Maré", "2026-03-02T10:00:00Z", 180.0),
            listen("Sol", "Ana", "Céu", "2026-03-03T22:00:00Z", 40.0),
            listen("Rio", "Bia", "Rio", "2026-03-05T22:00:00Z", 400.0),
            // Too short to be a play, but the time counts.
            listen("Lua", "Gil", "Lua", "2026-03-05T22:10:00Z", 20.0),
            listen("Velha", "Gil", "Lua", "2025-06-01T10:00:00Z", 180.0),
        ];
        let r = Recap::new(&all, Period::Year(2026), &Utc, &Library::default());
        assert_eq!((r.seconds, r.plays), (820.0, 4));
        assert_eq!((r.song_count, r.artist_count), (4, 3));
        let names = |t: &[Top]| t.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&r.songs), ["Maré", "Rio", "Sol"]);
        assert_eq!(r.songs[0].plays, 2);
        // Equal time would be a tie: both have 400 seconds, and Ana has more plays.
        assert_eq!(names(&r.artists), ["Ana", "Bia"]);
        assert_eq!(names(&r.albums), ["Céu"]);
        assert_eq!((r.days, r.streak), (4, 3));
        let day = NaiveDate::from_ymd_opt(2026, 3, 5).unwrap();
        assert_eq!(r.best_day, Some((day, 420.0)));
        assert_eq!((r.hours[10], r.hours[22]), (360.0, 460.0));
        assert_eq!(
            Recap::new(&all, Period::All, &Utc, &Library::default()).plays,
            5
        );
        assert_eq!(
            Recap::new(&all, Period::Month(2026, 4), &Utc, &Library::default()).plays,
            0
        );
    }

    #[test]
    fn every_artist_on_a_track_gets_its_listens() {
        let mut both = listen("Maré", "Ana", "Céu", "2026-03-01T10:00:00Z", 180.0);
        both.artist = "Ana, Ryu, the Runner".into();
        let all = [
            both,
            listen(
                "Sol",
                "Ryu, the Runner",
                "Sol",
                "2026-03-02T10:00:00Z",
                100.0,
            ),
        ];
        // The library knows "Ryu, the Runner" is one artist.
        let ryu = Track {
            id: TrackId::new("C:/m/Ryu, the Runner/Sol/sol.flac"),
            artist: "Ryu, the Runner".into(),
            album_artist: "Ryu, the Runner".into(),
            ..Default::default()
        };
        let r = Recap::new(&all, Period::All, &Utc, &Library::new(vec![ryu]));
        let tops: Vec<(&str, f64)> = (r.artists.iter())
            .map(|t| (t.name.as_str(), t.seconds))
            .collect();
        assert_eq!(tops, [("Ryu, the Runner", 280.0), ("Ana", 180.0)]);
        assert_eq!(r.artist_count, 2);
    }

    #[test]
    fn days_and_years_follow_the_local_clock() {
        // Still the 31st in Brazil.
        let all = [listen("A", "B", "C", "2027-01-01T01:30:00Z", 60.0)];
        let brazil = FixedOffset::west_opt(3 * 3600).unwrap();
        let r = Recap::new(&all, Period::Year(2026), &brazil, &Library::default());
        assert_eq!((r.plays, r.hours[22]), (1, 60.0));
        let today = NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        assert_eq!(
            periods(&all, &brazil, today),
            [
                Period::Month(2027, 1),
                Period::Year(2027),
                Period::Year(2026),
                Period::All
            ]
        );
    }

    #[test]
    fn a_moved_file_is_found_by_name() {
        let all = [listen("Maré", "Ana", "Céu", "2026-03-01T10:00:00Z", 180.0)];
        let mut r = Recap::new(&all, Period::All, &Utc, &Library::default());
        let moved = Track {
            id: TrackId::new("C:/other/mare.flac"),
            title: "Maré".into(),
            artist: "Ana".into(),
            album_artist: "Ana".into(),
            ..Default::default()
        };
        r.find(&[&Library::default(), &Library::new(vec![moved.clone()])]);
        assert_eq!(r.songs[0].track.as_ref().unwrap().id, moved.id);
        r.find(&[&Library::default()]);
        assert!(r.songs[0].track.is_none());
    }
}
