//! The screens of the phone, for one hand in portrait: the tabs at the bottom, the bar of what
//! plays above them, and the large player, the queue and the path of the sound over everything.

use crate::about::Subject;
use crate::app::{App, Field, Page, Section, Sheet, Shelf, Tab};
use crate::bridge::{self, Permission};
use crate::codec::Codec;
use crate::crossfeed::Crossfeed;
use crate::folders::Folders;
use crate::icons::{self, Icon};
use crate::library::{Library, Track};
use crate::onward::AtEnd;
use crate::queue::Repeat;
use crate::source::TrackId;
use crate::touch::{
    self, Start, TOUCH, card, choice, heading, icon_button, note, pill, play_all, round_button, row,
};
use crate::widgets::*;
use eframe::egui::{self, Align2, Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};
use std::sync::Arc;

/// The height of the tabs and of the bar of what plays.
pub const TABS: f32 = 64.0;
pub const NOW: f32 = 68.0;
pub const ROW: f32 = 64.0;
/// Tracks listed for a search; the buttons play all that were found.
const SHOWN: usize = 40;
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
        app.open(Sheet::Player);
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
        Page::Folder(shelf, i) => folder(app, ui, shelf, i),
        Page::List(list) => crate::lists_page::page(app, ui, list),
        Page::Smart => crate::lists_page::smart(app, ui),
        Page::Twins => crate::twins_page::page(app, ui),
        Page::Recap => crate::recap::page(app, ui),
        Page::Notices => notices(ui),
        Page::Streaming => crate::streaming_page::page(app, ui),
    }
}

pub fn spinner(ui: &mut Ui, text: &str) {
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
    ui.horizontal(|ui| {
        let width = ui.available_width() - TOUCH - 8.0;
        ui.allocate_ui(vec2(width, TOUCH), |ui| {
            ui.set_min_size(vec2(width, TOUCH));
            touch::title(ui, "Biblioteca");
        });
        let name = "Retrospectiva";
        if !app.settings.basic && icon_button(ui, Icon::Chart, 22.0, theme().text, name).clicked() {
            app.open_recap(ui);
        }
    });
    crate::edit::left_card(app, ui);
    if !bridge::has(Permission::Music) {
        music_card(ui);
        if app.lib.tracks.is_empty() {
            playlists_alone(app, ui);
            return;
        }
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
            playlists_alone(app, ui);
        }
        return;
    }
    shelf(app, ui, Shelf::Phone);
}

/// The playlists when the phone has no music of its own: theirs may come from the PC.
fn playlists_alone(app: &mut App, ui: &mut Ui) {
    if app.settings.pc.is_some() || !app.lists.playlists().is_empty() {
        heading(ui, "Playlists");
        crate::lists_page::section(app, ui);
    }
}

const SECTIONS: [(Section, &str); 5] = [
    (Section::Albums, "Álbuns"),
    (Section::Artists, "Artistas"),
    (Section::Tracks, "Faixas"),
    (Section::Folders, "Pastas"),
    (Section::Playlists, "Playlists"),
];

/// The albums, the artists, the tracks or the folders of a library, and the playlists, which have
/// the music of both.
fn shelf(app: &mut App, ui: &mut Ui, shelf: Shelf) {
    let at = shelf as usize;
    let sections = match shelf {
        Shelf::Phone => &SECTIONS[..],
        Shelf::Pc => &SECTIONS[..4],
    };
    let names: Vec<&str> = sections.iter().map(|s| s.1).collect();
    let shown = sections.iter().position(|s| s.0 == app.sections[at]);
    if let Some(i) = touch::parts(ui, &names, shown.unwrap_or(0)) {
        app.sections[at] = sections[i].0;
    }
    ui.add_space(2.0);
    if app.sections[at] == Section::Playlists {
        return crate::lists_page::section(app, ui);
    }
    let lib = app.library(shelf).clone();
    if let Some(how) = play_all(ui, "Tocar tudo") {
        app.play_all(lib.tracks.clone(), how);
    }
    ui.add_space(4.0);
    match app.sections[at] {
        Section::Albums => album_grid(app, ui, shelf, &lib),
        Section::Artists => artist_list(app, ui, shelf, &lib),
        Section::Playlists => {}
        Section::Folders => {
            let folders = app.folders(shelf);
            folder_rows(app, ui, shelf, &folders, folders.top);
        }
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
                        track_menu(app, &response, None, || vec![t.clone()]);
                        if response.clicked() {
                            app.play(lib.tracks.clone(), i);
                        }
                    }
                });
        }
    }
}

/// What is in a folder: the folders inside, then the files.
fn folder_rows(app: &mut App, ui: &mut Ui, shelf: Shelf, folders: &Folders, at: usize) {
    let Some(folder) = folders.get(at) else {
        return;
    };
    let inside = folder.folders.len();
    egui::ScrollArea::vertical()
        .id_salt(("folder", shelf as usize, at))
        .auto_shrink(false)
        .show_rows(ui, ROW, inside + folder.tracks.len(), |ui, rows| {
            for i in rows {
                if let Some(&next) = folder.folders.get(i) {
                    let Some(f) = folders.get(next) else {
                        continue;
                    };
                    let about = count(f.count, "música", "músicas");
                    let response = choice(ui, Icon::Folder, &f.name, &about, false);
                    track_menu(app, &response, None, || folders.tracks(next));
                    if response.clicked() {
                        app.pages.push(Page::Folder(shelf, next));
                    }
                    continue;
                }
                let k = i - inside;
                let t = &folder.tracks[k];
                let response = track_row(ui, t, &t.artist, None);
                track_menu(app, &response, None, || vec![t.clone()]);
                if response.clicked() {
                    app.play(folder.tracks.clone(), k);
                }
            }
        });
}

