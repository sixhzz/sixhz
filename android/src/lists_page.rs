//! The pages of the favourites and the playlists, the sheets that ask for a playlist or a name, and
//! the stars.

use crate::app::{App, Page, Sheet};
use crate::bridge;
use crate::icons::{self, Icon};
use crate::library::Track;
use crate::lists::{Listed, ago};
use crate::pages::{ROW, rows_from, track_menu};
use crate::smart::RULES;
use crate::sync::STARS;
use crate::touch::{self, TOUCH, choice, icon_button, note, pill, play_all, row};
use crate::widgets::*;
use eframe::egui::{self, Rect, Sense, Ui, Vec2, pos2, vec2};
use std::sync::Arc;

fn songs(n: usize) -> String {
    count(n, "música", "músicas")
}

/// The favourites and the playlists, in the library.
pub fn section(app: &mut App, ui: &mut Ui) {
    let about = "Mais tocadas, nunca ouvidas, recentes e outras";
    let mut lists: Vec<(Option<Listed>, String, String)> = vec![
        (
            Some(Listed::Favorites),
            "Favoritas".into(),
            songs(app.lists.favorites().len()),
        ),
        (None, "Automáticas".into(), about.into()),
    ];
    let own = app.lists.playlists().iter().enumerate();
    lists.extend(own.map(|(i, l)| {
        let n = songs(l.songs.len());
        (Some(Listed::List(i)), l.name.clone(), n)
    }));
    ui.add_space(4.0);
    if pill(ui, "Nova playlist", true).clicked() {
        app.lists.adding.clear();
        ask_name(app, None);
    }
    ui.add_space(6.0);
    if lists.len() == 2 {
        note(
            ui,
            "Segure uma música, um álbum ou uma pasta para colocar numa playlist.",
        );
    }
    egui::ScrollArea::vertical()
        .id_salt("lists")
        .auto_shrink(false)
        .show_rows(ui, ROW, lists.len(), |ui, rows| {
            for (list, name, about) in &lists[rows] {
                let icon = match list {
                    Some(Listed::Favorites) => Icon::HeartFull,
                    Some(Listed::List(_)) => Icon::Queue,
                    Some(Listed::Smart(_)) | None => Icon::Magic,
                };
                let response = choice(ui, icon, name, about, false);
                let Some(list) = list else {
                    if response.clicked() {
                        app.pages.push(Page::Smart);
                    }
                    continue;
                };
                response.context_menu(|ui| {
                    ui.spacing_mut().button_padding = vec2(18.0, 14.0);
                    list_menu(app, ui, *list);
                });
                if response.clicked() {
                    app.pages.push(Page::List(*list));
                }
            }
        });
}

/// The playlists that make themselves from a rule.
pub fn smart(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Automáticas");
    note(
        ui,
        "Playlists que se montam sozinhas, com as músicas do celular e do PC.",
    );
    ui.add_space(6.0);
    rows_from(ui, "smart", None).show_rows(ui, ROW, RULES.len(), |ui, rows| {
        for rule in &RULES[rows] {
            if choice(ui, Icon::Magic, rule.name(), rule.about(), false).clicked() {
                app.pages.push(Page::List(Listed::Smart(*rule)));
            }
        }
    });
}

/// What can be done with a whole list.
fn list_menu(app: &mut App, ui: &mut Ui, list: Listed) {
    let on_pc = app.remote.on;
    if ui.button("Tocar a seguir").clicked() {
        let tracks = app.lists.shown(list, on_pc).here();
        app.add(tracks, true);
    }
    if ui.button("Adicionar à fila").clicked() {
        let tracks = app.lists.shown(list, on_pc).here();
        app.add(tracks, false);
    }
    let here = app.lists.shown(list, on_pc).here();
    crate::downloads_page::menu(app, ui, &here);
    if let Listed::Smart(rule) = list
        && ui.button("Salvar como playlist").clicked()
    {
        app.lists.adding = app.lists.shown(list, on_pc).songs.clone();
        app.lists.name = rule.name().into();
        app.open(Sheet::ListName(None));
    }
    if let Listed::List(i) = list {
        if ui.button("Mudar o nome").clicked() {
            ask_name(app, Some(i));
        }
        if ui.button("Excluir playlist").clicked() {
            app.open(Sheet::DeleteList(i));
        }
    }
}

fn ask_name(app: &mut App, of: Option<usize>) {
    let named = of.and_then(|i| app.lists.playlists().get(i));
    app.lists.name = named.map(|l| l.name.clone()).unwrap_or_default();
    app.open(Sheet::ListName(of));
}

