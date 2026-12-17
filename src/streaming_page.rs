//! The page of the window with the accounts of Qobuz and Tidal: `streaming.rs`.

use super::*;
use crate::qobuz;
use crate::streaming::{Album, Desk, Service, Shelf, Song, Tab};
use crate::tidal;

const FIELD: f32 = 360.0;

fn open_page(url: &str, ctx: &egui::Context) {
    ctx.open_url(egui::OpenUrl::new_tab(url));
}

impl App {
    pub fn streaming_page(&mut self, ui: &mut Ui) {
        let i = self.service as usize;
        // Taken out while it is drawn, because covers need the rest of the app.
        let mut desk = std::mem::take(&mut self.desks[i]);
        desk.service = self.service;
        let who = desk.who();
        let about = who.as_ref().map_or(String::new(), |w| {
            let plan = w.plan.as_ref().map(|p| format!(", plano {p}"));
            format!("{}{}", w.name, plan.unwrap_or_default())
        });
        title(ui, "Streaming", &about);
        ui.horizontal(|ui| {
            for service in Service::ALL {
                if chip(ui, self.service == service, service.name()).clicked() {
                    self.service = service;
                }
            }
        });
        ui.add_space(8.0);
        match who {
            None => self.streaming_form(ui, &mut desk),
            Some(who) => self.streaming_shelf(ui, &mut desk, who.plays),
        }
        self.desks[i] = desk;
    }

