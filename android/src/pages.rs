//! The screens of the phone, for one hand in portrait: the tabs at the bottom, the bar of what
//! plays above them, and the large player, the queue and the path of the sound over everything.

use crate::app::{App, Field, Page, Section, Sheet, Shelf, Tab};
use crate::bridge::{self, Permission};
use crate::crossfeed::Crossfeed;
use crate::eq::{self, Mode};
use crate::icons::{self, Icon};
use crate::library::{Library, Track};
use crate::loudness::Leveling;
use crate::queue::Repeat;
use crate::touch::{self, TOUCH, card, chip, heading, icon_button, note, pill, round_button, row};
use crate::widgets::*;
use eframe::egui::{self, Align2, Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};
use std::sync::Arc;

/// The height of the tabs and of the bar of what plays.
pub const TABS: f32 = 64.0;
pub const NOW: f32 = 68.0;
const ROW: f32 = 64.0;
const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");

pub fn tabs(app: &mut App, ui: &mut Ui) {
    let all = [
        (Tab::Home, Icon::Library, "Início"),
        (Tab::Search, Icon::Search, "Buscar"),
        (Tab::Pc, Icon::Pc, "No PC"),
        (Tab::Settings, Icon::Settings, "Ajustes"),
    ];
    let width = ui.available_width() / all.len() as f32;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (tab, icon, label) in all {
            let (rect, response) = ui.allocate_exact_size(vec2(width, TABS), Sense::click());
            let ink = if app.tab == tab {
                theme().accent
            } else {
                theme().muted
            };
            icons::paint(
                ui.painter(),
                rect.center() - vec2(0.0, 9.0),
                22.0,
                icon,
                ink,
            );
            let under = rect.center() + vec2(0.0, 17.0);
            (ui.painter()).text(under, Align2::CENTER_CENTER, label, body(12.5), ink);
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Tab, true, app.tab == tab, label)
            });
            if response.clicked() {
                app.go(tab);
            }
        }
    });
}

/// The bar of what plays: tap it for the large player.
pub fn now_bar(app: &mut App, ui: &mut Ui) {
    let Some(entry) = app.player.current() else {
        return;
    };
    let track = entry.track.clone();
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click());
    let done = (app.player.position() / track.seconds.max(1.0)).clamp(0.0, 1.0) as f32;
    let top = Rect::from_min_size(rect.min, vec2(rect.width() * done, 2.0));
    ui.painter().rect_filled(top, 0.0, theme().accent);
    let cover = Rect::from_min_size(rect.min + vec2(12.0, 10.0), vec2(48.0, 48.0));
    app.cover(ui, cover, 6.0, &track.id, &track.album);
    let text = Rect::from_min_max(
        pos2(cover.right() + 12.0, rect.top()),
        rect.max - vec2(64.0, 0.0),
    );
    touch::two_lines(ui, text, &track.title, &track.artist, theme().text);
    let button = Rect::from_center_size(
        pos2(rect.right() - 34.0, rect.center().y),
        vec2(TOUCH, TOUCH),
    );
    let tapped = ui.interact(button, egui::Id::unique("now-toggle"), Sense::click());
    let playing = app.player.is_playing();
    let icon = if playing { Icon::Pause } else { Icon::Play };
    icons::paint(ui.painter(), button.center(), 22.0, icon, theme().text);
    if tapped.clicked() {
        app.player.toggle();
    } else if response.clicked() {
        app.sheet = Some(Sheet::Player);
    }
}

pub fn page(app: &mut App, ui: &mut Ui) {
    let Some(&page) = app.pages.last() else {
        match app.tab {
            Tab::Home => home(app, ui),
            Tab::Search => search(app, ui),
            Tab::Pc => pc(app, ui),
            Tab::Settings => settings(app, ui),
        }
        return;
    };
    if icon_button(ui, Icon::Back, 22.0, theme().text, "Voltar").clicked() {
        app.pages.pop();
        return;
    }
    match page {
        Page::Album(shelf, i) => album(app, ui, shelf, i),
        Page::Artist(shelf, i) => artist(app, ui, shelf, i),
        Page::Equalizer => equalizer(app, ui),
        Page::Notices => notices(ui),
    }
}

fn spinner(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::Spinner::new().size(18.0).color(theme().accent));
        ui.label(RichText::new(text).color(theme().muted));
    });
}

fn music_card(ui: &mut Ui) {
    let asked = card(
        ui,
        "Suas músicas",
        "Para tocar as músicas guardadas no celular, nas pastas Música e Download, o sixhz \
         precisa da sua permissão para ler os arquivos de áudio. Ele só lê: nada sai do celular.",
        "Permitir",
    );
    if asked {
        bridge::ask(Permission::Music);
    }
}