fn folder(app: &mut App, ui: &mut Ui, shelf: Shelf, at: usize) {
    let folders = app.folders(shelf);
    let Some(folder) = folders.get(at) else {
        app.pages.pop();
        return;
    };
    touch::title(ui, &folder.name);
    let tracks = count(folder.count, "música", "músicas");
    let facts = match &*folder.place {
        "" => tracks,
        place => format!("{place} · {tracks}"),
    };
    note(ui, &facts);
    ui.add_space(6.0);
    if let Some(how) = play_all(ui, "Tocar tudo") {
        app.play_all(folders.tracks(at), how);
    }
    ui.add_space(4.0);
    folder_rows(app, ui, shelf, &folders, at);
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
    track_menu(app, &response, None, || album.tracks.clone());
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
                track_menu(app, &response, None, || artist.tracks(lib));
                if response.clicked() {
                    app.pages.push(Page::Artist(shelf, i));
                }
            }
        });
}

/// A track in a list, with its length at the right and, with `number`, its place on the album.
/// Holding it opens what else can be done with it.
pub fn track_row(
    ui: &mut Ui,
    track: &Arc<Track>,
    under: &str,
    number: Option<u32>,
) -> egui::Response {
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

/// What can be done with a track, an album, an artist or a folder that is held. In a playlist also
/// what `out` says, which is then true.
pub fn track_menu(
    app: &mut App,
    response: &egui::Response,
    out: Option<(&str, &mut bool)>,
    tracks: impl Fn() -> Vec<Arc<Track>>,
) {
    response.context_menu(|ui| {
        ui.spacing_mut().button_padding = vec2(18.0, 14.0);
        let only = match &tracks()[..] {
            [only] => Some(only.clone()),
            _ => None,
        };
        if let Some(track) = &only {
            crate::lists_page::stars(app, ui, track);
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                note(ui, &crate::lists_page::heard(app.plays(track)));
            });
        }
        if ui.button("Tocar agora").clicked() {
            app.play_all(tracks(), Start::InOrder);
        }
        if ui.button("Tocar a seguir").clicked() {
            app.add(tracks(), true);
        }
        if ui.button("Adicionar à fila").clicked() {
            app.add(tracks(), false);
        }
        if ui.button("Adicionar a uma playlist").clicked() {
            app.add_to_list(&tracks());
        }
        if let Some(track) = &only {
            let heart = match app.is_favorite(track) {
                true => "Tirar das favoritas",
                false => "Favoritar",
            };
            // The page of the favourites says it itself.
            if out.as_ref().is_none_or(|o| o.0 != heart) && ui.button(heart).clicked() {
                app.toggle_favorite(track);
            }
        }
        let all = tracks();
        crate::downloads_page::menu(app, ui, &all);
        if !app.settings.basic
            && crate::edit::fits(&all)
            && ui.button(crate::edit::label(&all)).clicked()
        {
            app.edit_tags(all);
        } else if !app.settings.basic
            && crate::convert::fits(&all)
            && ui.button("Converter para outro formato").clicked()
        {
            app.open_converter(all);
        }
        if let Some(track) = only.as_ref().filter(|_| !app.settings.basic)
            && ui.button("Espectrograma e origem").clicked()
        {
            app.open_spectrum(ui.ctx(), track);
        }
        if let Some(track) = only.as_ref().filter(|_| !app.settings.basic)
            && ui.button("Card para compartilhar").clicked()
        {
            app.share_card(track);
        }
        if let Some((text, gone)) = out {
            *gone = ui.button(text).clicked();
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
            if let Some(how) = play_all(ui, "Tocar") {
                app.play_all(album.tracks.clone(), how);
            }
            crate::downloads_page::button(app, ui, &album.tracks);
            ui.add_space(8.0);
            if !app.settings.basic && crate::rip::is_cd(&album.tracks) {
                if pill(ui, "Conferir no AccurateRip", false).clicked() {
                    let check = crate::rip::Check::start(
                        ui.ctx(),
                        app.sources(),
                        &album.title,
                        &album.tracks,
                    );
                    app.rip = Some(check);
                    app.open(Sheet::Rip);
                }
                ui.add_space(8.0);
            }
            for (k, t) in album.tracks.iter().enumerate() {
                let response = track_row(ui, t, &t.artist, Some(t.number));
                track_menu(app, &response, None, || vec![t.clone()]);
                if response.clicked() {
                    app.play(album.tracks.clone(), k);
                }
            }
            about(app, ui, "Sobre o álbum", Subject::album(album));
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
            if let Some(how) = play_all(ui, "Tocar tudo") {
                app.play_all(artist.tracks(&lib), how);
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
                    let response = track_row(ui, t, &t.album, None);
                    track_menu(app, &response, None, || vec![t.clone()]);
                    if response.clicked() {
                        app.play(artist.guest.clone(), k);
                    }
                }
            }
            about(app, ui, "Sobre o artista", Subject::artist(artist));
            ui.add_space(24.0);
        });
}

