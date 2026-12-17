//! The page of the phone with the accounts of Qobuz and Tidal: `streaming.rs`.

use crate::app::{App, Page};
use crate::bridge;
use crate::icons::Icon;
use crate::pages::{ROW, rows_from, spinner};
use crate::qobuz;
use crate::social::field;
use crate::streaming::{Album, Desk, Service, Song, Tab};
use crate::tidal;
use crate::touch::{self, chip, choice, icon_button, note, pill, play_all, row};
use crate::widgets::*;
use eframe::egui::{self, Rect, RichText, ScrollArea, Sense, Ui, pos2, vec2};
use std::ops::Range;
use std::time::Duration;

/// The row of the settings page.
pub fn settings(app: &mut App, ui: &mut Ui) {
    let open: Vec<&str> = (Service::ALL.iter())
        .filter(|s| Desk::new(**s).who().is_some())
        .map(|s| s.name())
        .collect();
    let state = match open.is_empty() {
        true => "Entrar com a sua conta".to_string(),
        false => format!("Conectado: {}", open.join(" e ")),
    };
    if choice(ui, Icon::Path, "Qobuz e Tidal", &state, false).clicked() {
        app.pages.push(Page::Streaming);
    }
}

fn failed(ui: &mut Ui, why: &str) {
    let text = RichText::new(why).color(theme().accent);
    ui.add(egui::Label::new(text).wrap());
}