    fn streaming_form(&mut self, ui: &mut Ui, desk: &mut Desk) {
        ScrollArea::vertical()
            .id_salt(("streaming", desk.service as usize))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(540.0);
                let text = match desk.service {
                    Service::Qobuz => format!(
                        "Para entrar, você precisa de um app_id emitido pelo Qobuz em seu nome. \
                         Para tocar as músicas aqui, também do app_secret, que vem com ele. O \
                         sixhz não traz nenhum. Peça por e-mail a {}; a aprovação depende do \
                         Qobuz.",
                        qobuz::CONTACT
                    ),
                    Service::Tidal => format!(
                        "O Tidal mostra aqui suas favoritas, e um clique abre a música no app \
                         deles: as regras do Tidal não deixam outros programas tocarem as faixas \
                         inteiras.\n\nCrie um aplicativo, de graça, no painel do Tidal para \
                         desenvolvedores. Nele, ligue user.read e collection.read e escreva \
                         {} como endereço de retorno. Depois copie o Client ID para cá.",
                        tidal::RETURN
                    ),
                };
                // The addresses are there to be copied.
                let text = RichText::new(text).color(theme().muted);
                ui.add(Label::new(text).wrap().selectable(true));
                if desk.service == Service::Tidal {
                    ui.hyperlink_to("Abrir o painel do Tidal", tidal::DASHBOARD);
                }
                ui.add_space(14.0);
                let busy = desk.busy();
                let enter = ui.add_enabled_ui(!busy, |ui| fields(ui, desk)).inner;
                ui.add_space(8.0);
                let mut clicked = false;
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(desk.ready(), |ui| {
                        clicked = primary_button(ui, "", "Entrar").clicked();
                    });
                    if busy {
                        ui.add(egui::Spinner::new().size(16.0).color(theme().accent));
                        let text = match desk.service {
                            Service::Qobuz => "Falando com o Qobuz",
                            Service::Tidal => "Entre na página do Tidal que abriu no navegador",
                        };
                        ui.label(RichText::new(text).color(theme().muted));
                        if desk.service == Service::Tidal
                            && secondary_button(ui, "", "Cancelar").clicked()
                        {
                            desk.cancel();
                        }
                    }
                });
                if clicked || enter {
                    let ctx = ui.ctx().clone();
                    desk.sign_in(move |page| open_page(page, &ctx));
                }
                ui.add_space(10.0);
                note(
                    ui,
                    match desk.service {
                        Service::Qobuz => {
                            "A senha vai só para o Qobuz e não é guardada. A sessão fica no \
                             Gerenciador de Credenciais do Windows."
                        }
                        Service::Tidal => {
                            "A senha é digitada só na página do Tidal. A sessão fica no \
                             Gerenciador de Credenciais do Windows."
                        }
                    },
                );
                if let Some(error) = &desk.error {
                    ui.add_space(10.0);
                    error_text(ui, error);
                }
                ui.add_space(28.0);
                terms(ui, desk.service);
                ui.add_space(24.0);
            });
    }

    fn streaming_shelf(&mut self, ui: &mut Ui, desk: &mut Desk, plays: bool) {
        // The first visit loads them; after an error, only the button tries again.
        if desk.favorites.is_none() && desk.error.is_none() {
            desk.refresh();
        }
        let name = desk.service.name();
        ui.horizontal(|ui| {
            if desk.service == Service::Qobuz {
                let hint = "Buscar no Qobuz";
                let edit = egui::TextEdit::singleline(&mut desk.query)
                    .hint_text(hint)
                    .margin(egui::Margin::symmetric(10, 7))
                    .desired_width(260.0);
                let field = ui.add(edit);
                field.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, hint));
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    desk.search();
                }
            }
            ui.add_enabled_ui(!desk.busy(), |ui| {
                if secondary_button(ui, icon::REFRESH, "Atualizar").clicked() {
                    desk.refresh();
                }
            });
            if secondary_button(ui, "", "Sair da conta").clicked() {
                desk.sign_out();
            }
            if desk.busy() {
                ui.add(egui::Spinner::new().size(16.0).color(theme().accent));
            }
        });
        if plays {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Qualidade").color(theme().muted));
                let now = qobuz::quality();
                for (quality, text) in qobuz::QUALITIES {
                    if chip(ui, now == quality, text).clicked() {
                        qobuz::set_quality(quality);
                    }
                }
            });
        } else {
            ui.add_space(4.0);
            let text = match desk.service {
                Service::Qobuz => {
                    "Sem o app_secret, o sixhz não toca o catálogo do Qobuz: um clique abre o \
                     álbum no site deles. Para tocar aqui, saia da conta e entre com ele."
                }
                Service::Tidal => "Um clique abre a música no Tidal.",
            };
            note(ui, text);
        }
        if let Some(error) = &desk.error {
            ui.add_space(4.0);
            error_text(ui, error);
        }
        terms(ui, desk.service);
        ui.add_space(8.0);

        if let Some((album, songs)) = desk.album.take() {
            let mut open = true;
            ui.horizontal(|ui| {
                open = !secondary_button(ui, "", "Voltar").clicked();
                let all = || songs.iter().map(|s| s.track.clone()).collect();
                if primary_button(ui, "", "Tocar o álbum").clicked() {
                    self.actions.push(Action::PlayInOrder(all(), 0));
                }
                ui.label(RichText::new(&album.title).font(bold(16.0)));
                ui.label(RichText::new(&album.artist).color(theme().muted));
            });
            ui.add_space(8.0);
            self.songs(ui, name, &songs, plays);
            if open && desk.album.is_none() {
                desk.album = Some((album, songs));
            }
            return;
        }
        if desk.found.is_some() {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Resultados da busca").font(bold(14.0)));
                if secondary_button(ui, "", "Voltar às favoritas").clicked() {
                    (desk.found, desk.query) = (None, String::new());
                }
            });
        }
        let Some(shelf) = desk.shown() else {
            return;
        };
        let Shelf {
            albums,
            songs,
            artists,
        } = shelf.clone();
        ui.horizontal(|ui| {
            for (tab, label) in [
                (Tab::Albums, count(albums.len(), "álbum", "álbuns")),
                (Tab::Songs, count(songs.len(), "faixa", "faixas")),
                (Tab::Artists, count(artists.len(), "artista", "artistas")),
            ] {
                if chip(ui, desk.tab == tab, &label).clicked() {
                    desk.tab = tab;
                }
            }
        });
        ui.add_space(8.0);
        match desk.tab {
            Tab::Albums if albums.is_empty() => note(ui, "Nenhum álbum aqui."),
            Tab::Songs if songs.is_empty() => note(ui, "Nenhuma faixa aqui."),
            Tab::Artists if artists.is_empty() => note(ui, "Nenhum artista aqui."),
            Tab::Albums => {
                if let Some(i) = self.stream_albums(ui, name, &albums, plays) {
                    desk.open_album(&albums[i]);
                }
            }
            Tab::Songs => self.songs(ui, name, &songs, plays),
            Tab::Artists => names(ui, &artists),
        }
    }

    /// The album that was clicked, when the music plays here.
    fn stream_albums(
        &mut self,
        ui: &mut Ui,
        name: &str,
        albums: &[Album],
        plays: bool,
    ) -> Option<usize> {
        let mut opened = None;
        ScrollArea::vertical()
            .id_salt("streaming-albums")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = ui.available_width() - 12.0;
                let columns = columns(width, TILE);
                let size = tile_size(width, columns);
                let lines = albums.len().div_ceil(columns);
                rows(ui, size + 50.0 + GAP, lines, |ui, row| {
                    let from = row * columns;
                    let to = (from + columns).min(albums.len());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        for (i, album) in albums.iter().enumerate().take(to).skip(from) {
                            let response = self.stream_tile(ui, album, size);
                            if !plays {
                                open_at(ui, response, name, &album.title, album.url.as_deref());
                            } else if as_button(ui, response, &format!("Abrir {}", album.title))
                                .clicked()
                            {
                                opened = Some(i);
                            }
                        }
                    });
                    ui.add_space(GAP);
                });
                self.follow_focus(ui);
            });
        opened
    }

    fn stream_tile(&mut self, ui: &mut Ui, album: &Album, size: f32) -> Response {
        let (rect, response) = ui.allocate_exact_size(vec2(size, size + 50.0), Sense::click());
        let cover = Rect::from_min_size(rect.min, Vec2::splat(size));
        self.cover(ui, cover, 6.0, &album.cover, &album.title);
        if let Some(text) = &album.badge {
            badge(ui, cover, text);
        }
        focus_ring(ui, &response, cover.expand(2.0), 8.0);
        let at = pos2(rect.left(), cover.bottom() + 7.0);
        let p = ui.painter();
        line(p, at, size, &album.title, bold(14.0), theme().text);
        let under = at + vec2(0.0, 20.0);
        line(p, under, size, &album.artist, body(13.0), theme().muted);
        response
    }

    fn songs(&mut self, ui: &mut Ui, name: &str, songs: &[Song], plays: bool) {
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical()
            .id_salt("streaming-songs")
            .auto_shrink([false, false])
            .show_rows(ui, ROW, songs.len(), |ui, rows| {
                for i in rows {
                    let song = &songs[i];
                    let response = self.song(ui, song);
                    if !plays {
                        let url = song.url.as_deref();
                        open_at(ui, response, name, &song.track.title, url);
                        continue;
                    }
                    let label = format!("Tocar {}", song.track.title);
                    let response = as_button(ui, response, &label);
                    if response.clicked() {
                        let all = songs.iter().map(|s| s.track.clone()).collect();
                        self.actions.push(Action::Play(all, i));
                    }
                    response.context_menu(|ui| {
                        if ui.button("Tocar a seguir").clicked() {
                            (self.actions).push(Action::PlayNext(vec![song.track.clone()]));
                        }
                        if ui.button("Adicionar à fila").clicked() {
                            (self.actions).push(Action::Enqueue(vec![song.track.clone()]));
                        }
                        if let Some(url) = &song.url
                            && ui.button(format!("Abrir no {name}")).clicked()
                        {
                            open_page(url, ui.ctx());
                        }
                    });
                }
            });
    }

    fn song(&mut self, ui: &mut Ui, song: &Song) -> Response {
        let track = &song.track;
        let size = vec2(ui.available_width(), ROW);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(rect, 6.0, theme().surface);
        }
        focus_ring(ui, &response, rect.shrink(2.0), 6.0);
        let cover = Rect::from_min_size(rect.min + vec2(6.0, 6.0), Vec2::splat(40.0));
        self.cover(ui, cover, 4.0, &track.id, &track.album);
        let y = rect.center().y;
        let x = cover.right() + 12.0;
        let album = rect.left() + rect.width() * 0.5;
        let quality = rect.right() - 190.0;
        let p = ui.painter();
        let (text, muted) = (theme().text, theme().muted);
        let width = album - x - 16.0;
        line(p, pos2(x, y - 20.0), width, &track.title, body(14.5), text);
        line(p, pos2(x, y + 1.0), width, &track.artist, body(12.5), muted);
        let width = quality - album - 16.0;
        line(
            p,
            pos2(album, y - 9.0),
            width,
            &track.album,
            body(13.0),
            muted,
        );
        let ink = if song.hi_res { theme().gold } else { muted };
        line(
            p,
            pos2(quality, y - 8.0),
            124.0,
            &song.quality,
            body(12.0),
            ink,
        );
        p.text(
            pos2(rect.right() - 12.0, y),
            Align2::RIGHT_CENTER,
            clock(track.seconds),
            body(13.0),
            muted,
        );
        response
    }
}