/// What the internet says of the artist or the album, or the way to turn that on.
fn about(app: &mut App, ui: &mut Ui, name: &str, subject: Subject) {
    if app.settings.basic {
        return;
    }
    heading(ui, name);
    if !app.settings.online_about {
        return about_setting(app, ui);
    }
    let dir = app.data_dir();
    app.about.follow(ui.ctx(), &dir, subject);
    let button = |ui: &mut Ui, name: &str| pill(ui, name, false).clicked();
    if let Some(link) = app.about.show(ui, button) {
        bridge::open_url(&link);
    }
}

fn about_setting(app: &mut App, ui: &mut Ui) {
    let on = app.settings.online_about;
    let name = "Biografias, créditos e resenhas";
    let under = "Buscar na internet";
    if choice(ui, Icon::Lyrics, name, under, on).clicked() {
        app.settings.online_about = !on;
        app.changed();
    }
    note(ui, crate::about::PRIVACY);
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
    if tracks.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.push_id(shelf as usize, |ui| {
        if let Some(how) = play_all(ui, "Tocar tudo") {
            app.play_all(tracks.clone(), how);
        }
    });
    let more = tracks.len().saturating_sub(SHOWN);
    for (k, t) in tracks.iter().take(SHOWN).enumerate() {
        let response = track_row(ui, t, &t.artist, None);
        track_menu(app, &response, None, || vec![t.clone()]);
        if response.clicked() {
            app.play(tracks.clone(), k);
        }
    }
    if more > 0 {
        let left = count(more, "outra música", "outras músicas");
        note(ui, &format!("E mais {left}, que “Tocar tudo” também toca."));
    }
}

fn pc(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "No PC");
    ui.add_space(8.0);
    match app.settings.pc.clone() {
        None => pairing(app, ui),
        Some(_) if crate::downloads_page::asking(app, ui) => {}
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
            ui.add_space(4.0);
            crate::downloads_page::progress(app, ui);
            crate::pc::card(app, ui);
            ui.add_space(4.0);
            if app.pc_lib.tracks.is_empty() {
                if app.link.loading.is_none() {
                    note(ui, "O PC ainda não tem músicas na biblioteca do sixhz.");
                }
                return;
            }
            crate::downloads_page::all(app, ui);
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
    let last: &[&str] = if app.link.field == Field::Address {
        &[".", "0", ":", "⌫"]
    } else {
        &["0", "⌫"]
    };
    if let Some(key) = keys(ui, last) {
        type_key(app, key);
    }
}

/// The digits and, under them, the `last` row. Gives the key that was tapped.
pub fn keys<'a>(ui: &mut Ui, last: &[&'a str]) -> Option<&'a str> {
    let rows: [&[&'a str]; 4] = [&["1", "2", "3"], &["4", "5", "6"], &["7", "8", "9"], last];
    let gap = 8.0;
    let mut tapped = None;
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
                if *key == "⌫" {
                    // The fonts of Android do not have it.
                    icons::paint(ui.painter(), rect.center(), 24.0, Icon::Erase, theme().text);
                } else {
                    touch::centered(ui, rect, key, 22.0, theme().text);
                }
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, *key));
                if response.clicked() {
                    tapped = Some(*key);
                }
            }
        });
    }
    tapped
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

/// The parts of the settings, in order. The basic mode has them all, with less in some.
const PARTS: [&str; 6] = [
    "Geral",
    "Reprodução",
    "Som e saída",
    "Biblioteca",
    "Internet e conexões",
    "Sobre",
];

fn settings(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Ajustes");
    egui::ScrollArea::vertical()
        .id_salt("settings")
        .auto_shrink(false)
        .show(ui, |ui| {
            // The names of the parts, to go straight to one.
            let mut jump = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                for (i, name) in PARTS.iter().enumerate() {
                    if touch::chip(ui, name, false).clicked() {
                        jump = Some(i);
                    }
                }
            });
            permissions(ui);
            for (i, name) in PARTS.iter().enumerate() {
                let rect = part(ui, name, |ui| settings_part(app, i, ui));
                if jump == Some(i) {
                    ui.scroll_to_rect(rect, Some(egui::Align::TOP));
                }
            }
            ui.add_space(24.0);
        });
}
/// A part of the settings: a panel with its name on top. Gives where it was drawn.
fn part(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui)) -> Rect {
    ui.add_space(14.0);
    let frame = egui::Frame::new()
        .fill(theme().surface)
        .corner_radius(16)
        .inner_margin(egui::Margin {
            left: 14,
            right: 14,
            top: 14,
            bottom: 10,
        });
    let shown = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(name).font(serif(22.0)).color(theme().text));
        // The first heading of a part sits close to its name.
        ui.add_space(-12.0);
        ui.scope(add);
    });
    shown.response.rect
}