fn home(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Biblioteca");
    ui.add_space(8.0);
    if !bridge::has(Permission::Music) {
        music_card(ui);
        return;
    }
    if app.lib.tracks.is_empty() {
        if app.scanning() {
            spinner(ui, &format!("Procurando músicas… {}", app.scanned));
        } else {
            note(
                ui,
                "Nenhuma música foi encontrada nas pastas Música e Download do celular. As do PC \
                 estão em “No PC”.",
            );
            ui.add_space(12.0);
            if pill(ui, "Procurar de novo", false).clicked() {
                app.start_scan();
            }
        }
        return;
    }
    shelf(app, ui, Shelf::Phone);
}

/// The albums, the artists or the tracks of a library.
fn shelf(app: &mut App, ui: &mut Ui, shelf: Shelf) {
    let at = shelf as usize;
    ui.horizontal(|ui| {
        for (section, name) in [
            (Section::Albums, "Álbuns"),
            (Section::Artists, "Artistas"),
            (Section::Tracks, "Faixas"),
        ] {
            if chip(ui, name, app.sections[at] == section).clicked() {
                app.sections[at] = section;
            }
        }
    });
    ui.add_space(6.0);
    let lib = app.library(shelf).clone();
    match app.sections[at] {
        Section::Albums => album_grid(app, ui, shelf, &lib),
        Section::Artists => artist_list(app, ui, shelf, &lib),
        Section::Tracks => {
            let salt = ("tracks", at);
            egui::ScrollArea::vertical()
                .id_salt(salt)
                .auto_shrink(false)
                .show_rows(ui, ROW, lib.tracks.len(), |ui, rows| {
                    for i in rows {
                        let t = &lib.tracks[i];
                        let under = format!("{} · {}", t.artist, t.album);
                        let response = track_row(ui, t, &under, None);
                        track_menu(app, &response, t);
                        if response.clicked() {
                            app.play(lib.tracks.clone(), i);
                        }
                    }
                });
        }
    }
}

fn album_grid(app: &mut App, ui: &mut Ui, shelf: Shelf, lib: &Arc<Library>) {
    let gap = 14.0;
    let width = ((ui.available_width() - gap) / 2.0).floor();
    let height = width + 50.0;
    let rows = lib.albums.len().div_ceil(2);
    egui::ScrollArea::vertical()
        .id_salt(("albums", shelf as usize))
        .auto_shrink(false)
        .show_rows(ui, height, rows, |ui, range| {
            for r in range {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for i in (r * 2)..(r * 2 + 2).min(lib.albums.len()) {
                        album_tile(app, ui, shelf, lib, i, width);
                    }
                });
            }
        });
}

fn album_tile(app: &mut App, ui: &mut Ui, shelf: Shelf, lib: &Library, i: usize, width: f32) {
    let album = &lib.albums[i];
    let (rect, response) = ui.allocate_exact_size(vec2(width, width + 50.0), Sense::click());
    let cover = Rect::from_min_size(rect.min, vec2(width, width));
    app.cover(ui, cover, 10.0, album.cover_key(), &album.title);
    if response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(cover, 10.0, theme().hover.gamma_multiply(0.5));
    }
    let painter = ui.painter();
    line(
        painter,
        cover.left_bottom() + vec2(0.0, 6.0),
        width,
        &album.title,
        bold(15.0),
        theme().text,
    );
    let under = cover.left_bottom() + vec2(0.0, 26.0);
    line(
        painter,
        under,
        width,
        &album.artist,
        body(13.5),
        theme().muted,
    );
    if response.clicked() {
        app.pages.push(Page::Album(shelf, i));
    }
}

fn artist_list(app: &mut App, ui: &mut Ui, shelf: Shelf, lib: &Arc<Library>) {
    egui::ScrollArea::vertical()
        .id_salt(("artists", shelf as usize))
        .auto_shrink(false)
        .show_rows(ui, ROW, lib.artists.len(), |ui, rows| {
            for i in rows {
                let artist = &lib.artists[i];
                let (rect, response) = row(ui, ROW);
                let picture = Rect::from_min_size(rect.min + vec2(4.0, 8.0), vec2(48.0, 48.0));
                app.cover(ui, picture, 24.0, artist.cover(lib), &artist.name);
                let text = Rect::from_min_max(pos2(picture.right() + 14.0, rect.top()), rect.max);
                let albums = count(artist.albums.len(), "álbum", "álbuns");
                touch::two_lines(ui, text, &artist.name, &albums, theme().text);
                if response.clicked() {
                    app.pages.push(Page::Artist(shelf, i));
                }
            }
        });
}

