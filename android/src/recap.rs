//! "Retrospectiva" on the phone: what was heard here and on the PC, told in cards one under the
//! other.

use crate::app::{App, Page};
use crate::files;
use crate::icons::Icon;
use crate::library::Track;
use crate::listens::{self, Listen, Period, Recap, Top, date, minutes_heard, thousands};
use crate::touch::{self, Start, chip, note, wide};
use crate::widgets::*;
use chrono::{Datelike, Local};
use eframe::egui::{self, Color32, Label, Rect, RichText, Sense, Ui, pos2, vec2};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

#[derive(Default)]
pub struct RecapPage {
    job: Option<Receiver<Vec<Listen>>>,
    listens: Option<Vec<Listen>>,
    /// None for this year.
    period: Option<Period>,
    shown: Option<Arc<(Period, Recap)>>,
}

impl App {
    pub fn open_recap(&mut self, ui: &Ui) {
        let (tx, rx) = mpsc::channel();
        let (dir, ctx) = (self.data_dir(), ui.ctx().clone());
        self.recap = RecapPage {
            job: Some(rx),
            ..Default::default()
        };
        std::thread::spawn(move || {
            let mut all = files::listens(&dir);
            let of_pc = files::listens_after(&dir, crate::lists::PC_LISTENS, 0, usize::MAX).0;
            all.extend(of_pc);
            let mut known = HashSet::new();
            all.retain(|l| known.insert(crate::sync::listen_key(l)));
            let _ = tx.send(all);
            ctx.request_repaint();
        });
        self.pages.push(Page::Recap);
    }
}

/// The background and the ink of a card, as on the PC.
fn colors(i: usize) -> (Color32, Color32) {
    let t = theme();
    if t.cards == [t.bg; 2] {
        let ink = [t.accent, t.text, t.gold][i % 3];
        return (t.surface, ink);
    }
    match i % 4 {
        0 => (t.accent, t.on_accent),
        1 => (t.cards[0], t.on_card),
        2 => (t.cards[1], t.on_card),
        _ => (t.gold, t.on_accent),
    }
}

fn card(ui: &mut Ui, i: usize, show: impl FnOnce(&mut Ui, Color32, Color32)) {
    let (fill, ink) = colors(i);
    let soft = ink.lerp_to_gamma(fill, 0.25);
    let frame = egui::Frame::new()
        .fill(fill)
        .corner_radius(16)
        .inner_margin(18);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        show(ui, ink, soft);
    });
    ui.add_space(12.0);
}

pub fn page(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Retrospectiva");
    if let Some(rx) = &app.recap.job
        && let Ok(listens) = rx.try_recv()
    {
        app.recap.listens = Some(listens);
        app.recap.job = None;
    }
    let today = Local::now().date_naive();
    let period = app.recap.period.unwrap_or(Period::Year(today.year()));
    let Some(listens) = &app.recap.listens else {
        return crate::pages::spinner(ui, "Somando o que você ouviu…");
    };
    if app.recap.shown.as_ref().is_none_or(|s| s.0 != period) {
        let lib = match app.lib.tracks.is_empty() {
            true => &app.pc_lib,
            false => &app.lib,
        };
        let mut recap = Recap::new(listens, period, &Local, lib);
        // The phone's own file is the one kept when both have the song.
        recap.find(&[&app.lib, &app.pc_lib]);
        app.recap.shown = Some(Arc::new((period, recap)));
    }
    let empty = listens.is_empty();
    let periods = listens::periods(listens, &Local, today);
    ui.horizontal_wrapped(|ui| {
        for p in periods {
            let name = match p {
                Period::Month(..) => "Este mês".into(),
                Period::Year(y) => y.to_string(),
                Period::All => "Tudo".into(),
            };
            if chip(ui, &name, p == period).clicked() {
                app.recap.period = Some(p);
            }
        }
    });
    let Some(shown) = app.recap.shown.clone() else {
        return;
    };
    let r = &shown.1;
    if r.songs.is_empty() {
        note(
            ui,
            match empty {
                true => "Ouça algumas músicas e volte aqui. Cada uma entra na conta quando acaba.",
                false => "Nenhuma música ouvida nesse período.",
            },
        );
        return;
    }
    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .id_salt("recap")
        .auto_shrink(false)
        .show(ui, |ui| cards(app, ui, r, period));
}