fn settings_part(app: &mut App, part: usize, ui: &mut Ui) {
    let basic = app.settings.basic;
    match part {
        0 => {
            mode(app, ui);
            heading(ui, "Tema");
            ui.horizontal_wrapped(|ui| {
                for shown in &crate::theme::THEMES {
                    let chosen = theme().id == shown.id;
                    if theme_tile(ui, shown, chosen).clicked() {
                        app.set_theme(ui.ctx(), shown.id);
                    }
                }
            });
        }
        1 => playback(app, ui),
        2 => {
            ui.add_space(16.0);
            let state = if app.settings.equalizer.changes_sound() {
                "Equalizador, crossfeed e volume igual · ligado"
            } else {
                "Equalizador, crossfeed e volume igual"
            };
            if !basic && choice(ui, Icon::Equalizer, "Som", state, false).clicked() {
                app.open(Sheet::Sound);
            }
            let rate = app.settings.rate.label(app.out.mixer);
            let state = match basic {
                true => format!("{} · volume máximo", app.output_name()),
                false => format!("{} · volume máximo · taxa: {rate}", app.output_name()),
            };
            if choice(ui, Icon::Speaker, "Saída", &state, false).clicked() {
                app.open(Sheet::Output);
            }
        }
        3 => library_settings(app, ui),
        4 => {
            if !basic {
                ui.add_space(16.0);
                crate::streaming_page::settings(app, ui);
                heading(ui, "Letras e informações");
                crate::lyrics::setting(app, ui);
                about_setting(app, ui);
                crate::social::settings(app, ui);
            }
            crate::lists_page::settings(app, ui);
        }
        _ => {
            ui.add_space(16.0);
            let version = env!("CARGO_PKG_VERSION");
            note(
                ui,
                &format!("sixhz {version} para Android. Leve, offline e em alta resolução."),
            );
            ui.add_space(4.0);
            let (rect, response) = row(ui, ROW);
            let text = rect.shrink2(vec2(6.0, 0.0));
            let what = "Os componentes de outros autores e as licenças deles";
            touch::two_lines(ui, text, "Avisos de terceiros", what, theme().text);
            if response.clicked() {
                app.pages.push(Page::Notices);
            }
        }
    }
}

fn library_settings(app: &mut App, ui: &mut Ui) {
    heading(ui, "Músicas do celular");
    let here = app.lib.tracks.iter().filter(|t| !t.id.is_server());
    let tracks = count(here.count(), "música", "músicas");
    note(ui, &format!("{tracks} nas pastas Música e Download."));
    ui.add_space(8.0);
    if app.scanning() {
        spinner(ui, &format!("Procurando músicas… {}", app.scanned));
    } else if pill(ui, "Procurar músicas de novo", false).clicked() {
        app.start_scan();
    }
    ui.add_space(8.0);
    if !app.settings.basic && !bridge::has(Permission::Files) {
        let about = "O Android esconde esses arquivos dos tocadores. Permita o acesso e \
                     procure as músicas de novo";
        let title = "Ver álbuns em CUE e ISO de SACD";
        if choice(ui, Icon::Folder, title, about, false).clicked() {
            bridge::ask(Permission::Files);
        }
    }
    crate::servers_page::settings(app, ui);
    let about = "A mesma música em formatos ou pastas diferentes";
    if !app.settings.basic && choice(ui, Icon::Copies, "Músicas repetidas", about, false).clicked()
    {
        app.pages.push(Page::Twins);
    }
    crate::downloads_page::settings(app, ui);
}

/// Basic or advanced: what the app shows and runs.
fn mode(app: &mut App, ui: &mut Ui) {
    heading(ui, "Modo do app");
    ui.horizontal(|ui| {
        for (basic, name) in [(true, "Básico"), (false, "Avançado")] {
            if touch::chip(ui, name, app.settings.basic == basic).clicked() {
                app.set_basic(ui.ctx(), basic);
            }
        }
    });
    note(
        ui,
        if app.settings.basic {
            "Só o essencial: tocar, biblioteca, fila, playlists e volume. O resto não aparece nem \
             roda, e gasta menos memória e bateria. Seus ajustes do modo avançado continuam \
             guardados."
        } else {
            "Tudo liberado: equalizador, DAC direto, caminho do som, taxas e as outras funções."
        },
    );
}

