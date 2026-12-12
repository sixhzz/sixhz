//! The "Retrospectiva" page: what was listened to, told in cards.

use crate::app::{Action, App, View};
use crate::library::Library;
use crate::listens::{self, Period, Recap, Top};
use crate::source::TrackId;
use crate::widgets::*;
use chrono::{Datelike, Local, NaiveDate};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Key, Label, Layout, Rect, RichText, Sense, Ui,
    UiBuilder, Vec2, pos2, vec2,
};
use std::sync::Arc;

const MONTHS: [&str; 12] = [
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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Card {
    Minutes,
    Song,
    Songs,
    Artists,
    Albums,
    When,
    Summary,
}

impl Card {
    /// The background and the ink that is read on it.
    fn colors(self) -> (Color32, Color32) {
        let t = theme();
        if t.cards == [t.bg; 2] {
            // A theme without large bright areas: the colour goes to the ink.
            let ink = match self {
                Card::Minutes => t.accent,
                Card::Artists => t.gold,
                _ => t.text,
            };
            return (t.bg, ink);
        }
        match self {
            Card::Minutes => (t.accent, t.on_accent),
            Card::Song | Card::Albums => (t.cards[0], t.on_card),
            Card::Songs => (t.cards[1], t.on_card),
            Card::Artists => (t.gold, t.on_accent),
            Card::When | Card::Summary => (t.surface, t.text),
        }
    }
}

/// What the page shows, worked out once and kept until something changes.
struct Shown {
    period: Period,
    today: NaiveDate,
    listens: usize,
    lib: Arc<Library>,
    periods: Vec<Period>,
    recap: Recap,
}

#[derive(Default)]
pub struct RecapPage {
    /// `None` is the current year.
    period: Option<Period>,
    card: usize,
    shown: Option<Shown>,
}

/// The measures of one card: everything grows with the window.
#[derive(Clone, Copy)]
struct Look {
    scale: f32,
    ink: Color32,
    soft: Color32,
}

impl Look {
    /// A font size, never too small to read.
    fn size(self, size: f32) -> f32 {
        (size * self.scale).round().max(12.0)
    }

    /// A distance, on whole pixels.
    fn gap(self, size: f32) -> f32 {
        (size * self.scale).round()
    }

    fn text(self, text: impl Into<String>, size: f32) -> RichText {
        RichText::new(text).size(self.size(size)).color(self.soft)
    }

    fn strong(self, text: impl Into<String>, size: f32) -> RichText {
        let font = bold(self.size(size));
        RichText::new(text).font(font).color(self.ink)
    }

    fn big(self, text: impl Into<String>, size: f32) -> RichText {
        let font = serif(self.size(size));
        RichText::new(text).font(font).color(self.ink)
    }
}

impl App {
    pub fn recap_page(&mut self, ui: &mut Ui) {
        let today = Local::now().date_naive();
        let period = self.recap.period.unwrap_or(Period::Year(today.year()));
        // Taken out while it is drawn, because covers need the rest of the app.
        let shown = match self.recap.shown.take() {
            Some(s)
                if s.period == period
                    && s.today == today
                    && s.listens == self.listens.len()
                    && Arc::ptr_eq(&s.lib, &self.lib) =>
            {
                s
            }
            _ => {
                let mut recap = Recap::new(&self.listens, period, &Local, &self.lib);
                recap.find(&self.lib);
                Shown {
                    period,
                    today,
                    listens: self.listens.len(),
                    lib: self.lib.clone(),
                    periods: listens::periods(&self.listens, &Local, today),
                    recap,
                }
            }
        };

        ui.horizontal(|ui| {
            ui.label(RichText::new("Retrospectiva").font(serif(32.0)));
            ui.add_space(12.0);
            for &p in &shown.periods {
                let label = match p {
                    Period::Month(..) => "Este mês".into(),
                    Period::Year(y) => y.to_string(),
                    Period::All => "Tudo".into(),
                };
                let ink = if p == period {
                    theme().text
                } else {
                    theme().muted
                };
                let text = RichText::new(label).font(bold(14.0)).color(ink);
                if ui.selectable_label(p == period, text).clicked() {
                    self.recap.period = Some(p);
                    self.recap.card = 0;
                }
            }
        });
        ui.add_space(8.0);

        if shown.recap.songs.is_empty() {
            let text = if self.listens.is_empty() {
                "Ouça algumas músicas e volte aqui. Cada uma entra na conta quando acaba ou quando \
                 você passa para outra."
            } else {
                "Nenhuma música ouvida nesse período. Uma música conta a partir de 30 segundos."
            };
            ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
        } else {
            self.recap_cards(ui, &shown);
        }
        self.recap.shown = Some(shown);
    }

    fn recap_cards(&mut self, ui: &mut Ui, shown: &Shown) {
        let r = &shown.recap;
        let mut cards = vec![Card::Minutes, Card::Song, Card::Songs, Card::Artists];
        if !r.albums.is_empty() {
            cards.push(Card::Albums);
        }
        cards.extend([Card::When, Card::Summary]);
        let last = cards.len() - 1;
        let at = self.recap.card.min(last);
        let card = cards[at];
        let (fill, ink) = card.colors();

        let room = ui.available_rect_before_wrap();
        let panel = Rect::from_min_max(room.min, room.max - vec2(0.0, 20.0));
        ui.painter().rect_filled(panel, 16.0, fill);
        if fill == theme().bg {
            let edge = egui::Stroke::new(1.0, theme().line);
            ui.painter()
                .rect_stroke(panel, 16.0, edge, egui::StrokeKind::Inside);
        }
        let look = Look {
            scale: (panel.height() / 560.0)
                .min(panel.width() / 860.0)
                .clamp(0.55, 1.3),
            ink,
            soft: ink.lerp_to_gamma(fill, 0.22),
        };
        let pad = look.gap(40.0);

        let mut go = None;
        // One mark per card, which also takes you there.
        let width = (panel.width() - 2.0 * pad + 6.0) / cards.len() as f32;
        for i in 0..cards.len() {
            let hit = Rect::from_min_size(
                pos2(panel.left() + pad + width * i as f32, panel.top() + 8.0),
                vec2(width - 6.0, 24.0),
            );
            let response = ui.interact(hit, ui.scope_id().with(("card", i)), Sense::click());
            let bar = Rect::from_center_size(hit.center(), vec2(hit.width(), 4.0));
            let strength = if i <= at {
                1.0
            } else if response.hovered() {
                0.6
            } else {
                0.3
            };
            let color = fill.lerp_to_gamma(ink, strength);
            ui.painter().rect_filled(bar, 2.0, color);
            if as_button(ui, response, &format!("Cartão {}", i + 1)).clicked() {
                go = Some(i);
            }
        }

        let foot = 44.0;
        let inner = Rect::from_min_max(
            panel.min + vec2(pad, 44.0),
            panel.max - vec2(pad, foot + 10.0),
        );
        let builder = UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Min))
            .id_salt(("card", at));
        let mut page = ui.new_child(builder);
        page.set_clip_rect(panel.intersect(ui.clip_rect()));
        page.spacing_mut().item_spacing.y = 4.0;
        match card {
            Card::Minutes => minutes(&mut page, shown, look, panel),
            Card::Song => self.recap_song(&mut page, &r.songs[0], look),
            Card::Songs => {
                page.label(look.big("As músicas que você mais ouviu", 32.0));
                self.recap_list(&mut page, &r.songs, look, card);
            }
            Card::Artists => {
                let text = format!("Seu artista número 1 é {}", r.artists[0].name);
                page.add(Label::new(look.big(text, 32.0)).truncate());
                self.recap_list(&mut page, &r.artists, look, card);
            }
            Card::Albums => {
                page.label(look.big("Os álbuns que mais tocaram", 32.0));
                self.recap_list(&mut page, &r.albums, look, card);
            }
            Card::When => when(&mut page, shown, look),
            Card::Summary => summary(&mut page, shown, look),
        }

        let bottom = Rect::from_min_max(
            pos2(panel.left() + pad, panel.bottom() - foot - 8.0),
            pos2(panel.right() - pad, panel.bottom() - 8.0),
        );
        let builder = UiBuilder::new()
            .max_rect(bottom)
            .layout(Layout::right_to_left(Align::Center))
            .id_salt("cards-foot");
        let mut foot = ui.new_child(builder);
        foot.add_enabled_ui(at < last, |ui| {
            if arrow(ui, icon::RIGHT, ink, "Próximo cartão") {
                go = Some(at + 1);
            }
        });
        foot.add_enabled_ui(at > 0, |ui| {
            if arrow(ui, icon::LEFT, ink, "Cartão anterior") {
                go = Some(at - 1);
            }
        });
        if card == Card::Songs {
            foot.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let tracks: Vec<_> = r.songs.iter().filter_map(|t| t.track.clone()).collect();
                if tracks.is_empty() {
                    return;
                }
                if filled_button(ui, icon::PLAY, "Tocar as mais ouvidas", ink, fill).clicked() {
                    self.actions.push(Action::Play(tracks.clone(), 0));
                }
                if ui.available_width() > 190.0
                    && outline_button(ui, icon::ADD, "Criar playlist", ink, look.soft).clicked()
                {
                    let ids = tracks.iter().map(|t| t.id.clone()).collect();
                    self.actions.push(Action::AskNewPlaylist(ids));
                }
            });
        }

        if !ui.ctx().egui_wants_keyboard_input() {
            let pressed = |key| ui.input(|i| i.modifiers.is_none() && i.key_pressed(key));
            if pressed(Key::ArrowRight) && at < last {
                go = Some(at + 1);
            } else if pressed(Key::ArrowLeft) && at > 0 {
                go = Some(at - 1);
            }
        }
        self.recap.card = go.unwrap_or(at);
    }

    fn recap_cover(&mut self, ui: &Ui, rect: Rect, radius: f32, top: &Top) {
        let lib = self.lib.clone();
        let key: Option<&TrackId> = top.track.as_ref().map(|t| {
            lib.album_of(&t.id)
                .map_or(&t.id, |i| lib.albums[i].cover_key())
        });
        match key {
            Some(key) => self.cover(ui, rect, radius, key, &top.name),
            None => blank_cover(ui.painter(), rect, radius, &top.name),
        }
    }

    fn recap_song(&mut self, ui: &mut Ui, song: &Top, look: Look) {
        let area = ui.max_rect();
        let size = (area.width() * 0.4).min(area.height());
        let cover = Rect::from_min_size(
            pos2(area.left(), area.center().y - size / 2.0),
            Vec2::splat(size),
        );
        self.recap_cover(ui, cover, 10.0, song);
        let side = Rect::from_min_max(
            pos2(cover.right() + 36.0 * look.scale, cover.top()),
            pos2(area.right(), cover.bottom()),
        );
        ui.scope_builder(UiBuilder::new().max_rect(side), |ui| {
            ui.add_space((size * 0.12).round());
            ui.label(look.strong("Sua música mais ouvida", 18.0));
            ui.add_space(look.gap(6.0));
            let chars = song.name.chars().count();
            let title = if chars > 24 { 36.0 } else { 52.0 };
            ui.add(Label::new(look.big(&song.name, title)).wrap());
            ui.add(Label::new(look.text(&song.artist, 18.0)).truncate());
            ui.add_space(look.gap(14.0));
            let text = format!(
                "Tocou {}, {} no total",
                count(song.plays, "vez", "vezes"),
                long_time(song.seconds)
            );
            ui.add(Label::new(look.strong(text, 18.0)).wrap());
            ui.add_space(look.gap(12.0));
            if let Some(track) = &song.track
                && filled_button(ui, icon::PLAY, "Tocar de novo", look.ink, theme().cards[0])
                    .clicked()
            {
                self.actions.push(Action::Play(vec![track.clone()], 0));
            }
        });
    }

    fn recap_list(&mut self, ui: &mut Ui, tops: &[Top], look: Look, card: Card) {
        ui.add_space(look.gap(8.0));
        let area = ui.available_rect_before_wrap();
        let height = (area.height() / 5.0).min(84.0);
        for (i, top) in tops.iter().take(5).enumerate() {
            let rect = Rect::from_min_size(
                area.min + vec2(0.0, height * i as f32),
                vec2(area.width(), height),
            );
            let response = ui.interact(rect, ui.scope_id().with(("top", i)), Sense::click());
            if top.track.is_some() && (response.hovered() || response.has_focus()) {
                let fill = look.ink.gamma_multiply(0.1);
                ui.painter()
                    .rect_filled(rect.expand2(vec2(8.0, 0.0)), 8.0, fill);
            }
            let y = rect.center().y;
            let number = 44.0 * look.scale;
            ui.painter().text(
                pos2(rect.left(), y),
                Align2::LEFT_CENTER,
                i + 1,
                serif(30.0 * look.scale),
                look.ink,
            );
            let size = height - 10.0;
            let cover = Rect::from_min_size(
                pos2(rect.left() + number, y - size / 2.0),
                Vec2::splat(size),
            );
            let radius = if card == Card::Artists {
                size / 2.0
            } else {
                5.0
            };
            self.recap_cover(ui, cover, radius, top);
            let times = count(top.plays, "vez", "vezes");
            let (value, about) = match card {
                Card::Artists => (long_time(top.seconds), format!("{times} no total")),
                _ => (times, top.artist.clone()),
            };
            let end = ui.painter().text(
                pos2(rect.right(), y),
                Align2::RIGHT_CENTER,
                value,
                bold(look.size(17.0)),
                look.ink,
            );
            let x = cover.right() + 14.0;
            let width = end.left() - x - 16.0;
            let (name, small) = (look.size(19.0).max(13.0), look.size(14.5));
            let top_y = y - (name + small) * 0.68;
            let p = ui.painter();
            line(p, pos2(x, top_y), width, &top.name, bold(name), look.ink);
            let below = pos2(x, top_y + name * 1.3);
            line(p, below, width, &about, body(small), look.soft);
            let Some(track) = &top.track else { continue };
            let (label, action) = match card {
                Card::Artists => (
                    format!("Abrir {}", top.name),
                    Action::Go(View::Artist(top.name.clone())),
                ),
                Card::Albums => (
                    format!("Abrir {}", top.name),
                    Action::Go(View::Album(track.id.clone())),
                ),
                _ => (
                    format!("Tocar {}", top.name),
                    Action::Play(vec![track.clone()], 0),
                ),
            };
            if as_button(ui, response, &label).clicked() {
                self.actions.push(action);
            }
        }
    }
}