/// One list: its songs play, are dragged to another place and taken out.
pub fn page(app: &mut App, ui: &mut Ui, list: Listed) {
    let name = match list {
        Listed::Favorites => "Favoritas".to_string(),
        Listed::List(i) => match app.lists.playlists().get(i) {
            Some(l) => l.name.clone(),
            None => {
                app.pages.pop();
                return;
            }
        },
        Listed::Smart(rule) => rule.name().to_string(),
    };
    let shown = app.lists.shown(list, app.remote.on);
    ui.horizontal(|ui| {
        let width = ui.available_width() - TOUCH - 8.0;
        ui.allocate_ui(vec2(width, TOUCH), |ui| {
            ui.set_min_size(vec2(width, TOUCH));
            touch::title(ui, &name);
        });
        let more = icon_button(ui, Icon::More, 20.0, theme().text, "Mais");
        egui::Popup::menu(&more).show(|ui| {
            ui.spacing_mut().button_padding = vec2(18.0, 14.0);
            list_menu(app, ui, list);
        });
    });
    let here = shown.here();
    let missing = shown.songs.len() - here.len();
    let seconds: f64 = here.iter().map(|t| t.seconds).sum();
    let mut facts = vec![songs(shown.songs.len())];
    if seconds > 0.0 {
        facts.push(long_time(seconds));
    }
    if missing > 0 {
        facts.push(count(missing, "não encontrada", "não encontradas"));
    }
    if let Listed::Smart(rule) = list {
        note(ui, rule.about());
    }
    note(ui, &facts.join(" · "));
    ui.add_space(6.0);
    if matches!(list, Listed::Smart(_)) && !app.lists.ready() {
        crate::pages::spinner(ui, "Contando o que você ouviu…");
        return;
    }
    if shown.songs.is_empty() {
        note(
            ui,
            match list {
                Listed::Favorites => "Toque no coração de uma música para ela aparecer aqui.",
                Listed::List(_) => {
                    "Segure uma música, um álbum ou uma pasta e escolha “Adicionar a uma playlist”."
                }
                Listed::Smart(rule) => rule.empty(),
            },
        );
        return;
    }
    if let Some(how) = play_all(ui, "Tocar tudo") {
        app.play_all(here.clone(), how);
    }
    if !app.only_on_pc(&here).is_empty() {
        crate::downloads_page::button(app, ui, &here);
    }
    ui.add_space(4.0);
    // Let go anywhere, also when the row it began in is no longer drawn.
    if let Some((from, to)) = app.lists.dragged
        && !ui.input(|i| i.pointer.any_down())
    {
        app.lists.dragged = None;
        app.move_in_list(list, from, to);
        ui.ctx().request_repaint();
        return;
    }
    let step = ROW + ui.spacing().item_spacing.y;
    let n = shown.songs.len();
    rows_from(ui, "list", None).show_rows(ui, ROW, n, |ui, rows| {
        let top = ui.max_rect().top();
        for i in rows.clone() {
            song_row(app, ui, list, &shown, i, &here);
        }
        let Some((from, _)) = app.lists.dragged else {
            return;
        };
        let Some(finger) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let at = (finger.y - top) / step + rows.start as f32;
        let to = (at.round().max(0.0) as usize).min(n);
        app.lists.dragged = Some((from, to));
        let y = top + (to as f32 - rows.start as f32) * step - ui.spacing().item_spacing.y / 2.0;
        let line = Rect::from_min_max(
            pos2(ui.max_rect().left(), y - 1.5),
            pos2(ui.max_rect().right(), y + 1.5),
        );
        ui.painter().rect_filled(line, 1.5, theme().accent);
        // Near an edge the list goes on by itself.
        let clip = ui.clip_rect();
        let pull = if finger.y < clip.top() + 48.0 {
            8.0
        } else if finger.y > clip.bottom() - 48.0 {
            -8.0
        } else {
            0.0
        };
        if pull != 0.0 {
            ui.scroll_with_delta(vec2(0.0, pull));
        }
        ui.ctx().request_repaint();
    });
}