/// A track in a list, with its length at the right and, with `number`, its place on the album.
/// Holding it opens what else can be done with it.
fn track_row(ui: &mut Ui, track: &Arc<Track>, under: &str, number: Option<u32>) -> egui::Response {
    let (rect, response) = row(ui, ROW);
    let mut text = rect.shrink2(vec2(6.0, 0.0));
    if let Some(n) = number {
        let spot = Rect::from_min_size(text.min, vec2(30.0, rect.height()));
        let shown = if n > 0 { n.to_string() } else { String::new() };
        touch::centered(ui, spot, &shown, 14.0, theme().muted);
        text.min.x += 38.0;
    }
    text.max.x -= 56.0;
    touch::two_lines(ui, text, &track.title, under, theme().text);
    let time = pos2(rect.right() - 8.0, rect.center().y);
    let font = body(14.0);
    (ui.painter()).text(
        time,
        Align2::RIGHT_CENTER,
        clock(track.seconds),
        font,
        theme().muted,
    );
    response
}

/// What can be done with a track that is held.
fn track_menu(app: &App, response: &egui::Response, track: &Arc<Track>) {
    response.context_menu(|ui| {
        ui.spacing_mut().button_padding = vec2(18.0, 14.0);
        if ui.button("Tocar a seguir").clicked() {
            app.player.play_next(vec![track.clone()]);
        }
        if ui.button("Adicionar à fila").clicked() {
            app.player.enqueue(vec![track.clone()]);
        }
    });
}

fn album(app: &mut App, ui: &mut Ui, shelf: Shelf, i: usize) {
    let lib = app.library(shelf).clone();
    let Some(album) = lib.albums.get(i) else {
        app.pages.pop();
        return;
    };
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            let side = ui.available_width().min(300.0);
            ui.vertical_centered(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
                app.cover(ui, rect, 12.0, album.cover_key(), &album.title);
            });
            ui.add_space(12.0);
            let title = RichText::new(&album.title).font(serif(24.0));
            ui.add(egui::Label::new(title).wrap());
            ui.label(
                RichText::new(&album.artist)
                    .size(16.0)
                    .color(theme().accent),
            );
            let mut facts = Vec::new();
            facts.extend(album.year.map(|y| y.to_string()));
            facts.push(count(album.tracks.len(), "faixa", "faixas"));
            facts.push(long_time(album.seconds()));
            if let Some(first) = album.tracks.first() {
                facts.push(first.quality());
            }
            note(ui, &facts.join(" · "));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if pill(ui, "Tocar", true).clicked() {
                    app.player.set_shuffle(false);
                    app.play(album.tracks.clone(), 0);
                }
                if pill(ui, "Aleatório", false).clicked() {
                    app.player.set_shuffle(true);
                    app.play(album.tracks.clone(), 0);
                }
            });
            ui.add_space(8.0);
            for (k, t) in album.tracks.iter().enumerate() {
                let response = track_row(ui, t, &t.artist, Some(t.number));
                track_menu(app, &response, t);
                if response.clicked() {
                    app.play(album.tracks.clone(), k);
                }
            }
            ui.add_space(24.0);
        });
}

fn artist(app: &mut App, ui: &mut Ui, shelf: Shelf, i: usize) {
    let lib = app.library(shelf).clone();
    let Some(artist) = lib.artists.get(i) else {
        app.pages.pop();
        return;
    };
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            touch::title(ui, &artist.name);
            ui.add_space(10.0);
            if pill(ui, "Tocar tudo", true).clicked() {
                app.play(artist.tracks(&lib), 0);
            }
            heading(ui, "Álbuns");
            for &a in &artist.albums {
                let album = &lib.albums[a];
                let (rect, response) = row(ui, 72.0);
                let picture = Rect::from_min_size(rect.min + vec2(4.0, 6.0), vec2(60.0, 60.0));
                app.cover(ui, picture, 8.0, album.cover_key(), &album.title);
                let text = Rect::from_min_max(pos2(picture.right() + 14.0, rect.top()), rect.max);
                let year = album.year.map_or(String::new(), |y| y.to_string());
                touch::two_lines(ui, text, &album.title, &year, theme().text);
                if response.clicked() {
                    app.pages.push(Page::Album(shelf, a));
                }
            }
            if !artist.guest.is_empty() {
                heading(ui, "Participações");
                for (k, t) in artist.guest.iter().enumerate() {
                    if track_row(ui, t, &t.album, None).clicked() {
                        app.play(artist.guest.clone(), k);
                    }
                }
            }
            ui.add_space(24.0);
        });
}

fn search(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Buscar");
    ui.add_space(8.0);
    let field = egui::TextEdit::singleline(&mut app.search)
        .hint_text("Artistas, álbuns e músicas")
        .font(body(18.0))
        .margin(vec2(14.0, 12.0))
        .desired_width(f32::INFINITY);
    let response = ui.add(field);
    if response.gained_focus() {
        bridge::keyboard(true);
    }
    if response.lost_focus() {
        bridge::keyboard(false);
    }
    let query = app.search.trim().to_string();
    if query.is_empty() {
        ui.add_space(8.0);
        note(
            ui,
            "Busca nas músicas do celular e nas do PC ao mesmo tempo.",
        );
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            for (shelf, name) in [(Shelf::Phone, "No celular"), (Shelf::Pc, "No PC")] {
                let lib = app.library(shelf).clone();
                if !lib.tracks.is_empty() {
                    found(app, ui, shelf, &lib, &query, name);
                }
            }
            ui.add_space(24.0);
        });
}