/// The usual icon button has a dark background, which hides a dark arrow.
fn arrow(ui: &mut Ui, symbol: &str, ink: Color32, label: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::click());
    let on = ui.is_enabled();
    if on && (response.hovered() || response.has_focus()) {
        let fill = ink.gamma_multiply(0.16);
        ui.painter().circle_filled(rect.center(), 18.0, fill);
    }
    let color = if on { ink } else { ink.gamma_multiply(0.3) };
    let font = glyph(16.0);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, symbol, font, color);
    as_button(ui, response, label)
        .on_hover_text(label)
        .clicked()
}

/// "2 de março", with the year when the period does not say it.
fn date(day: NaiveDate, period: Period) -> String {
    let text = format!("{} de {}", day.day(), MONTHS[day.month0() as usize]);
    match period {
        Period::All => format!("{text} de {}", day.year()),
        _ => text,
    }
}

fn minutes_heard(seconds: f64) -> u64 {
    (seconds / 60.0).round().max(1.0) as u64
}

/// 12345 as "12.345".
fn thousands(n: u64) -> String {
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

fn minutes(ui: &mut Ui, shown: &Shown, look: Look, panel: Rect) {
    let r = &shown.recap;
    // The app's mark, large, in the corner.
    let (fill, _) = Card::Minutes.colors();
    let unit = (panel.height() * 0.75).min(panel.width() * 0.42);
    let center = pos2(
        panel.right() - look.gap(40.0) - unit * 0.465,
        panel.center().y,
    );
    for i in 0..6 {
        let v = (std::f32::consts::TAU * (i as f32 + 0.5) / 6.0).sin();
        let (top, bottom) = if v > 0.0 {
            (-0.44 * v, 0.06)
        } else {
            (-0.06, -0.44 * v)
        };
        let x = (i as f32 - 2.5) * 0.165;
        let bar = Rect::from_min_max(
            center + vec2(x - 0.0525, top) * unit,
            center + vec2(x + 0.0525, bottom) * unit,
        );
        let color = fill.lerp_to_gamma(theme().gold, 0.55);
        ui.painter().rect_filled(bar, 0.0525 * unit, color);
    }
    let when = match shown.period {
        Period::Month(_, m) => format!("Em {}, você ouviu", MONTHS[m as usize - 1]),
        Period::Year(y) => format!("Em {y}, você ouviu"),
        Period::All => match r.first_day {
            Some(day) => format!("Desde {}, você ouviu", date(day, Period::All)),
            None => "Você ouviu".into(),
        },
    };
    let n = minutes_heard(r.seconds);
    let spare = ui.available_height() - 310.0 * look.scale;
    ui.add_space((spare / 2.0).max(0.0).round());
    ui.label(look.strong(when, 22.0));
    ui.label(look.big(thousands(n), 128.0));
    let unit = if n == 1 { "minuto" } else { "minutos" };
    ui.label(look.big(format!("{unit} de música"), 34.0));
    ui.add_space(look.gap(16.0));
    let text = format!(
        "{} de {}, tocadas {}",
        count(r.song_count, "música", "músicas"),
        count(r.artist_count, "artista", "artistas"),
        count(r.plays, "vez", "vezes"),
    );
    ui.add(Label::new(look.strong(text, 18.0)).wrap());
}

fn when(ui: &mut Ui, shown: &Shown, look: Look) {
    let r = &shown.recap;
    let parts = ["de madrugada", "de manhã", "à tarde", "à noite"];
    let part = |i: usize| r.hours[i * 6..i * 6 + 6].iter().sum::<f64>();
    let best = (0..4)
        .max_by(|&a, &b| part(a).total_cmp(&part(b)))
        .unwrap_or(0);
    ui.label(look.big(format!("Você ouve mais {}", parts[best]), 32.0));
    ui.label(look.text("Tempo ouvido em cada hora do dia", 15.0));

    let area = ui.available_rect_before_wrap();
    let facts = look.gap(62.0).max(44.0);
    let plot = Rect::from_min_max(
        area.min + vec2(0.0, look.gap(30.0).max(20.0)),
        area.max - vec2(0.0, facts + look.gap(50.0).max(34.0)),
    );
    let most = r.hours.iter().copied().fold(0.0, f64::max);
    let peak = r.hours.iter().position(|&h| h == most).unwrap_or(0);
    let step = plot.width() / 24.0;
    let small = body(look.size(13.0));
    for (hour, &heard) in r.hours.iter().enumerate() {
        let column = Rect::from_min_size(
            pos2(plot.left() + step * hour as f32, plot.top()),
            vec2(step, plot.height()),
        );
        let response = ui.interact(column, ui.scope_id().with(("hour", hour)), Sense::hover());
        if heard > 0.0 {
            let height = (plot.height() * (heard / most) as f32).max(3.0);
            let width = (step - 4.0).min(24.0);
            let bar = Rect::from_min_max(
                pos2(column.center().x - width / 2.0, plot.bottom() - height),
                pos2(column.center().x + width / 2.0, plot.bottom()),
            );
            let color = if response.hovered() {
                theme().accent.lerp_to_gamma(theme().text, 0.25)
            } else {
                theme().accent
            };
            let round = CornerRadius {
                nw: 4,
                ne: 4,
                sw: 0,
                se: 0,
            };
            ui.painter().rect_filled(bar, round, color);
            if hour == peak {
                // Kept inside the plot when the busiest hour is at one of its ends.
                let galley =
                    ui.painter()
                        .layout_no_wrap(long_time(heard), bold(look.size(13.5)), look.ink);
                let half = galley.size().x / 2.0;
                let x = (column.center().x).clamp(plot.left() + half, plot.right() - half);
                let at = pos2(x - half, bar.top() - galley.size().y - 3.0);
                ui.painter().galley(at, galley, look.ink);
            }
            response.on_hover_text(format!("{hour}h às {}h: {}", hour + 1, long_time(heard)));
        }
        if hour.is_multiple_of(6) {
            ui.painter().text(
                pos2(column.center().x, plot.bottom() + 6.0),
                Align2::CENTER_TOP,
                format!("{hour}h"),
                small.clone(),
                look.soft,
            );
        }
    }
    let axis = egui::Stroke::new(1.0, look.ink.gamma_multiply(0.25));
    ui.painter().hline(plot.x_range(), plot.bottom(), axis);

    let mut items = vec![(count(r.days, "dia", "dias"), "com música".to_string())];
    items.push((
        count(r.streak, "dia", "dias"),
        "seguidos, a maior sequência".into(),
    ));
    if let Some((day, heard)) = r.best_day {
        items.push((
            date(day, shown.period),
            format!("foi o recorde: {}", long_time(heard)),
        ));
    }
    let width = area.width() / items.len() as f32;
    for (i, (value, about)) in items.iter().enumerate() {
        let at = pos2(area.left() + width * i as f32, area.bottom() - facts);
        let font = serif((26.0 * look.scale).max(16.0));
        let p = ui.painter();
        let used = line(p, at, width - 12.0, value, font, look.ink);
        let below = pos2(at.x, used.bottom() + 2.0);
        line(p, below, width - 12.0, about, small.clone(), look.soft);
    }
}

fn summary(ui: &mut Ui, shown: &Shown, look: Look) {
    let r = &shown.recap;
    let name = match shown.period {
        Period::Month(y, m) => format!("{} de {y}", MONTHS[m as usize - 1]),
        Period::Year(y) => y.to_string(),
        Period::All => "todo o tempo".into(),
    };
    ui.label(look.big(format!("Seu resumo de {name}"), 32.0));
    ui.add_space(look.gap(10.0));
    let area = ui.available_rect_before_wrap();
    let number = |n: u64, one, many| (thousands(n), if n == 1 { one } else { many });
    let numbers = [
        number(minutes_heard(r.seconds), "minuto", "minutos"),
        number(r.song_count as u64, "música", "músicas"),
        number(r.artist_count as u64, "artista", "artistas"),
        number(r.days as u64, "dia com música", "dias com música"),
    ];
    let width = area.width() / numbers.len() as f32;
    let mut bottom = area.top();
    for (i, (value, about)) in numbers.iter().enumerate() {
        let at = pos2(area.left() + width * i as f32, area.top());
        let p = ui.painter();
        let font = serif(44.0 * look.scale);
        let used = line(p, at, width - 8.0, value, font, theme().accent);
        let below = pos2(at.x, used.bottom());
        let font = body(look.size(14.5));
        bottom = line(p, below, width - 8.0, about, font, look.soft).bottom();
    }
    bottom += 22.0 * look.scale;
    let half = area.width() / 2.0;
    for (i, (title, tops)) in [("Músicas", &r.songs), ("Artistas", &r.artists)]
        .into_iter()
        .enumerate()
    {
        let x = area.left() + half * i as f32;
        let p = ui.painter();
        let font = bold(look.size(15.0));
        let mut y = line(p, pos2(x, bottom), half, title, font, look.soft).bottom();
        let row = ((area.bottom() - y) / 5.0).min(40.0 * look.scale);
        let font = bold((19.0 * look.scale).min(row * 0.72));
        for (n, top) in tops.iter().take(5).enumerate() {
            let at = pos2(x, y + 4.0);
            line(
                p,
                at,
                28.0,
                &(n + 1).to_string(),
                font.clone(),
                theme().accent,
            );
            let at = at + vec2(26.0 * look.scale.max(0.8), 0.0);
            let room = half - 50.0 * look.scale.max(0.8);
            line(p, at, room, &top.name, font.clone(), look.ink);
            y += row;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_dates_read_naturally() {
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(1234), "1.234");
        assert_eq!(thousands(1234567), "1.234.567");
        let day = NaiveDate::from_ymd_opt(2026, 3, 2).unwrap();
        assert_eq!(date(day, Period::Year(2026)), "2 de março");
        assert_eq!(date(day, Period::All), "2 de março de 2026");
    }
}