fn cards(app: &mut App, ui: &mut Ui, r: &Recap, period: Period) {
    card(ui, 0, |ui, ink, soft| {
        ui.label(RichText::new("Você ouviu").color(soft));
        let minutes = minutes_heard(r.seconds);
        let text = RichText::new(thousands(minutes))
            .font(serif(54.0))
            .color(ink);
        ui.add(Label::new(text).truncate());
        let unit = if minutes == 1 { "minuto" } else { "minutos" };
        let text = RichText::new(format!("{unit} de música"));
        ui.label(text.font(bold(18.0)).color(ink));
        let songs = count(r.song_count, "música diferente", "músicas diferentes");
        let artists = count(r.artist_count, "artista", "artistas");
        let text = RichText::new(format!("{songs}, de {artists}")).color(soft);
        ui.add(Label::new(text).wrap());
    });
    let width = ui.available_width();
    if wide(ui, Icon::Share, "Compartilhar em imagem", false, width).clicked() {
        app.share_recap(r, period);
    }
    ui.add_space(12.0);
    let best = &r.songs[0];
    card(ui, 1, |ui, ink, soft| {
        let text = RichText::new("Sua música mais ouvida").font(bold(16.0));
        ui.label(text.color(ink));
        let side = ui.available_width().min(340.0);
        let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
        picture(app, ui, rect, 10.0, best);
        let name = RichText::new(&best.name).font(serif(28.0)).color(ink);
        ui.add(Label::new(name).wrap());
        ui.add(Label::new(RichText::new(&best.artist).color(soft)).truncate());
        let text = format!("Tocou {}", count(best.plays, "vez", "vezes"));
        ui.label(RichText::new(text).font(bold(16.0)).color(ink));
        if response.clicked()
            && let Some(track) = &best.track
        {
            app.play(vec![track.clone()], 0);
        }
    });
    card(ui, 2, |ui, ink, soft| {
        heading(ui, "As mais ouvidas", ink);
        for (i, top) in r.songs.iter().take(5).enumerate() {
            let times = count(top.plays, "vez", "vezes");
            let about = format!("{} · {times}", top.artist);
            if line_of(app, ui, i, top, &about, (ink, soft), 5.0)
                && let Some(track) = &top.track
            {
                app.play(vec![track.clone()], 0);
            }
        }
    });
    let tracks: Vec<Arc<Track>> = r.songs.iter().filter_map(|t| t.track.clone()).collect();
    if !tracks.is_empty() {
        let width = ui.available_width();
        if wide(ui, Icon::Play, "Tocar as mais ouvidas", true, width).clicked() {
            app.play_all(tracks.clone(), Start::InOrder);
        }
        if wide(ui, Icon::Plus, "Criar playlist com elas", false, width).clicked() {
            app.add_to_list(&tracks);
        }
        ui.add_space(12.0);
    }
    card(ui, 3, |ui, ink, soft| {
        heading(ui, "Seus artistas", ink);
        for (i, top) in r.artists.iter().take(5).enumerate() {
            let heard = long_time(top.seconds);
            if line_of(app, ui, i, top, &heard, (ink, soft), 22.0) {
                app.search = top.name.clone();
                app.pages.clear();
                app.tab = crate::app::Tab::Search;
            }
        }
    });
    if !r.albums.is_empty() {
        card(ui, 1, |ui, ink, soft| {
            heading(ui, "Seus álbuns", ink);
            for (i, top) in r.albums.iter().take(5).enumerate() {
                if line_of(app, ui, i, top, &top.artist, (ink, soft), 5.0)
                    && let Some(track) = &top.track
                    && let Some(album) = app.lib.album_of(&track.id)
                {
                    app.pages.push(Page::Album(crate::app::Shelf::Phone, album));
                }
            }
        });
    }
    card(ui, 2, |ui, ink, soft| when(ui, r, period, ink, soft));
    ui.add_space(24.0);
}

fn heading(ui: &mut Ui, text: &str, ink: Color32) {
    let text = RichText::new(text).font(serif(24.0)).color(ink);
    ui.add(Label::new(text).wrap());
}

fn picture(app: &mut App, ui: &Ui, rect: Rect, radius: f32, top: &Top) {
    match &top.track {
        Some(track) => app.cover(ui, rect, radius, &track.id, &top.name),
        None => blank_cover(ui.painter(), rect, radius, &top.name),
    }
}

/// One of the five, with its picture. True when tapped.
fn line_of(
    app: &mut App,
    ui: &mut Ui,
    i: usize,
    top: &Top,
    about: &str,
    (ink, soft): (Color32, Color32),
    radius: f32,
) -> bool {
    let size = vec2(ui.available_width(), 56.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let middle = rect.center().y;
    let number = pos2(rect.left(), middle);
    let align = egui::Align2::LEFT_CENTER;
    (ui.painter()).text(number, align, i + 1, serif(22.0), ink);
    let cover = Rect::from_min_size(pos2(rect.left() + 26.0, middle - 22.0), vec2(44.0, 44.0));
    picture(app, ui, cover, radius, top);
    let left = cover.right() + 12.0;
    let room = rect.right() - left;
    let p = ui.painter();
    line(
        p,
        pos2(left, middle - 20.0),
        room,
        &top.name,
        bold(16.0),
        ink,
    );
    line(p, pos2(left, middle + 2.0), room, about, body(14.0), soft);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &top.name));
    response.clicked()
}

fn when(ui: &mut Ui, r: &Recap, period: Period, ink: Color32, soft: Color32) {
    heading(ui, "Quando você ouve", ink);
    let size = vec2(ui.available_width(), 90.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let most = r.hours.iter().copied().fold(1.0, f64::max);
    let width = rect.width() / 24.0;
    for (h, seconds) in r.hours.iter().enumerate() {
        let height = (seconds / most) as f32 * rect.height();
        let x = rect.left() + h as f32 * width;
        let bar = Rect::from_min_max(
            pos2(x + 1.5, rect.bottom() - height.max(2.0)),
            pos2(x + width - 1.5, rect.bottom()),
        );
        ui.painter().rect_filled(bar, 2.0, ink);
    }
    let (under, _) = ui.allocate_exact_size(vec2(size.x, 18.0), Sense::hover());
    for hour in [0, 6, 12, 18] {
        let at = pos2(under.left() + hour as f32 * width, under.center().y);
        let align = egui::Align2::LEFT_CENTER;
        (ui.painter()).text(at, align, format!("{hour}h"), body(12.5), soft);
    }
    let mut facts = vec![format!("Música em {}", count(r.days, "dia", "dias"))];
    if r.streak > 1 {
        facts.push(format!("{} dias seguidos, sua maior sequência", r.streak));
    }
    if let Some((day, seconds)) = r.best_day {
        let (day, long) = (date(day, period), long_time(seconds));
        facts.push(format!("O dia com mais música: {day}, {long}"));
    }
    for fact in facts {
        ui.add(Label::new(RichText::new(fact).color(ink)).wrap());
    }
}