/// What happens between tracks and at the end of the queue.
fn playback(app: &mut App, ui: &mut Ui) {
    heading(ui, "Quando a fila acabar");
    let ending = app.settings.at_end;
    ui.horizontal_wrapped(|ui| {
        for (which, name) in [
            (AtEnd::Next, "Próximo álbum ou pasta"),
            (AtEnd::Stop, "Parar"),
        ] {
            if touch::chip(ui, name, (ending == AtEnd::Stop) == (which == AtEnd::Stop)).clicked() {
                app.set_at_end(which);
            }
        }
    });
    if app.settings.basic {
        return;
    }
    heading(ui, "Transição entre as músicas");
    let now = app.settings.crossfade;
    ui.horizontal_wrapped(|ui| {
        for seconds in (0..=crate::blend::MOST).step_by(2) {
            let name = match seconds {
                0 => "Desligada".to_string(),
                s => format!("{s} s"),
            };
            if touch::chip(ui, &name, now == seconds).clicked() {
                app.set_crossfade(seconds);
            }
        }
    });
    note(
        ui,
        "Uma música entra suave sobre o fim da outra (crossfade). As faixas seguidas de um mesmo \
         álbum continuam emendadas sem pausa.",
    );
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
            let of_pc = matches!(sheet, Sheet::Pc | Sheet::PcQueue);
            if of_pc {
                crate::pc::dress(app, ui, screen, insets);
            }
            let inside = Rect::from_min_max(
                screen.min + vec2(left + 16.0, top + 8.0),
                screen.max - vec2(right + 16.0, bottom + 12.0),
            );
            ui.scope_builder(UiBuilder::new().max_rect(inside), |ui| {
                ui.set_clip_rect(inside.expand(8.0));
                let ink = if of_pc {
                    theme().on_accent
                } else {
                    theme().text
                };
                let close = ui.horizontal(|ui| {
                    let close = icon_button(ui, Icon::Down, 24.0, ink, "Fechar");
                    let current = app.player.current().filter(|_| !app.settings.basic);
                    if let Some(entry) = current.filter(|_| sheet == Sheet::Player) {
                        ui.add_space(ui.available_width() - TOUCH);
                        let text = "Card para compartilhar";
                        if icon_button(ui, Icon::Share, 21.0, ink, text).clicked() {
                            app.share_card(&entry.track);
                        }
                    }
                    close
                });
                if close.inner.clicked() {
                    app.close();
                    return;
                }
                // On a short screen, or with large letters, what does not fit is scrolled to.
                app.room = ui.available_height();
                let fixed = |ui: &mut Ui, show: &mut dyn FnMut(&mut Ui)| {
                    egui::ScrollArea::vertical()
                        .id_salt("sheet")
                        .auto_shrink(false)
                        .show(ui, show);
                };
                match sheet {
                    Sheet::Player => fixed(ui, &mut |ui| big_player(app, ui)),
                    Sheet::Queue => queue(app, ui),
                    Sheet::Path => path(app, ui),
                    Sheet::Sleep => sleep(app, ui),
                    Sheet::Sound => crate::som::sound(app, ui),
                    Sheet::Number(number) => {
                        fixed(ui, &mut |ui| crate::som::number(app, ui, number));
                    }
                    Sheet::Name => fixed(ui, &mut |ui| crate::som::name(app, ui)),
                    Sheet::Output => crate::som::output(app, ui),
                    Sheet::Limit => fixed(ui, &mut |ui| crate::som::limit(app, ui)),
                    Sheet::Pc => fixed(ui, &mut |ui| crate::pc::player(app, ui)),
                    Sheet::PcQueue => crate::pc::queue(app, ui),
                    Sheet::AddTo => crate::lists_page::add_to(app, ui),
                    Sheet::ListName(of) => {
                        fixed(ui, &mut |ui| crate::lists_page::name(app, ui, of));
                    }
                    Sheet::DeleteList(i) => {
                        fixed(ui, &mut |ui| crate::lists_page::delete(app, ui, i));
                    }
                    Sheet::Rating => fixed(ui, &mut |ui| crate::lists_page::rating(app, ui)),
                    Sheet::Lyrics => crate::lyrics::page(app, ui),
                    Sheet::Edit => fixed(ui, &mut |ui| crate::edit::page(app, ui)),
                    Sheet::Convert => fixed(ui, &mut |ui| crate::convert_page::page(app, ui)),
                    Sheet::Spectrum => fixed(ui, &mut |ui| spectrum(app, ui)),
                    Sheet::Rip => fixed(ui, &mut |ui| rip(app, ui)),
                    Sheet::LastFm => fixed(ui, &mut |ui| crate::social::lastfm_page(app, ui)),
                    Sheet::Servers => fixed(ui, &mut |ui| crate::servers_page::page(app, ui)),
                    Sheet::Party => fixed(ui, &mut |ui| crate::social::party_page(app, ui)),
                }
            });
        });
}

