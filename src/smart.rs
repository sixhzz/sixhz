//! The playlists that make themselves from a rule, as the most played of the month. Nothing of them
//! is saved: they come from the library and from what was heard, each time they are shown. The PC
//! and the phone are built from this file.

use crate::library::{Grade, Track, fold};
use crate::listens::Listen;
use crate::source::TrackId;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const DAY: u64 = 24 * 60 * 60;
/// "Do mês" is the last 30 days, so that the list is not empty when a month begins.
const MONTH: u64 = 30 * DAY;
/// Not heard for this long is forgotten.
const FORGOTTEN: u64 = 90 * DAY;
/// Plays that make a song one the listener liked.
const LIKED: usize = 3;
/// The longest list of the most played, or of the newest.
const MOST: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rule {
    All,
    MonthTop,
    AllTop,
    Never,
    Added,
    Forgotten,
    Stars,
    HiRes,
}

pub const RULES: [Rule; 8] = [
    Rule::All,
    Rule::MonthTop,
    Rule::AllTop,
    Rule::Never,
    Rule::Added,
    Rule::Forgotten,
    Rule::Stars,
    Rule::HiRes,
];

impl Rule {
    pub fn name(self) -> &'static str {
        match self {
            Rule::All => "Todas as músicas",
            Rule::MonthTop => "Mais tocadas do mês",
            Rule::AllTop => "Mais tocadas de sempre",
            Rule::Never => "Nunca ouvidas",
            Rule::Added => "Adicionadas recentemente",
            Rule::Forgotten => "Esquecidas",
            Rule::Stars => "Com 4 ou 5 estrelas",
            Rule::HiRes => "Em alta resolução",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Rule::All => "A biblioteca inteira. As novas entram sozinhas",
            Rule::MonthTop => "O que você mais ouviu nos últimos 30 dias",
            Rule::AllTop => "O que você mais ouviu até hoje",
            Rule::Never => "As mais novas na biblioteca primeiro",
            Rule::Added => "As últimas 100 que chegaram à biblioteca",
            Rule::Forgotten => "Você ouvia bastante, mas não ouve há 3 meses",
            Rule::Stars => "As notas mais altas primeiro",
            Rule::HiRes => "Acima de 16 bits ou de 48 kHz",
        }
    }

    /// What its page says while nothing fits.
    pub fn empty(self) -> &'static str {
        match self {
            Rule::MonthTop | Rule::AllTop => {
                "Ouça algumas músicas. Cada uma conta a partir de 30 segundos."
            }
            Rule::Never => "Você já ouviu todas as músicas da biblioteca.",
            Rule::All | Rule::Added | Rule::HiRes => {
                "Nenhuma música da biblioteca entra nesta lista."
            }
            Rule::Forgotten => "Nenhuma música que você ouvia ficou esquecida.",
            Rule::Stars => "Dê 4 ou 5 estrelas a uma música para ela aparecer aqui.",
        }
    }
}

type Song = (String, String);

/// When each song was played.
#[derive(Default)]
pub struct Plays {
    songs: HashMap<Song, Vec<u64>>,
    /// What each file was called when it was last heard, for when its tags are corrected.
    names: HashMap<TrackId, Song>,
    total: usize,
}

impl Plays {
    pub fn new<'a>(listens: impl IntoIterator<Item = &'a Listen>) -> Plays {
        let mut plays = Plays::default();
        for l in listens {
            plays.add(l);
        }
        plays
    }

    pub fn add(&mut self, l: &Listen) {
        if l.is_play() {
            let song = l.song();
            if l.id != TrackId::default() {
                self.names.insert(l.id.clone(), song.clone());
            }
            self.songs.entry(song).or_default().push(l.at);
            self.total += 1;
        }
    }

    /// Changes when something more was played.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn total(&self) -> usize {
        self.total
    }

    fn times(&self, track: &Track) -> &[u64] {
        let now = self.songs.get(&song(track));
        let before = || self.songs.get(self.names.get(&track.id)?);
        now.or_else(before).map_or(&[], |t| t)
    }

    pub fn count(&self, track: &Track) -> usize {
        self.times(track).len()
    }

    /// When it was last played.
    pub fn last(&self, track: &Track) -> Option<u64> {
        self.times(track).iter().max().copied()
    }
}

fn song(track: &Track) -> Song {
    (fold(&track.title), fold(&track.album_artist))
}

