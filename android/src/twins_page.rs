//! "Músicas repetidas" on the phone: the files of each song side by side, the ones to keep marked
//! by the listener. The others go to the trash of Android, which asks them once more.

use crate::app::App;
use crate::bridge;
use crate::icons::{self, Icon};
use crate::library::Library;
use crate::source::TrackId;
use crate::touch::{self, TOUCH, heading, note, pill, row};
use crate::twins::{self, Going, Group};
use crate::widgets::*;
use eframe::egui::{self, Rect, RichText, Ui, pos2};
use std::sync::Arc;

#[derive(Default)]
pub struct Twins {
    of: Option<Arc<Library>>,
    groups: Vec<Group>,
    asked: Option<Going>,
}

impl App {
    pub fn tick_twins(&mut self) {
        if self.twins.asked.is_none() {
            return;
        }
        let Some(yes) = bridge::take_grant(bridge::Files::Trash) else {
            return;
        };
        let Some(mut going) = self.twins.asked.take() else {
            return;
        };
        if !yes {
            return self.notify("Nada saiu do lugar.");
        }
        let gone = |id: &TrackId| id.path().is_some_and(|p| !p.exists());
        going.instead.retain(|id, _| gone(id));
        self.follow_moved(&going.instead);
        let n = going.files.iter().filter(|f| !f.exists()).count();
        self.notify(format!(
            "{} para a lixeira do Android, que guarda por 30 dias",
            count(n, "arquivo foi", "arquivos foram")
        ));
        self.start_scan();
    }
}

pub fn page(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Músicas repetidas");
    let lib = app.lib.clone();
    if !(app.twins.of.as_ref()).is_some_and(|of| Arc::ptr_eq(of, &lib)) {
        // A copy of one of the PC is deleted with the others of the PC, not here.
        let mut own = lib.files();
        own.retain(|t| !crate::downloads::is_copy(t));
        app.twins.groups = twins::find(&own);
        app.twins.of = Some(lib);
    }
    if app.twins.groups.is_empty() {
        note(ui, "Nenhuma: cada música do celular está em um arquivo só.");
        return;
    }
    let songs = count(app.twins.groups.len(), "música", "músicas");
    note(
        ui,
        &format!("{songs} em mais de um arquivo. Toque para marcar o que fica."),
    );
    ui.add_space(8.0);
    let playing = app.player.current().map(|e| e.track.id.clone());
    let going = twins::going(&app.twins.groups, playing.as_ref());
    if bridge::sdk() < 30 {
        note(
            ui,
            "Este Android não tem lixeira, então o sixhz não apaga nada aqui. Use a lista para \
             achar os arquivos e apague pelo app de arquivos.",
        );
    } else {
        let n = count(going.files.len(), "arquivo", "arquivos");
        let text = format!("Mover {n} para a lixeira");
        let ready = !going.files.is_empty() && app.twins.asked.is_none();
        let button = ui.add_enabled_ui(ready, |ui| pill(ui, &text, true));
        if !going.files.is_empty() {
            note(ui, &format!("Libera {}.", twins::size(going.bytes)));
        }
        if button.inner.clicked() {
            bridge::ask_files(bridge::Files::Trash, &going.files);
            app.twins.asked = Some(going);
        }
    }
    egui::ScrollArea::vertical()
        .id_salt("twins")
        .auto_shrink(false)
        .show(ui, |ui| {
            let mut part = None;
            for (g, group) in app.twins.groups.iter_mut().enumerate() {
                if part != Some(group.same_album) {
                    part = Some(group.same_album);
                    let (name, about) = if group.same_album {
                        (
                            "No mesmo álbum",
                            "O melhor arquivo de cada uma já vem marcado para ficar.",
                        )
                    } else {
                        (
                            "Em álbuns diferentes",
                            "Pode ser de propósito, como numa coletânea. Todos vêm marcados para \
                             ficar.",
                        )
                    };
                    heading(ui, name);
                    note(ui, about);
                }
                ui.push_id(g, |ui| show(ui, group, playing.as_ref()));
            }
            ui.add_space(24.0);
        });
}

fn show(ui: &mut Ui, group: &mut Group, playing: Option<&TrackId>) {
    ui.add_space(12.0);
    let first = &group.files[0];
    let name = format!("{} · {}", first.title, first.artist);
    ui.add(egui::Label::new(RichText::new(name).font(bold(15.5))).truncate());
    let mut toggled = None;
    for (i, t) in group.files.iter().enumerate() {
        let (rect, response) = row(ui, 64.0);
        let now = playing == Some(&t.id);
        let keep = group.keep[i] || now;
        let at = pos2(rect.left() + TOUCH / 2.0, rect.center().y);
        let (icon, ink) = match keep {
            true => (Icon::Check, theme().accent),
            false => (Icon::Close, theme().muted),
        };
        icons::paint(ui.painter(), at, 20.0, icon, ink);
        let text = Rect::from_min_max(pos2(rect.left() + TOUCH, rect.top()), rect.max);
        let state = match (now, keep) {
            (true, _) => "Tocando agora",
            (_, true) => "Fica",
            (_, false) => "Sai",
        };
        let title = format!("{state} · {} · {}", t.quality(), twins::size(t.size));
        let place = t.id.as_str();
        let place = place.strip_prefix("/storage/emulated/0/").unwrap_or(place);
        let ink = if keep { theme().text } else { theme().muted };
        touch::two_lines(ui, text, &title, place, ink);
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::CheckBox, !now, keep, format!("{state} {place}"))
        });
        if response.clicked() && !now {
            toggled = Some(i);
        }
    }
    if let Some(i) = toggled {
        group.toggle(i);
    }
}