fn big_player(app: &mut App, ui: &mut Ui) {
    let Some(entry) = app.player.current() else {
        app.close();
        return;
    };
    let track = entry.track.clone();
    ui.spacing_mut().item_spacing.y = 4.0;
    let words = [&*track.title, &*track.artist, &*track.album];
    let dac = crate::usb::steers() || app.player.casting().is_some();
    let rest = if dac { 422.0 } else { 370.0 };
    cover_and_words(app, ui, &track.id, words, rest);
    let (rect, response) = row(ui, TOUCH);
    crate::lists_page::marks(app, ui, rect, &track);
    let quality = short_quality(&track);
    let basic = app.settings.basic;
    let mut shown = format!("{quality} · Caminho do som");
    if basic || text_width(ui, &shown, 14.0) + 2.0 * TOUCH + 30.0 > rect.width() {
        shown = quality;
    }
    let left = rect.center().x - text_width(ui, &shown, 14.0) / 2.0;
    let wave = pos2(left - 6.0, rect.center().y);
    if !basic {
        icons::paint(ui.painter(), wave, 18.0, Icon::Path, theme().muted);
    }
    let at = pos2(if basic { left } else { left + 10.0 }, rect.center().y);
    (ui.painter()).text(at, Align2::LEFT_CENTER, shown, body(14.0), theme().muted);
    if response.clicked() && !basic {
        app.open(Sheet::Path);
    }
    let at = app.player.position();
    if let Some(to) = seek_bar(ui, &mut app.seeking, at, track.seconds) {
        app.player.seek(to);
    }
    ui.add_space(4.0);
    let now = Transport {
        playing: app.player.is_playing(),
        shuffle: app.player.shuffle(),
        repeat: app.player.repeat(),
    };
    match transport(ui, now) {
        Some(Tap::Toggle) => app.player.toggle(),
        Some(Tap::Next) => app.player.next(),
        Some(Tap::Previous) => app.player.previous(),
        Some(Tap::Shuffle(on)) => app.player.set_shuffle(on),
        Some(Tap::Repeat(repeat)) => app.player.set_repeat(repeat),
        None => {}
    }
    if dac {
        crate::som::dac_volume(app, ui);
    } else {
        ui.add_space(10.0);
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        output_button(app, ui, TOUCH * if basic { 2.0 } else { 4.0 });
        let lit = |on| if on { theme().accent } else { theme().text };
        let tuned = lit(app.settings.equalizer.changes_sound());
        if !basic && icon_button(ui, Icon::Equalizer, 22.0, tuned, "Som").clicked() {
            app.open(Sheet::Sound);
        }
        if !basic && icon_button(ui, Icon::Lyrics, 22.0, theme().text, "Letra").clicked() {
            app.open(Sheet::Lyrics);
        }
        let moon = lit(app.sleep.timer().is_some());
        if icon_button(ui, Icon::Moon, 22.0, moon, "Timer para dormir").clicked() {
            app.open(Sheet::Sleep);
        }
        if icon_button(ui, Icon::Queue, 22.0, theme().text, "Fila").clicked() {
            app.open(Sheet::Queue);
        }
    });
}

fn text_width(ui: &Ui, text: &str, size: f32) -> f32 {
    let galley = (ui.painter()).layout_no_wrap(text.into(), body(size), theme().text);
    galley.size().x
}

/// Where the sound goes, in what the line has left beside `others`: tapped, the list of outputs.
pub fn output_button(app: &mut App, ui: &mut Ui, others: f32) {
    let width = (ui.available_width() - others).max(TOUCH);
    let (rect, response) = ui.allocate_exact_size(vec2(width, TOUCH), Sense::click());
    let inner = Rect::from_center_size(rect.center(), vec2(width, 40.0));
    ui.painter().rect_filled(inner, 20.0, theme().surface);
    let icon = if app.remote.on {
        Icon::Pc
    } else {
        Icon::Speaker
    };
    let middle = rect.center().y;
    // On a narrow screen there is only room for the picture.
    let short = width < 96.0;
    let x = if short {
        rect.center().x
    } else {
        rect.left() + 22.0
    };
    let ink = theme().accent;
    icons::paint(ui.painter(), pos2(x, middle), 18.0, icon, ink);
    let name = app.output_name();
    if !short {
        let at = pos2(rect.left() + 40.0, middle - 10.0);
        let room = width - 50.0;
        line(ui.painter(), at, room, &name, body(14.5), theme().text);
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Saída: {name}"))
    });
    if response.clicked() {
        app.open(Sheet::Output);
    }
}

/// The cover, as large as what comes below it in `rest` points allows, and the names under it.
pub fn cover_and_words(app: &mut App, ui: &mut Ui, cover: &TrackId, words: [&str; 3], rest: f32) {
    let width = ui.available_width();
    let side = (app.room - rest).clamp(88.0, width);
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
        app.cover(ui, rect, 14.0, cover, words[2]);
    });
    let [title, artist, album] = words;
    let (rect, _) = ui.allocate_exact_size(vec2(width, 82.0), Sense::hover());
    let p = ui.painter();
    let left = rect.left();
    centered_line(
        p,
        pos2(left, rect.top() + 8.0),
        width,
        title,
        bold(21.0),
        theme().text,
    );
    centered_line(
        p,
        pos2(left, rect.top() + 36.0),
        width,
        artist,
        body(16.0),
        theme().accent,
    );
    centered_line(
        p,
        pos2(left, rect.top() + 60.0),
        width,
        album,
        body(14.0),
        theme().muted,
    );
}

fn short_quality(track: &Track) -> String {
    match track.bits.filter(|&b| b > 1) {
        Some(b) => format!("{} {b}/{} kHz", track.codec, crate::output::khz(track.rate)),
        None => track.quality(),
    }
}