/// The tracks that fit a rule, in its order. `tracks` may have the same one twice, as when it is on
/// the phone and on the PC: the first one stays.
pub fn pick<'a>(
    rule: Rule,
    tracks: impl IntoIterator<Item = &'a Arc<Track>>,
    plays: &Plays,
    stars: impl Fn(&Track) -> u8,
    now: u64,
) -> Vec<Arc<Track>> {
    let mut seen = HashSet::new();
    let once = tracks.into_iter().filter(|t| {
        // A song on a single and on its album was heard as one song.
        let place = match rule {
            Rule::MonthTop | Rule::AllTop | Rule::Never | Rule::Forgotten => Default::default(),
            _ => (fold(&t.album), t.disc, t.number),
        };
        seen.insert((song(t), place))
    });
    // What each is ordered by, the largest first, and None for those that do not fit.
    let order = |t: &Track| -> Option<(u64, u64)> {
        let times = plays.times(t);
        let last = plays.last(t).unwrap_or(0);
        let some = |n: usize| (n > 0).then_some((n as u64, last));
        match rule {
            Rule::All => Some((0, 0)),
            Rule::MonthTop => some(times.iter().filter(|&&at| at + MONTH > now).count()),
            Rule::AllTop => some(times.len()),
            Rule::Never => times.is_empty().then_some((t.added, 0)),
            Rule::Added => Some((t.added, 0)),
            Rule::Forgotten => (times.len() >= LIKED && last + FORGOTTEN < now)
                .then_some((times.len() as u64, last)),
            Rule::Stars => Some((stars(t).into(), 0)).filter(|s| s.0 >= 4),
            Rule::HiRes => (t.grade() == Grade::HiRes).then_some((0, 0)),
        }
    };
    let mut fit: Vec<((u64, u64), &Arc<Track>)> =
        once.filter_map(|t| Some((order(t)?, t))).collect();
    // Stable: an album keeps the order of its tracks.
    fit.sort_by_key(|f| std::cmp::Reverse(f.0));
    if matches!(rule, Rule::MonthTop | Rule::AllTop | Rule::Added) {
        fit.truncate(MOST);
    }
    fit.into_iter().map(|f| f.1.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000;

    fn track(title: &str, added: u64) -> Arc<Track> {
        Arc::new(Track {
            id: TrackId::new(format!("/{title}.flac")),
            title: title.into(),
            artist: "Ana".into(),
            album_artist: "Ana".into(),
            album: "Céu".into(),
            seconds: 200.0,
            rate: 44_100,
            bits: Some(16),
            codec: "FLAC".into(),
            added,
            ..Default::default()
        })
    }

    fn heard(track: &Track, days: &[u64]) -> Vec<Listen> {
        let listen = |d: &u64| Listen {
            heard: 100.0,
            ..Listen::new(track, NOW - d * DAY)
        };
        days.iter().map(listen).collect()
    }

    fn titles(rule: Rule, tracks: &[Arc<Track>], plays: &Plays) -> Vec<String> {
        let stars = |t: &Track| if t.title == "c" { 5 } else { 3 };
        let found = pick(rule, tracks, plays, stars, NOW);
        found.iter().map(|t| t.title.clone()).collect()
    }

    #[test]
    fn each_rule_picks_its_songs_in_order() {
        let mut high = (*track("d", 4)).clone();
        (high.bits, high.rate) = (Some(24), 96_000);
        let tracks = [track("a", 1), track("b", 2), track("c", 3), Arc::new(high)];
        let mut listens = heard(&tracks[0], &[100, 120, 130, 140]);
        listens.extend(heard(&tracks[1], &[1, 2]));
        listens.extend(heard(&tracks[2], &[5, 200]));
        // Skipped at once: that is not a play.
        listens.push(Listen {
            heard: 6.0,
            ..Listen::new(&tracks[3], NOW)
        });
        let plays = Plays::new(&listens);
        assert_eq!(plays.total(), 8);
        assert_eq!(titles(Rule::All, &tracks, &plays), ["a", "b", "c", "d"]);
        assert_eq!(titles(Rule::MonthTop, &tracks, &plays), ["b", "c"]);
        assert_eq!(titles(Rule::AllTop, &tracks, &plays), ["a", "b", "c"]);
        assert_eq!(titles(Rule::Never, &tracks, &plays), ["d"]);
        assert_eq!(titles(Rule::Added, &tracks, &plays), ["d", "c", "b", "a"]);
        assert_eq!(titles(Rule::Forgotten, &tracks, &plays), ["a"]);
        assert_eq!(titles(Rule::Stars, &tracks, &plays), ["c"]);
        assert_eq!(titles(Rule::HiRes, &tracks, &plays), ["d"]);
    }

    #[test]
    fn a_song_is_listed_once_and_keeps_its_plays_when_its_tags_change() {
        let here = track("a", 1);
        let there = Arc::new(Track {
            id: TrackId::new("pc:0123456789abcdef"),
            ..(*here).clone()
        });
        let plays = Plays::new(&heard(&here, &[1]));
        let both = [here.clone(), there];
        let found = pick(Rule::AllTop, &both, &plays, |_| 0, NOW);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, here.id);
        let fixed = Track {
            title: "Céu azul".into(),
            ..(*here).clone()
        };
        assert_eq!(plays.count(&fixed), 1);
    }
}