fn found(app: &mut App, ui: &mut Ui, shelf: Shelf, lib: &Library, query: &str, name: &str) {
    let albums = lib.search_albums(query);
    let artists = lib.search_artists(query);
    let tracks = lib.search_tracks(query);
    if albums.is_empty() && artists.is_empty() && tracks.is_empty() {
        return;
    }
    heading(ui, name);
    for &i in artists.iter().take(5) {
        let (rect, response) = row(ui, ROW);
        let artist = &lib.artists[i];
        touch::two_lines(
            ui,
            rect.shrink2(vec2(6.0, 0.0)),
            &artist.name,
            "Artista",
            theme().text,
        );
        if response.clicked() {
            app.pages.push(Page::Artist(shelf, i));
        }
    }
    for &i in albums.iter().take(8) {
        let (rect, response) = row(ui, ROW);
        let album = &lib.albums[i];
        let picture = Rect::from_min_size(rect.min + vec2(4.0, 8.0), vec2(48.0, 48.0));
        app.cover(ui, picture, 6.0, album.cover_key(), &album.title);
        let text = Rect::from_min_max(pos2(picture.right() + 14.0, rect.top()), rect.max);
        touch::two_lines(ui, text, &album.title, &album.artist, theme().text);
        if response.clicked() {
            app.pages.push(Page::Album(shelf, i));
        }
    }
    let tracks: Vec<Arc<Track>> = tracks.into_iter().take(40).collect();
    for (k, t) in tracks.iter().enumerate() {
        let response = track_row(ui, t, &t.artist, None);
        track_menu(app, &response, t);
        if response.clicked() {
            app.play(tracks.clone(), k);
        }
    }
}

fn pc(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "No PC");
    ui.add_space(8.0);
    match app.settings.pc.clone() {
        None => pairing(app, ui),
        Some(pc) => {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&pc.name).font(bold(17.0)));
                    ui.label(RichText::new(&pc.address).color(theme().muted).size(13.5));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let more = icon_button(ui, Icon::More, 20.0, theme().text, "Mais");
                    egui::Popup::menu(&more).show(|ui| {
                        ui.spacing_mut().button_padding = vec2(18.0, 14.0);
                        if ui.button("Desconectar este PC").clicked() {
                            app.forget_pc();
                        }
                    });
                    let again = "Ler as músicas do PC de novo";
                    if icon_button(ui, Icon::Refresh, 20.0, theme().text, again).clicked() {
                        app.load_pc();
                    }
                });
            });
            if app.settings.pc.is_none() {
                return;
            }
            if app.link.loading.is_some() {
                spinner(ui, "Lendo as músicas do PC…");
            }
            if let Some(error) = app.link.error.clone() {
                let text = RichText::new(format!("{error}.")).color(theme().accent);
                ui.add(egui::Label::new(text).wrap());
                note(
                    ui,
                    "Para ouvir as músicas do PC, ele precisa estar ligado, com o sixhz aberto \
                     e “Controlar o sixhz pelo celular” ligado, na mesma rede que o celular.",
                );
            }
            ui.add_space(6.0);
            if app.pc_lib.tracks.is_empty() {
                if app.link.loading.is_none() {
                    note(ui, "O PC ainda não tem músicas na biblioteca do sixhz.");
                }
                return;
            }
            shelf(app, ui, Shelf::Pc);
        }
    }
}

/// Finding the PC and typing its code, on a keypad of the app: the keyboard of the system is not
/// needed for numbers.
fn pairing(app: &mut App, ui: &mut Ui) {
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            note(
                ui,
                "Ouça as músicas do seu computador pelo Wi-Fi, sem copiar nada. No sixhz do PC, \
                 ligue “Controlar o sixhz pelo celular” em Ajustes. O celular e o PC precisam \
                 estar na mesma rede.",
            );
            heading(ui, "1. Encontre o PC");
            if app.link.finding.is_some() {
                spinner(ui, "Procurando PCs na rede…");
            } else if pill(ui, "Procurar PCs na rede", true).clicked() {
                app.find_pcs();
            }
            for (address, here) in app.link.found.clone() {
                let (rect, response) = row(ui, ROW);
                let text = rect.shrink2(vec2(6.0, 0.0));
                touch::two_lines(ui, text, &here.name, &address.to_string(), theme().text);
                if response.clicked() {
                    app.link.address = address.to_string();
                    app.link.field = Field::Code;
                }
            }
            ui.add_space(6.0);
            note(ui, "Ou digite o endereço que aparece no PC, em Ajustes:");
            let address = app.link.address.clone();
            if field(
                ui,
                &address,
                "192.168.0.10",
                app.link.field == Field::Address,
            ) {
                app.link.field = Field::Address;
            }
            heading(ui, "2. Digite o código");
            note(
                ui,
                "Os 6 números que aparecem no PC, em “Controle pelo celular”.",
            );
            let code = spaced(&app.link.code);
            if field(ui, &code, "000 000", app.link.field == Field::Code) {
                app.link.field = Field::Code;
            }
            ui.add_space(8.0);
            keypad(app, ui);
            if let Some(error) = &app.link.error {
                ui.add_space(6.0);
                let text = RichText::new(error).color(theme().accent).size(15.0);
                ui.add(egui::Label::new(text).wrap());
            }
            ui.add_space(10.0);
            if app.link.pairing.is_some() {
                spinner(ui, "Conectando…");
            } else {
                let ready =
                    crate::client::address(&app.link.address).is_some() && app.link.code.len() == 6;
                let button = ui
                    .add_enabled_ui(ready, |ui| pill(ui, "Conectar", true))
                    .inner;
                if button.clicked() {
                    app.pair();
                }
            }
            ui.add_space(24.0);
        });
}

