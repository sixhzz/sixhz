//! The playlists that make themselves from a rule of the listener: what is in them is worked out
//! from the library each time, as in `smart.rs`. Only on the PC and in the advanced mode.

use crate::app::{Action, App, View};
use crate::library::{Grade, Library, Track, fold};
use crate::pages::{List, chip, empty, summary, title};
use crate::smart::Plays;
use crate::source::TrackId;
use crate::widgets::*;
use eframe::egui::{self, Align, Label, Layout, RichText, TextEdit, Ui};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::sync::Arc;

const DAY: u64 = 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    #[default]
    Any,
    Lossless,
    HiRes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Order {
    #[default]
    Library,
    Newest,
    MostPlayed,
    LongAgo,
    Stars,
}

/// Every part that is chosen must be true of a song. Zero, or no text, asks for nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Own {
    pub name: String,
    /// Words of the title, the artist, the album or the genre.
    pub text: String,
    /// At least so many.
    pub stars: u8,
    /// At least so many times, and 0 for never.
    pub plays: Option<u32>,
    /// Not heard for so many days, or never.
    pub silent: u32,
    /// Came to the library in the last so many days.
    pub added: u32,
    pub quality: Quality,
    pub favorites: bool,
    pub order: Order,
    pub most: u32,
}

/// The ways to choose each part.
const STARS: [(u8, &str); 6] = [
    (0, "Tanto faz"),
    (1, "Com nota"),
    (2, "2 ou mais"),
    (3, "3 ou mais"),
    (4, "4 ou mais"),
    (5, "5"),
];
const PLAYS: [(Option<u32>, &str); 6] = [
    (None, "Tanto faz"),
    (Some(0), "Nunca ouvi"),
    (Some(1), "Já ouvi"),
    (Some(3), "3 vezes ou mais"),
    (Some(10), "10 ou mais"),
    (Some(30), "30 ou mais"),
];
const SILENT: [(u32, &str); 5] = [
    (0, "Tanto faz"),
    (7, "Há 1 semana"),
    (30, "Há 1 mês"),
    (90, "Há 3 meses"),
    (365, "Há 1 ano"),
];
const ADDED: [(u32, &str); 5] = [
    (0, "Tanto faz"),
    (7, "Há até 1 semana"),
    (30, "Há até 1 mês"),
    (90, "Há até 3 meses"),
    (365, "Há até 1 ano"),
];
const QUALITY: [(Quality, &str); 3] = [
    (Quality::Any, "Tanto faz"),
    (Quality::Lossless, "Sem perda"),
    (Quality::HiRes, "Alta resolução"),
];
const FAVORITES: [(bool, &str); 2] = [(false, "Tanto faz"), (true, "Só favoritas")];
const ORDER: [(Order, &str); 5] = [
    (Order::Library, "Artista e álbum"),
    (Order::Newest, "Adicionadas por último"),
    (Order::MostPlayed, "Mais tocadas"),
    (Order::LongAgo, "Há mais tempo sem ouvir"),
    (Order::Stars, "Maiores notas"),
];
const MOST: [(u32, &str); 5] = [
    (0, "Todas"),
    (25, "25"),
    (50, "50"),
    (100, "100"),
    (500, "500"),
];

/// The songs of `tracks` that fit, in the order of the rule.
fn pick(
    rule: &Own,
    tracks: &[Arc<Track>],
    plays: &Plays,
    favorite: impl Fn(&TrackId) -> bool,
    stars: impl Fn(&Track) -> u8,
    now: u64,
) -> Vec<Arc<Track>> {
    let words = fold(&rule.text);
    let words: Vec<&str> = words.split_whitespace().collect();
    let within = |at: u64, days: u32| at + u64::from(days) * DAY >= now;
    let fits = |t: &Track| {
        let heard = plays.count(t);
        let last = plays.last(t).unwrap_or(0);
        let quality = match rule.quality {
            Quality::Any => true,
            Quality::Lossless => t.grade() != Grade::Lossy,
            Quality::HiRes => t.grade() == Grade::HiRes,
        };
        quality
            && stars(t) >= rule.stars
            && match rule.plays {
                None => true,
                Some(0) => heard == 0,
                Some(n) => heard >= n as usize,
            }
            && (rule.silent == 0 || !within(last, rule.silent))
            && (rule.added == 0 || within(t.added, rule.added))
            && (!rule.favorites || favorite(&t.id))
            && (words.is_empty() || {
                let all = [&t.title, &t.artist, &t.album_artist, &t.album, &t.genre];
                let all = fold(&all.map(String::as_str).join(" "));
                words.iter().all(|w| all.contains(w))
            })
    };
    let mut found: Vec<Arc<Track>> = tracks.iter().filter(|t| fits(t)).cloned().collect();
    // Stable: what is alike stays as in the library.
    match rule.order {
        Order::Library => {}
        Order::Newest => found.sort_by_key(|t| Reverse(t.added)),
        Order::MostPlayed => found.sort_by_cached_key(|t| Reverse(plays.count(t))),
        Order::LongAgo => found.sort_by_cached_key(|t| plays.last(t)),
        Order::Stars => found.sort_by_cached_key(|t| Reverse(stars(t))),
    }
    if rule.most > 0 {
        found.truncate(rule.most as usize);
    }
    found
}