/// The bar to seek with, `at` of `seconds`. Gives where to jump when the finger lifts; until then
/// `seeking` says where it is.
pub fn seek_bar(ui: &mut Ui, seeking: &mut Option<f64>, at: f64, seconds: f64) -> Option<f64> {
    let size = vec2(ui.available_width(), TOUCH);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let track = rect.shrink2(vec2(8.0, 0.0));
    if let Some(p) = response.interact_pointer_pos() {
        let part = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
        *seeking = Some(f64::from(part) * seconds);
    }
    let done = response.drag_stopped() || response.clicked();
    let at = seeking.unwrap_or(at);
    let part = (at / seconds.max(1.0)).clamp(0.0, 1.0) as f32;
    let y = track.center().y - 4.0;
    let painter = ui.painter();
    let bar = |from: f32, to: f32, ink| {
        let line = Rect::from_min_max(pos2(from, y - 2.0), pos2(to, y + 2.0));
        painter.rect_filled(line, 2.0, ink);
    };
    let knob = track.left() + track.width() * part;
    bar(track.left(), track.right(), theme().line);
    bar(track.left(), knob, theme().accent);
    painter.circle_filled(pos2(knob, y), 8.0, theme().accent);
    let time = |x, align, s| {
        let at = pos2(x, rect.bottom() - 14.0);
        painter.text(at, align, clock(s), body(13.0), theme().muted);
    };
    time(track.left(), Align2::LEFT_TOP, at);
    time(track.right(), Align2::RIGHT_TOP, seconds);
    ui.add_space(6.0);
    if done { seeking.take() } else { None }
}

/// What the buttons of a player show.
#[derive(Clone, Copy)]
pub struct Transport {
    pub playing: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
}

#[derive(Clone, Copy)]
pub enum Tap {
    Toggle,
    Next,
    Previous,
    Shuffle(bool),
    Repeat(Repeat),
}

/// The five buttons of a player, of this phone or of the PC.
pub fn transport(ui: &mut Ui, now: Transport) -> Option<Tap> {
    let big = 72.0;
    let spare = ui.available_width() - TOUCH * 4.0 - big;
    let gap = (spare / 4.0).clamp(0.0, 10.0);
    let mut tap = None;
    let middle = egui::Layout::left_to_right(egui::Align::Center);
    let size = vec2(ui.available_width(), big);
    ui.allocate_ui_with_layout(size, middle, |ui| {
        ui.set_min_height(big);
        ui.spacing_mut().item_spacing.x = gap;
        ui.add_space(((spare - gap * 5.0) / 2.0).max(0.0));
        let lit = |on| if on { theme().accent } else { theme().muted };
        let shuffle = lit(now.shuffle);
        if icon_button(ui, Icon::Shuffle, 22.0, shuffle, "Aleatório").clicked() {
            tap = Some(Tap::Shuffle(!now.shuffle));
        }
        if icon_button(ui, Icon::Previous, 26.0, theme().text, "Anterior").clicked() {
            tap = Some(Tap::Previous);
        }
        let (icon, label) = if now.playing {
            (Icon::Pause, "Pausar")
        } else {
            (Icon::Play, "Tocar")
        };
        if round_button(ui, icon, big, label).clicked() {
            tap = Some(Tap::Toggle);
        }
        if icon_button(ui, Icon::Next, 26.0, theme().text, "Próxima").clicked() {
            tap = Some(Tap::Next);
        }
        let (icon, next) = match now.repeat {
            Repeat::Off => (Icon::Repeat, Repeat::All),
            Repeat::All => (Icon::Repeat, Repeat::One),
            Repeat::One => (Icon::RepeatOne, Repeat::Off),
        };
        let ink = lit(now.repeat != Repeat::Off);
        if icon_button(ui, icon, 22.0, ink, "Repetir").clicked() {
            tap = Some(Tap::Repeat(next));
        }
    });
    tap
}

/// A list of rows that, when it opens, shows the one at `first` with a row above it.
pub fn rows_from(ui: &Ui, name: &str, first: Option<usize>) -> egui::ScrollArea {
    let list = egui::ScrollArea::vertical()
        .id_salt(name)
        .auto_shrink(false);
    match first {
        Some(i) => {
            let step = ROW + ui.spacing().item_spacing.y;
            list.vertical_scroll_offset(i.saturating_sub(1) as f32 * step)
        }
        None => list,
    }
}