fn spaced(code: &str) -> String {
    let (a, b) = code.split_at(code.len().min(3));
    if b.is_empty() {
        a.to_string()
    } else {
        format!("{a} {b}")
    }
}

/// A box that shows what the keypad typed; tapped, the keypad types into it.
fn field(ui: &mut Ui, text: &str, empty: &str, chosen: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
    ui.painter().rect_filled(rect, 10.0, theme().surface);
    let edge = if chosen { theme().accent } else { theme().line };
    let stroke = egui::Stroke::new(if chosen { 2.0 } else { 1.0 }, edge);
    (ui.painter()).rect_stroke(rect, 10.0, stroke, egui::StrokeKind::Inside);
    let (shown, ink) = if text.is_empty() {
        (empty, theme().muted)
    } else {
        (text, theme().text)
    };
    let at = rect.left_center() + vec2(16.0, 0.0);
    (ui.painter()).text(at, Align2::LEFT_CENTER, shown, bold(20.0), ink);
    response.clicked()
}

fn keypad(app: &mut App, ui: &mut Ui) {
    let address = app.link.field == Field::Address;
    let last: &[&str] = if address {
        &[".", "0", ":", "⌫"]
    } else {
        &["0", "⌫"]
    };
    let rows: [&[&str]; 4] = [&["1", "2", "3"], &["4", "5", "6"], &["7", "8", "9"], last];
    let gap = 8.0;
    for keys in rows {
        let width = (ui.available_width() - gap * (keys.len() - 1) as f32) / keys.len() as f32;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for key in keys {
                let (rect, response) = ui.allocate_exact_size(vec2(width, 52.0), Sense::click());
                let fill = if response.is_pointer_button_down_on() {
                    theme().hover
                } else {
                    theme().surface
                };
                ui.painter().rect_filled(rect, 10.0, fill);
                touch::centered(ui, rect, key, 22.0, theme().text);
                if response.clicked() {
                    type_key(app, key);
                }
            }
        });
    }
}

fn type_key(app: &mut App, key: &str) {
    let text = match app.link.field {
        Field::Address => &mut app.link.address,
        Field::Code => &mut app.link.code,
    };
    // An address with its port, or the 6 digits.
    let longest = if app.link.field == Field::Address {
        21
    } else {
        6
    };
    if key == "⌫" {
        text.pop();
    } else if text.len() < longest {
        text.push_str(key);
    }
    app.link.error = None;
}

fn settings(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Ajustes");
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            permissions(ui);
            heading(ui, "Músicas do celular");
            let tracks = count(app.lib.tracks.len(), "música", "músicas");
            note(ui, &format!("{tracks} nas pastas Música e Download."));
            ui.add_space(8.0);
            if app.scanning() {
                spinner(ui, &format!("Procurando músicas… {}", app.scanned));
            } else if pill(ui, "Procurar músicas de novo", false).clicked() {
                app.start_scan();
            }
            heading(ui, "Tema");
            ui.horizontal_wrapped(|ui| {
                for shown in &crate::theme::THEMES {
                    let chosen = theme().id == shown.id;
                    if theme_tile(ui, shown, chosen).clicked() {
                        app.set_theme(ui.ctx(), shown.id);
                    }
                }
            });
            heading(ui, "Som");
            let (rect, response) = row(ui, ROW);
            let state = if app.settings.equalizer.changes_sound() {
                "Ligado"
            } else {
                "Desligado"
            };
            let text = rect.shrink2(vec2(6.0, 0.0));
            touch::two_lines(
                ui,
                text,
                "Equalizador, balanço e crossfeed",
                state,
                theme().text,
            );
            if response.clicked() {
                app.pages.push(Page::Equalizer);
            }
            heading(ui, "Volume igual");
            ui.horizontal_wrapped(|ui| {
                for (mode, name) in Leveling::CHOICES {
                    if chip(ui, name, app.settings.leveling == mode).clicked() {
                        app.set_leveling(mode);
                    }
                }
            });
            note(
                ui,
                "Iguala o volume de faixa para faixa pelo ReplayGain. As músicas do celular sem \
                 ele são medidas uma vez, em segundo plano.",
            );
            ui.add_space(10.0);
            note(
                ui,
                "O Android mistura o som de todos os apps e pode reamostrar a música para a taxa \
                 do aparelho: no celular não há modo exclusivo. O caminho do som, no player, \
                 mostra cada etapa.",
            );
            heading(ui, "Sobre");
            let version = env!("CARGO_PKG_VERSION");
            note(
                ui,
                &format!("sixhz {version} para Android. Leve, offline e em alta resolução."),
            );
            let (rect, response) = row(ui, ROW);
            let text = rect.shrink2(vec2(6.0, 0.0));
            let what = "Os componentes de outros autores e as licenças deles";
            touch::two_lines(ui, text, "Avisos de terceiros", what, theme().text);
            if response.clicked() {
                app.pages.push(Page::Notices);
            }
            ui.add_space(24.0);
        });
}