pub fn page(app: &mut App, ui: &mut Ui) {
    let i = app.service as usize;
    // Taken out while it is drawn, because covers need the rest of the app.
    let mut desk = std::mem::take(&mut app.desks[i]);
    desk.service = app.service;
    desk.update();
    if desk.busy() {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
    if let Some((album, songs)) = desk.album.take() {
        if inside(app, ui, &desk, &album, &songs) {
            desk.album = Some((album, songs));
        }
        app.desks[i] = desk;
        return;
    }
    touch::title(ui, "Streaming");
    ui.horizontal(|ui| {
        for service in Service::ALL {
            if chip(ui, service.name(), app.service == service).clicked() {
                app.service = service;
            }
        }
    });
    ui.add_space(6.0);
    match desk.who() {
        None => {
            ScrollArea::vertical()
                .id_salt(("streaming", i))
                .auto_shrink(false)
                .show(ui, |ui| form(ui, &mut desk));
        }
        Some(who) => {
            let plan = who.plan.as_ref().map(|p| format!(" · plano {p}"));
            note(ui, &format!("{}{}", who.name, plan.unwrap_or_default()));
            ScrollArea::vertical()
                .id_salt(("shelf", i, desk.tab as usize))
                .auto_shrink(false)
                .show(ui, |ui| shelf(app, ui, &mut desk, who.plays));
        }
    }
    app.desks[i] = desk;
}

fn form(ui: &mut Ui, desk: &mut Desk) {
    match desk.service {
        Service::Qobuz => note(
            ui,
            &format!(
                "Para entrar, você precisa de um app_id emitido pelo Qobuz em seu nome. Para tocar \
                 as músicas aqui, também do app_secret, que vem com ele. O sixhz não traz nenhum. \
                 Peça por e-mail a {}; a aprovação depende do Qobuz.",
                qobuz::CONTACT
            ),
        ),
        Service::Tidal => {
            note(
                ui,
                &format!(
                    "O Tidal mostra aqui suas favoritas, e um toque abre a música no app deles: as \
                     regras do Tidal não deixam outros apps tocarem as faixas inteiras.\n\nCrie um \
                     aplicativo, de graça, no painel do Tidal para desenvolvedores. Nele, ligue \
                     user.read e collection.read e escreva {} como endereço de retorno. Depois \
                     copie o Client ID para cá.",
                    tidal::RETURN
                ),
            );
            ui.add_space(8.0);
            if pill(ui, "Abrir o painel do Tidal", false).clicked() {
                bridge::open_url(tidal::DASHBOARD);
            }
        }
    }
    ui.add_space(8.0);
    if desk.busy() {
        let tidal = desk.service == Service::Tidal;
        spinner(
            ui,
            match tidal {
                false => "Falando com o Qobuz…",
                true => "Entre na página do Tidal que abriu no navegador e volte aqui.",
            },
        );
        ui.add_space(8.0);
        if tidal && pill(ui, "Cancelar", false).clicked() {
            desk.cancel();
        }
        return;
    }
    let typed = &mut desk.form;
    let keys = match desk.service {
        Service::Qobuz => vec![
            field(ui, "app_id", &mut typed.app, false),
            field(ui, "app_secret (opcional)", &mut typed.key, true),
            field(ui, "E-mail", &mut typed.email, false),
            field(ui, "Senha", &mut typed.password, true),
        ],
        Service::Tidal => vec![field(ui, "Client ID", &mut typed.app, false)],
    };
    // The one that gets the focus says more than the one that lost it.
    if let Some(show) = keys.into_iter().flatten().reduce(|a, b| a || b) {
        bridge::keyboard(show);
    }
    ui.add_space(12.0);
    if let Some(error) = &desk.error {
        failed(ui, error);
        ui.add_space(8.0);
    }
    ui.add_enabled_ui(desk.ready(), |ui| {
        if pill(ui, "Entrar", true).clicked() {
            bridge::keyboard(false);
            desk.sign_in(bridge::open_url);
        }
    });
    ui.add_space(12.0);
    match desk.service {
        Service::Qobuz => {
            note(
                ui,
                "A senha vai só para o Qobuz e não é guardada. A sessão fica no cofre do Android.",
            );
            ui.add_space(8.0);
            note(ui, qobuz::NOTICE);
        }
        Service::Tidal => note(
            ui,
            "A senha é digitada só na página do Tidal. A sessão fica no cofre do Android.",
        ),
    }
    let terms = match desk.service {
        Service::Qobuz => qobuz::TERMS,
        Service::Tidal => tidal::TERMS,
    };
    ui.add_space(8.0);
    if pill(ui, "Ler os termos de uso", false).clicked() {
        bridge::open_url(terms);
    }
    ui.add_space(24.0);
}

/// Only the rows on the screen are drawn. What is above them scrolls away with them.
fn rows(ui: &mut Ui, height: f32, count: usize, draw: impl FnOnce(&mut Ui, Range<usize>)) {
    let step = height + ui.spacing().item_spacing.y;
    let (top, seen) = (ui.cursor().top(), ui.clip_rect());
    let at = |y: f32| ((y - top) / step).max(0.0);
    let first = (at(seen.top()) as usize).min(count);
    let last = (at(seen.bottom()).ceil() as usize).clamp(first, count);
    ui.add_space(first as f32 * step);
    draw(ui, first..last);
    ui.add_space((count - last) as f32 * step);
}

fn shelf(app: &mut App, ui: &mut Ui, desk: &mut Desk, plays: bool) {
    // The first visit loads them; after an error, only the button tries again.
    if desk.favorites.is_none() && desk.error.is_none() {
        desk.refresh();
    }
    if desk.service == Service::Qobuz {
        let before = desk.query.clone();
        if let Some(show) = field(ui, "Buscar no Qobuz", &mut desk.query, false) {
            bridge::keyboard(show);
        }
        if desk.query.is_empty() && !before.is_empty() {
            desk.found = None;
        }
        if !desk.query.trim().is_empty() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            bridge::keyboard(false);
            desk.search();
        }
        ui.add_space(6.0);
    }
    ui.horizontal_wrapped(|ui| {
        if desk.service == Service::Qobuz && pill(ui, "Procurar", true).clicked() {
            bridge::keyboard(false);
            desk.search();
        }
        if pill(ui, "Atualizar", false).clicked() {
            desk.refresh();
        }
        if pill(ui, "Sair", false).clicked() {
            desk.sign_out();
        }
    });
    if plays {
        ui.horizontal_wrapped(|ui| {
            let now = qobuz::quality();
            for (quality, text) in qobuz::QUALITIES {
                if chip(ui, text, now == quality).clicked() {
                    qobuz::set_quality(quality);
                }
            }
        });
    } else if desk.service == Service::Qobuz {
        note(
            ui,
            "Sem o app_secret, um toque abre a música no Qobuz. Para tocar aqui, saia e entre com \
             ele.",
        );
    }
    if desk.busy() {
        spinner(ui, &format!("Falando com o {}…", desk.service.name()));
    }
    if let Some(error) = &desk.error {
        failed(ui, error);
    }
    let Some(shelf) = desk.shown().cloned() else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        for (tab, label) in [
            (Tab::Albums, count(shelf.albums.len(), "álbum", "álbuns")),
            (Tab::Songs, count(shelf.songs.len(), "faixa", "faixas")),
            (
                Tab::Artists,
                count(shelf.artists.len(), "artista", "artistas"),
            ),
        ] {
            if chip(ui, &label, desk.tab == tab).clicked() {
                desk.tab = tab;
            }
        }
    });
    ui.add_space(4.0);

    match desk.tab {
        Tab::Albums => {
            rows(ui, ROW, shelf.albums.len(), |ui, range| {
                for album in &shelf.albums[range] {
                    let under = match &album.badge {
                        Some(badge) => format!("{} · {badge}", album.artist),
                        None => album.artist.clone(),
                    };
                    let (rect, response) = row(ui, ROW);
                    let cover = Rect::from_min_size(rect.min + vec2(4.0, 8.0), vec2(48.0, 48.0));
                    app.cover(ui, cover, 6.0, &album.cover, &album.title);
                    let text = Rect::from_min_max(pos2(cover.right() + 14.0, rect.top()), rect.max);
                    touch::two_lines(ui, text, &album.title, &under, theme().text);
                    if response.clicked() {
                        match &album.url {
                            _ if plays => desk.open_album(album),
                            Some(url) => bridge::open_url(url),
                            None => {}
                        }
                    }
                }
            });
        }
        Tab::Songs => {
            rows(ui, ROW, shelf.songs.len(), |ui, range| {
                songs(app, ui, &shelf.songs, range, plays);
            });
        }
        Tab::Artists => {
            rows(ui, 48.0, shelf.artists.len(), |ui, range| {
                for name in &shelf.artists[range] {
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                    let at = rect.left_center() + vec2(6.0, -11.0);
                    let width = rect.width() - 12.0;
                    line(ui.painter(), at, width, name, body(16.0), theme().text);
                }
            });
        }
    }
}