/// The list on the page, made again when what it comes from changes.
#[derive(Default)]
pub struct OwnPage {
    made: Option<Made>,
    /// The rule being changed, by its place.
    editing: Option<usize>,
}

struct Made {
    rule: Own,
    lib: Arc<Library>,
    listens: usize,
    stars: usize,
    favorites: Vec<TrackId>,
    hour: u64,
    tracks: Vec<Arc<Track>>,
}

/// One line of the editor: a name, and what goes beside it, in as many lines as it needs.
fn row(ui: &mut Ui, name: &str, beside: impl FnOnce(&mut Ui, egui::Id)) {
    ui.horizontal_top(|ui| {
        let size = egui::vec2(170.0, 30.0);
        let left = Layout::left_to_right(Align::Center);
        let label = ui.allocate_ui_with_layout(size, left, |ui| {
            ui.set_min_size(size);
            ui.label(RichText::new(name).color(theme().muted)).id
        });
        ui.vertical(|ui| beside(ui, label.inner));
    });
}

/// One part of the rule, with its choices side by side.
fn part<T: Copy + PartialEq>(ui: &mut Ui, name: &str, now: &mut T, choices: &[(T, &str)]) {
    row(ui, name, |ui, _| {
        ui.horizontal_wrapped(|ui| {
            for (value, text) in choices {
                if chip(ui, *now == *value, text).clicked() {
                    *now = *value;
                }
            }
        });
    });
}

fn editor(ui: &mut Ui, rule: &mut Own) {
    let words = "Música, artista, álbum ou gênero";
    for (name, text, hint) in [
        ("Nome", &mut rule.name, "Nome da playlist"),
        ("Com as palavras", &mut rule.text, words),
    ] {
        row(ui, name, |ui, label| {
            let edit = TextEdit::singleline(text)
                .hint_text(hint)
                .char_limit(100)
                .desired_width(320.0);
            ui.add(edit).labelled_by(label);
        });
    }
    part(ui, "Estrelas", &mut rule.stars, &STARS);
    part(ui, "Quantas vezes ouvi", &mut rule.plays, &PLAYS);
    part(ui, "Sem ouvir", &mut rule.silent, &SILENT);
    part(ui, "Adicionadas", &mut rule.added, &ADDED);
    part(ui, "Qualidade", &mut rule.quality, &QUALITY);
    part(ui, "Favoritas", &mut rule.favorites, &FAVORITES);
    part(ui, "Ordem", &mut rule.order, &ORDER);
    part(ui, "No máximo", &mut rule.most, &MOST);
}

impl App {
    /// A new one, open to be changed.
    pub fn new_rule(&mut self) {
        let rule = Own {
            name: "Minha regra".into(),
            ..Default::default()
        };
        self.settings.rules.push(rule);
        let i = self.settings.rules.len() - 1;
        self.rules.editing = Some(i);
        self.actions.push(Action::Go(View::Own(i)));
        self.changed();
    }

    pub fn own_page(&mut self, ui: &mut Ui, lib: &Arc<Library>, i: usize) {
        let Some(mut rule) = self.settings.rules.get(i).cloned() else {
            let text = "Esta playlist automática foi excluída.";
            return empty(ui, icon::PLAYLIST, "Nada por aqui", text);
        };
        let tracks = self.own_tracks(lib, &rule);
        let about = match tracks.is_empty() {
            true => "Nenhuma música entra nesta regra agora".to_string(),
            false => format!("Pela sua regra. {}", summary(&tracks)),
        };
        title(ui, &rule.name, &about);
        let editing = self.rules.editing == Some(i);
        ui.horizontal_wrapped(|ui| {
            if !tracks.is_empty() {
                self.play_buttons(ui, &tracks);
            }
            let name = if editing { "Pronto" } else { "Mudar a regra" };
            if secondary_button(ui, icon::EDIT, name).clicked() {
                self.rules.editing = (!editing).then_some(i);
            }
            if secondary_button(ui, icon::DELETE, "Excluir").clicked() {
                self.actions.push(Action::DeleteRule(i));
            }
        });
        ui.add_space(8.0);
        if editing {
            let before = rule.clone();
            // In a small window it scrolls, and a bit of the list stays in sight.
            let high = (ui.available_height() - 110.0).max(160.0);
            egui::ScrollArea::vertical()
                .id_salt("rule")
                .max_height(high)
                .show(ui, |ui| editor(ui, &mut rule));
            if rule != before {
                self.settings.rules[i] = rule;
                self.changed();
            }
            ui.add_space(4.0);
            let text = "A lista muda sozinha com o que você ouve e com as músicas que chegam.";
            ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
            ui.add_space(8.0);
        }
        self.track_list(ui, &tracks, List::Mixed);
    }