/// What the app may not do yet, each with the reason it asks.
fn permissions(ui: &mut Ui) {
    if !bridge::has(Permission::Music) {
        ui.add_space(12.0);
        music_card(ui);
    }
    if bridge::sdk() >= 33 && !bridge::has(Permission::Notifications) {
        ui.add_space(12.0);
        let asked = card(
            ui,
            "Controles na tela de bloqueio",
            "Para mostrar a música que toca na notificação e na tela de bloqueio, com os botões \
             de tocar, pausar e pular, o Android pede a sua permissão.",
            "Permitir",
        );
        if asked {
            bridge::ask(Permission::Notifications);
        }
    }
}

fn equalizer(app: &mut App, ui: &mut Ui) {
    let mut eq = app.settings.equalizer.clone();
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            touch::title(ui, "Equalizador");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if chip(ui, "Ligado", eq.on).clicked() {
                    eq.on = true;
                }
                if chip(ui, "Desligado", !eq.on).clicked() {
                    eq.on = false;
                }
            });
            if eq.mode == Mode::Parametric {
                note(
                    ui,
                    "Um perfil de fone está em uso. Escolha uma predefinição para usar as bandas.",
                );
            }
            heading(ui, "Predefinições");
            ui.horizontal_wrapped(|ui| {
                for (name, bands) in eq::PRESETS {
                    let chosen = eq.on && eq.mode == Mode::Graphic && eq.bands == bands;
                    if chip(ui, name, chosen).clicked() {
                        (eq.on, eq.mode, eq.bands) = (true, Mode::Graphic, bands);
                    }
                }
            });
            heading(ui, "Bandas");
            ui.spacing_mut().slider_width = (ui.available_width() - 150.0).max(120.0);
            for (k, hz) in eq::BANDS.iter().enumerate() {
                ui.horizontal(|ui| {
                    let name = if *hz >= 1000.0 {
                        format!("{} kHz", hz / 1000.0)
                    } else {
                        format!("{hz} Hz")
                    };
                    ui.add_sized(vec2(64.0, TOUCH), egui::Label::new(name));
                    let slider = egui::Slider::new(&mut eq.bands[k], -eq::LIMIT..=eq::LIMIT)
                        .step_by(0.5)
                        .show_value(false);
                    if ui.add(slider).changed() {
                        (eq.on, eq.mode) = (true, Mode::Graphic);
                    }
                    let db = format!("{:+.1} dB", eq.bands[k]).replace('.', ",");
                    ui.label(RichText::new(db).color(theme().muted).size(14.0));
                });
            }
            heading(ui, "Balanço");
            ui.horizontal(|ui| {
                ui.add_sized(vec2(64.0, TOUCH), egui::Label::new("E · D"));
                let slider = egui::Slider::new(&mut eq.balance, -1.0..=1.0).show_value(false);
                ui.add(slider);
                if eq.balance != 0.0 && ui.button("Centro").clicked() {
                    eq.balance = 0.0;
                }
            });
            heading(ui, "Crossfeed para fones");
            ui.horizontal_wrapped(|ui| {
                for mode in Crossfeed::ALL {
                    if chip(ui, mode.name(), eq.crossfeed == mode).clicked() {
                        eq.crossfeed = mode;
                    }
                }
            });
            note(
                ui,
                "Passa um pouco de cada lado para o outro, como em caixas de som.",
            );
            ui.add_space(24.0);
        });
    if eq != app.settings.equalizer {
        app.set_equalizer(eq);
    }
}

fn notices(ui: &mut Ui) {
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            let text = RichText::new(NOTICES)
                .monospace()
                .size(11.0)
                .color(theme().text);
            ui.add(egui::Label::new(text).wrap());
        });
}