fn queue(app: &mut App, ui: &mut Ui) {
    let entries = app.player.entries();
    let playing = app.player.current().map(|e| e.uid);
    let at = entries.iter().position(|e| Some(e.uid) == playing);
    let opened = app.fresh;
    ui.horizontal(|ui| {
        touch::title(ui, "Fila");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if entries.len() > 1 && pill(ui, "Limpar", false).clicked() {
                app.player.clear_queue();
            }
            if !app.settings.basic
                && icon_button(ui, Icon::People, 22.0, theme().text, "Fila compartilhada").clicked()
            {
                app.open(Sheet::Party);
            }
        });
    });
    rows_from(ui, "queue", opened.then_some(at).flatten()).show_rows(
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

/// An album beside the rips of others.
fn rip(app: &mut App, ui: &mut Ui) {
    let Some(check) = &mut app.rip else {
        app.close();
        return;
    };
    touch::title(ui, "AccurateRip");
    note(ui, &check.title);
    ui.add_space(8.0);
    check.show(ui);
    ui.add_space(8.0);
    note(
        ui,
        "Compara com as ripagens de outras pessoas pela internet. Só vai o número que identifica \
         o CD.",
    );
}

/// The spectrogram of a track, and whether it is what it says.
fn spectrum(app: &mut App, ui: &mut Ui) {
    let Some(look) = &mut app.spectrum else {
        app.close();
        return;
    };
    touch::title(ui, "Espectrograma");
    note(ui, &format!("{} · {}", look.track.title, look.track.artist));
    ui.add_space(8.0);
    let width = ui.available_width();
    look.show(ui, vec2(width, (width * 0.8).clamp(200.0, 420.0)));
    ui.add_space(8.0);
    match look.verdict() {
        Some(text) => {
            ui.add(egui::Label::new(RichText::new(text).font(body(16.0))).wrap());
        }
        None if look.is_ready() => {}
        None => note(ui, "Lendo a música inteira…"),
    }
    ui.add_space(8.0);
    note(
        ui,
        "Quanto mais claro, mais forte o som. Num MP3 convertido, tudo acima de uma linha fica \
         escuro do começo ao fim. A conta dos bits é exata; o resto é uma estimativa pelo som.",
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
                let cast = app.player.casting().map(|d| d.name);
                let codec = wireless(app, ui).filter(|_| cast.is_none());
                let chain = crate::output::Chain {
                    shaping: app.player.shaping(),
                    source: crate::signal::source_text(t),
                    lossy: t.bits.is_none(),
                    replay_gain: app.player.replay_gain(),
                    equalized: eq.is_active(),
                    crossfeed: if mono { Crossfeed::Off } else { eq.crossfeed },
                    gain: f64::from(volume).powi(3),
                    cast,
                    wireless: match &codec {
                        Some(Codec::Is(codec)) => Some(codec.clone()),
                        _ => None,
                    },
                    extras: app.player.extras(),
                };
                let mut path = app.player.path();
                if let Some(path) = path.as_mut().filter(|p| !p.exclusive) {
                    path.device = app.output_name();
                }
                crate::signal::signal_chain(ui, path.as_ref(), &chain);
                ask_codec(ui, codec);
                let readout = app.player.readout();
                crate::meter::panel(ui, readout.read(), readout.clips(entry.uid));
            }
            ui.add_space(12.0);
            if app.player.path().is_some_and(|p| p.exclusive) {
                note(
                    ui,
                    "O som vai direto ao DAC, sem passar pelo Android. O volume é o do sixhz, e só \
                     em 100% a música chega ao DAC sem nenhuma mudança.",
                );
            } else {
                if let Some(rate) = app.rate_text() {
                    note(ui, &rate);
                    ui.add_space(8.0);
                }
                note(
                    ui,
                    "O Android mistura o som de todos os apps antes do fone ou do alto-falante: o \
                     caminho mostra o que o sixhz faz até entregar o som a ele. O volume é o do \
                     celular.",
                );
            }
            ui.add_space(10.0);
            if pill(ui, "Saída e taxa", false).clicked() {
                app.open(Sheet::Output);
            }
            ui.add_space(8.0);
            if let Some(entry) = app.player.current()
                && pill(ui, "Espectrograma e origem", false).clicked()
            {
                app.open_spectrum(ui.ctx(), &entry.track);
            }
            let of_pc = |id: &TrackId| id.as_str().starts_with(crate::client::PREFIX);
            if (app.player.current()).is_some_and(|e| of_pc(&e.track.id)) {
                ui.add_space(8.0);
                note(
                    ui,
                    "Esta faixa vem do PC pelo Wi-Fi, como está no arquivo, e é decodificada no \
                     celular.",
                );
            }
            ui.add_space(24.0);
        });
}

/// The codec, while the music goes to Bluetooth headphones. Looked at again each second: the
/// headphones may change it by themselves, as when the signal is weak.
fn wireless(app: &App, ui: &Ui) -> Option<Codec> {
    let out = crate::outs::real(&app.out.outs, bridge::routed())?;
    if out.kind != crate::outs::Kind::Bluetooth {
        return None;
    }
    if out.low_energy {
        return Some(Codec::Is("LC3 (LE Audio)".into()));
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs(1));
    Some(bridge::codec())
}

/// What stands between the listener and the name of the codec.
fn ask_codec(ui: &mut Ui, codec: Option<Codec>) {
    let (why, ask): (&str, Option<fn()>) = match codec {
        Some(Codec::Ask) => (
            "Para dizer o codec do Bluetooth (LDAC, aptX, AAC ou SBC), o sixhz precisa da \
             permissão de aparelhos próximos.",
            Some(|| bridge::ask(Permission::Bluetooth)),
        ),
        Some(Codec::Link) => (
            "Este Android só diz o codec a um app associado ao fone. Ele vai perguntar uma vez, \
             e isso não muda o som.",
            Some(bridge::link_codec),
        ),
        Some(Codec::Untold) => (
            "Este celular não diz qual codec o Bluetooth está usando.",
            None,
        ),
        _ => return,
    };
    note(ui, why);
    if let Some(ask) = ask
        && pill(ui, "Ver o codec do Bluetooth", false).clicked()
    {
        ask();
    }
    ui.add_space(10.0);
}

fn sleep(app: &mut App, ui: &mut Ui) {
    let before = app.sleep.timer();
    ui.spacing_mut().button_padding = vec2(18.0, 14.0);
    crate::sleep::menu(app, ui, "Parar de tocar");
    if app.sleep.timer() != before {
        app.close();
    }
}