fn song_row(
    app: &mut App,
    ui: &mut Ui,
    list: Listed,
    shown: &crate::lists::Shown,
    i: usize,
    here: &[Arc<Track>],
) {
    let song = &shown.songs[i];
    let track = &shown.tracks[i];
    let (rect, response) = row(ui, ROW);
    let held = app.lists.dragged.is_some_and(|(from, _)| from == i);
    if held {
        ui.painter().rect_filled(rect, 8.0, theme().hover);
    }
    let own = !matches!(list, Listed::Smart(_));
    let side = if own { TOUCH } else { 6.0 };
    let text = Rect::from_min_max(rect.min + vec2(6.0, 0.0), rect.max - vec2(side, 0.0));
    match track {
        Some(t) => touch::two_lines(
            ui,
            text,
            &t.title,
            &format!("{} · {}", t.artist, t.album),
            theme().text,
        ),
        None => touch::two_lines(
            ui,
            text,
            &song.title,
            &format!("{} · não encontrada", song.artist),
            theme().muted,
        ),
    }
    if !own {
        if let Some(t) = track {
            track_menu(app, &response, None, || vec![t.clone()]);
        }
        if response.clicked() {
            app.play(here.to_vec(), i);
        }
        return;
    }
    let grip = pos2(rect.right() - TOUCH / 2.0, rect.center().y);
    let place = Rect::from_center_size(grip, Vec2::splat(TOUCH));
    let handle = ui.interact(place, egui::Id::unique(("grip", i)), Sense::drag());
    icons::paint(ui.painter(), grip, 20.0, Icon::Grip, theme().muted);
    let label = format!("Mover “{}”", song.title);
    handle.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
    if handle.drag_started() {
        app.lists.dragged = Some((i, i));
    }
    let out = match list {
        Listed::Favorites => "Tirar das favoritas",
        _ => "Tirar da playlist",
    };
    let mut gone = false;
    match track {
        Some(t) => track_menu(app, &response, Some((out, &mut gone)), || vec![t.clone()]),
        None => {
            response.context_menu(|ui| {
                ui.spacing_mut().button_padding = vec2(18.0, 14.0);
                gone = ui.button(out).clicked();
            });
        }
    }
    if gone {
        app.remove_from_list(list, i);
    } else if response.clicked() && track.is_some() {
        let before = shown.tracks[..i].iter().flatten().count();
        app.play(here.to_vec(), before);
    }
}

/// Chooses the playlist that gets the songs in `lists.adding`.
pub fn add_to(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Adicionar a uma playlist");
    note(ui, &songs(app.lists.adding.len()));
    ui.add_space(8.0);
    if pill(ui, "Nova playlist", true).clicked() {
        app.sheets.pop();
        ask_name(app, None);
        return;
    }
    ui.add_space(6.0);
    let lists: Vec<(String, usize)> = (app.lists.playlists().iter())
        .map(|l| (l.name.clone(), l.songs.len()))
        .collect();
    rows_from(ui, "add-to", None).show_rows(ui, ROW, lists.len(), |ui, rows| {
        for i in rows {
            let (name, n) = &lists[i];
            if choice(ui, Icon::Queue, name, &songs(*n), false).clicked() {
                app.close();
                app.put_in_list(i);
            }
        }
    });
}

/// The name of a new playlist, or another one for the playlist `of`.
pub fn name(app: &mut App, ui: &mut Ui, of: Option<usize>) {
    touch::title(
        ui,
        match of {
            Some(_) => "Mudar o nome",
            None => "Nova playlist",
        },
    );
    if of.is_none() && !app.lists.adding.is_empty() {
        note(ui, &format!("Com {}", songs(app.lists.adding.len())));
    }
    ui.add_space(8.0);
    let field = egui::TextEdit::singleline(&mut app.lists.name)
        .hint_text("Nome da playlist")
        .char_limit(80)
        .font(body(18.0))
        .margin(vec2(14.0, 12.0))
        .desired_width(f32::INFINITY);
    let response = ui.add(field);
    if app.fresh {
        response.request_focus();
        bridge::keyboard(true);
    } else if response.gained_focus() {
        bridge::keyboard(true);
    }
    let entered = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    ui.add_space(10.0);
    if (pill(ui, "Salvar", true).clicked() || entered) && !app.lists.name.trim().is_empty() {
        let name = std::mem::take(&mut app.lists.name);
        app.close();
        match of {
            Some(i) => app.rename_list(i, &name),
            None => {
                let with = app.lists.adding.len();
                let i = app.new_list(&name);
                if with > 0 {
                    app.notify(format!("“{}” criada com {}", name.trim(), songs(with)));
                } else {
                    app.pages.push(Page::List(Listed::List(i)));
                }
            }
        }
    }
}

pub fn delete(app: &mut App, ui: &mut Ui, i: usize) {
    let Some(list) = app.lists.playlists().get(i) else {
        app.close();
        return;
    };
    let (name, n) = (list.name.clone(), list.songs.len());
    touch::title(ui, &format!("Excluir “{name}”?"));
    ui.add_space(6.0);
    let what = match app.settings.pc {
        Some(_) => "A playlist sai do celular e do PC.",
        None => "A playlist sai do celular.",
    };
    note(
        ui,
        &format!("{what} {} e os arquivos continuam onde estão.", songs(n)),
    );
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        if pill(ui, "Excluir", true).clicked() {
            app.close();
            app.delete_list(i);
        }
        if pill(ui, "Cancelar", false).clicked() {
            app.close();
        }
    });
}