    fn own_tracks(&mut self, lib: &Arc<Library>, rule: &Own) -> Vec<Arc<Track>> {
        let hour = crate::app::now() / 3600;
        let stars = (self.settings.ratings.values())
            .map(|s| usize::from(*s))
            .sum();
        let favorites = &self.settings.favorites;
        let fresh = self.rules.made.as_ref().is_some_and(|m| {
            (m.listens, m.stars, m.hour) == (self.listens.len(), stars, hour)
                && m.rule == *rule
                && m.favorites == *favorites
                && Arc::ptr_eq(&m.lib, lib)
        });
        if !fresh {
            let plays = Plays::new(&self.listens);
            let favorite = |id: &TrackId| favorites.contains(id);
            let of = |t: &Track| self.stars(t);
            let now = hour * 3600 + 3600;
            self.rules.made = Some(Made {
                rule: rule.clone(),
                lib: lib.clone(),
                listens: self.listens.len(),
                stars,
                favorites: favorites.clone(),
                hour,
                tracks: pick(rule, &lib.tracks, &plays, favorite, of, now),
            });
        }
        (self.rules.made.as_ref()).map_or_else(Vec::new, |m| m.tracks.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listens::Listen;

    const NOW: u64 = 1_700_000_000;

    fn track(title: &str, genre: &str, days: u64) -> Arc<Track> {
        Arc::new(Track {
            id: TrackId::new(format!("/{title}.flac")),
            title: title.into(),
            artist: "Zé Ramalho".into(),
            album: "Força Verde".into(),
            genre: genre.into(),
            rate: 44_100,
            bits: (title != "d").then_some(16),
            codec: "FLAC".into(),
            added: NOW - days * DAY,
            ..Default::default()
        })
    }

    #[test]
    fn a_song_must_fit_every_part_and_the_rule_gives_the_order() {
        let tracks = [
            track("a", "MPB", 100),
            track("b", "Rock", 3),
            track("c", "MPB", 40),
            track("d", "MPB", 1),
        ];
        let heard = |i: usize, days: u64| Listen {
            heard: 100.0,
            ..Listen::new(&tracks[i], NOW - days * DAY)
        };
        let listens = [heard(0, 50), heard(0, 60), heard(0, 90), heard(1, 2)];
        let plays = Plays::new(&listens);
        let titles = |rule: Own| {
            let favorite = |id: &TrackId| *id == tracks[2].id;
            let stars = |t: &Track| if t.title == "b" { 4 } else { 0 };
            let found = pick(&rule, &tracks, &plays, favorite, stars, NOW);
            (found.iter().map(|t| t.title.clone()))
                .collect::<Vec<_>>()
                .concat()
        };
        let any = Own::default;
        assert_eq!(titles(any()), "abcd");
        // Words in any order, without accents, over all the fields.
        let text = |text: &str| Own {
            text: text.into(),
            ..any()
        };
        assert_eq!(titles(text("mpb forca")), "acd");
        assert_eq!(titles(text("rock ze")), "b");
        assert_eq!(titles(text("nada")), "");
        assert_eq!(titles(Own { stars: 4, ..any() }), "b");
        let plays = |n| Own {
            plays: Some(n),
            ..any()
        };
        assert_eq!(
            (titles(plays(0)), titles(plays(3))),
            ("cd".into(), "a".into())
        );
        // What was never heard was not heard for that long either.
        let silent = Own {
            silent: 30,
            ..any()
        };
        assert_eq!(titles(silent.clone()), "acd");
        assert_eq!(titles(Own { added: 7, ..any() }), "bd");
        let quality = Own {
            quality: Quality::Lossless,
            ..any()
        };
        assert_eq!(titles(quality), "abc");
        let favorites = Own {
            favorites: true,
            ..any()
        };
        assert_eq!(titles(favorites), "c");
        let order = |order| Own { order, ..any() };
        assert_eq!(titles(order(Order::Newest)), "dbca");
        assert_eq!(titles(order(Order::MostPlayed)), "abcd");
        assert_eq!(titles(order(Order::LongAgo)), "cdab");
        assert_eq!(titles(order(Order::Stars)), "bacd");
        let both = Own {
            text: "mpb".into(),
            most: 2,
            order: Order::Newest,
            ..silent
        };
        assert_eq!(titles(both), "dc");
    }

    #[test]
    fn a_rule_survives_the_settings_file() {
        let rule = Own {
            name: "Esquecidas".into(),
            plays: Some(0),
            quality: Quality::HiRes,
            order: Order::LongAgo,
            ..Default::default()
        };
        let text = serde_json::to_string(&rule).unwrap();
        assert_eq!(serde_json::from_str::<Own>(&text).unwrap(), rule);
        let short = serde_json::from_str::<Own>(r#"{"name":"x"}"#).unwrap();
        assert_eq!((short.name.as_str(), short.plays), ("x", None));
    }
}