fn songs(app: &mut App, ui: &mut Ui, songs: &[Song], range: Range<usize>, plays: bool) {
    for i in range {
        let song = &songs[i];
        let under = match song.quality.is_empty() {
            true => song.track.artist.clone(),
            false => format!("{} · {}", song.track.artist, song.quality),
        };
        let response = crate::pages::track_row(ui, &song.track, &under, None);
        if !plays {
            if let Some(url) = song.url.as_ref().filter(|_| response.clicked()) {
                bridge::open_url(url);
            }
            continue;
        }
        if response.clicked() {
            app.play(songs.iter().map(|s| s.track.clone()).collect(), i);
        }
        response.context_menu(|ui| {
            ui.spacing_mut().button_padding = vec2(18.0, 14.0);
            if ui.button("Tocar a seguir").clicked() {
                app.add(vec![song.track.clone()], true);
            }
            if ui.button("Adicionar à fila").clicked() {
                app.add(vec![song.track.clone()], false);
            }
            if let Some(url) = &song.url
                && ui.button("Abrir no Qobuz").clicked()
            {
                bridge::open_url(url);
            }
        });
    }
}

/// An album that is open. False when it was closed.
fn inside(app: &mut App, ui: &mut Ui, desk: &Desk, album: &Album, all: &[Song]) -> bool {
    let mut open = true;
    ui.horizontal(|ui| {
        let label = format!("Voltar para {}", desk.service.name());
        open = !icon_button(ui, Icon::Close, 20.0, theme().text, &label).clicked();
        ui.vertical(|ui| {
            let title = RichText::new(&album.title).font(serif(20.0));
            ui.add(egui::Label::new(title).truncate());
            note(ui, &album.artist);
        });
    });
    if let Some(how) = play_all(ui, "Tocar") {
        app.play_all(all.iter().map(|s| s.track.clone()).collect(), how);
    }
    ui.add_space(8.0);
    rows_from(ui, "streaming-album", None).show_rows(ui, ROW, all.len(), |ui, range| {
        songs(app, ui, all, range, true);
    });
    open
}