/// Five stars to tap. The one that is already the last takes them all away.
pub fn stars(app: &mut App, ui: &mut Ui, track: &Track) {
    let now = app.stars(track);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for n in 1..=STARS {
            let (icon, ink) = if n <= now {
                (Icon::StarFull, theme().accent)
            } else {
                (Icon::Star, theme().muted)
            };
            let label = count(n.into(), "estrela", "estrelas");
            if icon_button(ui, icon, 22.0, ink, &label).clicked() {
                app.rate(track, if n == now { 0 } else { n });
            }
        }
    });
}

/// The stars of what plays, and how often it was heard.
pub fn rating(app: &mut App, ui: &mut Ui) {
    let Some(entry) = app.player.current() else {
        app.close();
        return;
    };
    let track = entry.track.clone();
    touch::title(ui, "Nota");
    note(ui, &format!("{} · {}", track.title, track.artist));
    ui.add_space(10.0);
    stars(app, ui, &track);
    ui.add_space(10.0);
    note(ui, &heard(app.plays(&track)));
    note(ui, "Toque de novo na última estrela para tirar a nota.");
}

pub fn heard(plays: usize) -> String {
    match plays {
        0 => "Ainda não ouvida".into(),
        n => format!("Ouvida {}", count(n, "vez", "vezes")),
    }
}

/// How the phone and the PC are kept the same, in the settings.
pub fn settings(app: &mut App, ui: &mut Ui) {
    touch::heading(ui, "Celular e PC iguais");
    if app.settings.pc.is_none() {
        note(
            ui,
            "Conecte o PC em “No PC” para as playlists, as favoritas, as notas e o que você ouve \
             ficarem iguais nos dois.",
        );
        return;
    }
    note(
        ui,
        "Playlists, favoritas, notas e o que você ouve ficam iguais nos dois sozinhos, sempre que \
         o sixhz está aberto aqui e no PC, na mesma rede.",
    );
    ui.add_space(6.0);
    let (trouble, at) = app.lists.met();
    let last = match at {
        Some(at) => format!("Última vez: {}.", ago(at)),
        None => "Ainda não foi feito.".into(),
    };
    let state = match trouble {
        _ if app.lists.syncing() => "Sincronizando…".into(),
        Some(crate::client::OLD_PC) => "O sixhz do PC precisa ser atualizado.".into(),
        Some(_) => format!("O PC não respondeu agora. {last}"),
        None => last,
    };
    note(ui, &state);
    let on = app.settings.sync_sound;
    let about = "O equalizador e as predefinições também";
    let shown = !app.settings.basic;
    if shown && choice(ui, Icon::Equalizer, "Sincronizar o som", about, on).clicked() {
        app.settings.sync_sound = !on;
        app.changed();
        app.lists.soon();
    }
    if pill(ui, "Sincronizar agora", false).clicked() {
        app.sync_now();
    }
}

/// The heart and the stars of what plays, at the sides of a line.
pub fn marks(app: &mut App, ui: &mut Ui, rect: Rect, track: &Track) {
    let side = |x: f32| Rect::from_center_size(pos2(x, rect.center().y), Vec2::splat(TOUCH));
    let button = |ui: &mut Ui, place: Rect, icon, ink, label: &str| {
        let response = ui.interact(place, egui::Id::unique(label.to_string()), Sense::click());
        icons::paint(ui.painter(), place.center(), 22.0, icon, ink);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        response.clicked()
    };
    let (icon, ink, label) = if app.is_favorite(track) {
        (Icon::HeartFull, theme().accent, "Tirar das favoritas")
    } else {
        (Icon::Heart, theme().text, "Favoritar")
    };
    if button(ui, side(rect.left() + TOUCH / 2.0), icon, ink, label) {
        app.toggle_favorite(track);
    }
    let stars = app.stars(track);
    let (icon, ink) = if stars > 0 {
        (Icon::StarFull, theme().accent)
    } else {
        (Icon::Star, theme().text)
    };
    let place = side(rect.right() - TOUCH / 2.0);
    if button(ui, place, icon, ink, "Nota") {
        app.open(Sheet::Rating);
    }
    if stars > 0 {
        touch::centered(ui, place, &stars.to_string(), 11.0, theme().on_accent);
    }
}