/// The sheets that cover the screen: the large player, the queue, the path of the sound and the
/// sleep timer. `insets` are the bars of the system.
pub fn sheet(app: &mut App, ctx: &egui::Context, sheet: Sheet, insets: [f32; 4]) {
    let screen = ctx.content_rect();
    let [left, top, right, bottom] = insets;
    egui::Area::new(egui::Id::unique("sheet"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            // Nothing below may be tapped through it.
            ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, 0.0, theme().side);
            let inside = Rect::from_min_max(
                screen.min + vec2(left + 16.0, top + 8.0),
                screen.max - vec2(right + 16.0, bottom + 12.0),
            );
            ui.scope_builder(UiBuilder::new().max_rect(inside), |ui| {
                ui.set_clip_rect(inside.expand(8.0));
                if icon_button(ui, Icon::Down, 24.0, theme().text, "Fechar").clicked() {
                    app.sheet = None;
                    return;
                }
                match sheet {
                    Sheet::Player => big_player(app, ui),
                    Sheet::Queue => queue(app, ui),
                    Sheet::Path => path(app, ui),
                    Sheet::Sleep => sleep(app, ui),
                }
            });
        });
}

fn big_player(app: &mut App, ui: &mut Ui) {
    let Some(entry) = app.player.current() else {
        app.sheet = None;
        return;
    };
    let track = entry.track.clone();
    let side = ui
        .available_width()
        .min(ui.available_height() * 0.48)
        .max(120.0);
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
        app.cover(ui, rect, 14.0, &track.id, &track.album);
        ui.add_space(18.0);
        let title = RichText::new(&track.title).font(bold(22.0));
        ui.add(egui::Label::new(title).wrap());
        ui.label(
            RichText::new(&track.artist)
                .size(16.0)
                .color(theme().accent),
        );
        ui.label(RichText::new(&track.album).size(14.0).color(theme().muted));
    });
    ui.add_space(14.0);
    seek_bar(app, ui, track.seconds);
    ui.add_space(10.0);
    transport(app, ui);
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        let moon = if app.sleep.timer().is_some() {
            theme().accent
        } else {
            theme().text
        };
        if icon_button(ui, Icon::Moon, 22.0, moon, "Timer para dormir").clicked() {
            app.sheet = Some(Sheet::Sleep);
        }
        let quality = short_quality(&track);
        let width = ui.available_width() - TOUCH - 8.0;
        let (rect, response) = ui.allocate_exact_size(vec2(width, TOUCH), Sense::click());
        icons::paint(
            ui.painter(),
            rect.left_center() + vec2(20.0, 0.0),
            18.0,
            Icon::Path,
            theme().muted,
        );
        let at = rect.left_center() + vec2(40.0, 0.0);
        (ui.painter()).text(at, Align2::LEFT_CENTER, quality, body(14.0), theme().muted);
        if response.clicked() {
            app.sheet = Some(Sheet::Path);
        }
        if icon_button(ui, Icon::Queue, 22.0, theme().text, "Fila").clicked() {
            app.sheet = Some(Sheet::Queue);
        }
    });
}

fn short_quality(track: &Track) -> String {
    match track.bits {
        Some(b) => format!("{} {b}/{} kHz", track.codec, crate::output::khz(track.rate)),
        None => track.quality(),
    }
}

/// The bar to seek with; the music jumps when the finger lifts.
fn seek_bar(app: &mut App, ui: &mut Ui, seconds: f64) {
    let size = vec2(ui.available_width(), 36.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let track = rect.shrink2(vec2(8.0, 0.0));
    if let Some(p) = response.interact_pointer_pos() {
        let part = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
        app.seeking = Some(f64::from(part) * seconds);
    }
    if (response.drag_stopped() || response.clicked())
        && let Some(at) = app.seeking.take()
    {
        app.player.seek(at);
    }
    let at = app.seeking.unwrap_or_else(|| app.player.position());
    let part = (at / seconds.max(1.0)).clamp(0.0, 1.0) as f32;
    let y = track.center().y;
    let painter = ui.painter();
    let bar = |from: f32, to: f32, ink| {
        let line = Rect::from_min_max(pos2(from, y - 2.0), pos2(to, y + 2.0));
        painter.rect_filled(line, 2.0, ink);
    };
    let knob = track.left() + track.width() * part;
    bar(track.left(), track.right(), theme().line);
    bar(track.left(), knob, theme().accent);
    painter.circle_filled(pos2(knob, y), 8.0, theme().accent);
    ui.horizontal(|ui| {
        ui.label(RichText::new(clock(at)).size(13.0).color(theme().muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let left = clock(seconds);
            ui.label(RichText::new(left).size(13.0).color(theme().muted));
        });
    });
}

fn transport(app: &mut App, ui: &mut Ui) {
    let big = 76.0;
    let gap = 10.0;
    let total = TOUCH * 4.0 + big + gap * 4.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
        let shuffle = app.player.shuffle();
        let ink = if shuffle {
            theme().accent
        } else {
            theme().muted
        };
        if icon_button(ui, Icon::Shuffle, 22.0, ink, "Aleatório").clicked() {
            app.player.set_shuffle(!shuffle);
        }
        if icon_button(ui, Icon::Previous, 26.0, theme().text, "Anterior").clicked() {
            app.player.previous();
        }
        let (icon, label) = if app.player.is_playing() {
            (Icon::Pause, "Pausar")
        } else {
            (Icon::Play, "Tocar")
        };
        if round_button(ui, icon, big, label).clicked() {
            app.player.toggle();
        }
        if icon_button(ui, Icon::Next, 26.0, theme().text, "Próxima").clicked() {
            app.player.next();
        }
        let (icon, ink, next) = match app.player.repeat() {
            Repeat::Off => (Icon::Repeat, theme().muted, Repeat::All),
            Repeat::All => (Icon::Repeat, theme().accent, Repeat::One),
            Repeat::One => (Icon::RepeatOne, theme().accent, Repeat::Off),
        };
        if icon_button(ui, icon, 22.0, ink, "Repetir").clicked() {
            app.player.set_repeat(next);
        }
    });
}