/// The boxes of the sign-in. True when Enter was pressed in one.
fn fields(ui: &mut Ui, desk: &mut Desk) -> bool {
    let form = &mut desk.form;
    let all = match desk.service {
        Service::Qobuz => vec![
            ("app_id", &mut form.app, false),
            ("app_secret (para tocar, opcional)", &mut form.key, true),
            ("E-mail da conta Qobuz", &mut form.email, false),
            ("Senha", &mut form.password, true),
        ],
        Service::Tidal => vec![("Client ID", &mut form.app, false)],
    };
    let mut enter = false;
    for (label, value, secret) in all {
        let name = ui.label(RichText::new(label).font(bold(13.0)));
        let edit = egui::TextEdit::singleline(value)
            .password(secret)
            .margin(egui::Margin::symmetric(10, 7))
            .desired_width(FIELD);
        let field = ui.add(edit).labelled_by(name.id);
        enter |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.add_space(4.0);
    }
    enter
}

fn names(ui: &mut Ui, artists: &[String]) {
    ScrollArea::vertical()
        .id_salt("streaming-artists")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            rows(ui, 30.0, artists.len(), |ui, i| {
                let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 30.0));
                let at = rect.left_center() - vec2(0.0, 10.0);
                let width = rect.width();
                line(
                    ui.painter(),
                    at,
                    width,
                    &artists[i],
                    body(15.0),
                    theme().text,
                );
            });
        });
}

fn terms(ui: &mut Ui, service: Service) {
    ui.horizontal_wrapped(|ui| match service {
        Service::Qobuz => {
            ui.label(RichText::new(qobuz::NOTICE).color(theme().muted));
            ui.hyperlink_to("Termos de uso da API do Qobuz", qobuz::TERMS);
        }
        Service::Tidal => {
            ui.hyperlink_to("Termos do Tidal para desenvolvedores", tidal::TERMS);
        }
    });
}

fn open_at(ui: &Ui, response: Response, name: &str, title: &str, url: Option<&str>) {
    let Some(url) = url else { return };
    let response = as_button(ui, response, &format!("Abrir {title} no {name}"));
    if response.on_hover_text(format!("Abrir no {name}")).clicked() {
        open_page(url, ui.ctx());
    }
}