fn queue(app: &mut App, ui: &mut Ui) {
    let entries = app.player.entries();
    let playing = app.player.current().map(|e| e.uid);
    ui.horizontal(|ui| {
        touch::title(ui, "Fila");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if entries.len() > 1 && pill(ui, "Limpar", false).clicked() {
                app.player.clear_queue();
            }
        });
    });
    egui::ScrollArea::vertical().auto_shrink(false).show_rows(
        ui,
        ROW,
        entries.len(),
        |ui, rows| {
            for i in rows {
                let entry = &entries[i];
                let (rect, response) = row(ui, ROW);
                let current = Some(entry.uid) == playing;
                let ink = if current {
                    theme().accent
                } else {
                    theme().text
                };
                let text =
                    Rect::from_min_max(rect.min + vec2(6.0, 0.0), rect.max - vec2(56.0, 0.0));
                touch::two_lines(ui, text, &entry.track.title, &entry.track.artist, ink);
                let close = Rect::from_center_size(
                    pos2(rect.right() - 26.0, rect.center().y),
                    vec2(TOUCH, TOUCH),
                );
                if !current {
                    let tapped = ui.interact(
                        close,
                        egui::Id::unique(("remove", entry.uid)),
                        Sense::click(),
                    );
                    icons::paint(
                        ui.painter(),
                        close.center(),
                        14.0,
                        Icon::Close,
                        theme().muted,
                    );
                    if tapped.clicked() {
                        app.player.remove(entry.uid);
                        continue;
                    }
                }
                if response.clicked() {
                    app.player.play_entry(entry.uid);
                }
            }
        },
    );
}

fn path(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Caminho do som");
    ui.add_space(10.0);
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            if let Some(entry) = app.player.current() {
                let t = &entry.track;
                let eq = &app.settings.equalizer;
                let mono = app.player.path().is_some_and(|p| p.source.channels < 2);
                // Android's mixer gets the sound whole, and turns it down by itself.
                let direct = app.player.path().is_some_and(|p| p.exclusive);
                let volume = if direct { crate::usb::volume() } else { 1.0 };
                let chain = crate::output::Chain {
                    source: crate::signal::source_text(t),
                    lossy: t.bits.is_none(),
                    replay_gain: app.player.replay_gain(),
                    equalized: eq.is_active(),
                    crossfeed: if mono { Crossfeed::Off } else { eq.crossfeed },
                    gain: f64::from(volume).powi(3),
                    cast: None,
                };
                crate::signal::signal_chain(ui, app.player.path().as_ref(), &chain);
                let readout = app.player.readout();
                crate::meter::panel(ui, readout.read(), readout.clips(entry.uid));
            }
            ui.add_space(12.0);
            let text = if app.player.path().is_some_and(|p| p.exclusive) {
                "O som vai direto ao DAC, sem passar pelo Android. Os botões de volume mudam o \
                 volume do sixhz, e só em 100% a música chega ao DAC sem nenhuma mudança."
            } else {
                "O Android mistura o som de todos os apps antes do fone ou do alto-falante, e pode \
                 reamostrar a música para a taxa do aparelho. O caminho mostra o que o sixhz faz \
                 até entregar o som ao Android. O volume é o do celular."
            };
            note(ui, text);
            if (app.player.current()).is_some_and(|e| e.track.id.as_str().starts_with(crate::client::PREFIX)) {
                ui.add_space(8.0);
                note(ui, "Esta faixa vem do PC pelo Wi-Fi, como está no arquivo, e é decodificada no celular.");
            }
        });
}

fn sleep(app: &mut App, ui: &mut Ui) {
    let before = app.sleep.timer();
    ui.spacing_mut().button_padding = vec2(18.0, 14.0);
    crate::sleep::menu(app, ui, "Parar de tocar");
    if app.sleep.timer() != before {
        app.sheet = Some(Sheet::Player);
    }
}
