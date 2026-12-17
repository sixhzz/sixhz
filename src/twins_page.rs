//! "Músicas repetidas" on the PC: the files of each song side by side, the ones to keep marked by
//! the listener. The others go to the Recycle Bin, and the playlists follow to what stays.

use crate::app::App;
use crate::library::Library;
use crate::organize::Bin;
use crate::pages::{empty, title};
use crate::source::TrackId;
use crate::twins::{self, Going, Group};
use crate::widgets::*;
use eframe::egui::{self, Context, Label, RichText, ScrollArea, Ui};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

#[derive(Default)]
pub struct TwinsPage {
    of: Option<Arc<Library>>,
    groups: Vec<Group>,
    /// The listener pressed the button and has to confirm.
    asking: bool,
    job: Option<Receiver<(Going, std::io::Result<()>)>>,
}

impl App {
    pub fn twins_page(&mut self, ui: &mut Ui, lib: &Arc<Library>) {
        let fresh = (self.twins.of.as_ref()).is_some_and(|of| Arc::ptr_eq(of, lib));
        if !fresh {
            self.twins.groups = twins::find(&lib.files());
            self.twins.of = Some(lib.clone());
        }
        if self.twins.groups.is_empty() {
            title(ui, "Músicas repetidas", "");
            let text = "Cada música da biblioteca está em um arquivo só.";
            return empty(ui, icon::TRACK, "Nenhuma repetida", text);
        }
        let songs = count(self.twins.groups.len(), "música", "músicas");
        let about = format!("{songs} em mais de um arquivo. Marque o que fica.");
        title(ui, "Músicas repetidas", &about);
        let playing = self.player.current().map(|e| e.track.id.clone());
        let going = twins::going(&self.twins.groups, playing.as_ref());
        ui.horizontal(|ui| {
            if self.twins.job.is_some() {
                ui.add(egui::Spinner::new().size(14.0).color(theme().accent));
                ui.label("Movendo para a Lixeira…");
                return;
            }
            let n = going.files.len();
            let files = count(n, "arquivo", "arquivos");
            let text = format!(
                "Mover {files} para a Lixeira ({})",
                twins::size(going.bytes)
            );
            let go = ui.add_enabled_ui(n > 0, |ui| primary_button(ui, icon::DELETE, &text));
            self.twins.asking |= go.inner.clicked();
        });
        ui.add_space(10.0);
        ScrollArea::vertical()
            .id_salt("twins")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(860.0));
                let mut part = None;
                for group in &mut self.twins.groups {
                    if part != Some(group.same_album) {
                        part = Some(group.same_album);
                        let (name, about) = if group.same_album {
                            (
                                "No mesmo álbum",
                                "O melhor arquivo de cada uma já vem marcado.",
                            )
                        } else {
                            (
                                "Em álbuns diferentes",
                                "Pode ser de propósito, como numa coletânea. Todos vêm marcados \
                                 para ficar.",
                            )
                        };
                        ui.add_space(8.0);
                        ui.label(RichText::new(name).font(serif(22.0)));
                        ui.label(RichText::new(about).color(theme().muted));
                        ui.add_space(6.0);
                    }
                    show(ui, group, playing.as_ref());
                }
                ui.add_space(20.0);
            });
        if self.twins.asking {
            self.ask_to_recycle(ui.ctx(), going);
        }
    }

    fn ask_to_recycle(&mut self, ctx: &Context, going: Going) {
        let mut chose = None;
        let modal = egui::Modal::new(egui::Id::unique("twins")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new("Mover para a Lixeira?").font(serif(22.0)));
            ui.add_space(6.0);
            let files = count(going.files.len(), "arquivo vai", "arquivos vão");
            let text = format!(
                "{files} para a Lixeira do Windows, de onde dá para restaurar. As playlists e as \
                 favoritas passam a usar o arquivo que fica."
            );
            ui.add(Label::new(text).wrap());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if primary_button(ui, icon::DELETE, "Mover").clicked() {
                    chose = Some(true);
                }
                if secondary_button(ui, "", "Cancelar").clicked() {
                    chose = Some(false);
                }
            });
        });
        if modal.should_close() {
            chose = chose.or(Some(false));
        }
        match chose {
            Some(true) => self.recycle_twins(ctx, going, self.organizer.bin()),
            Some(false) => self.twins.asking = false,
            None => {}
        }
    }

    pub fn recycle_twins(&mut self, ctx: &Context, going: Going, bin: Arc<dyn Bin>) {
        self.twins.asking = false;
        let (tx, rx) = mpsc::channel();
        self.twins.job = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let done = bin.recycle(&going.files);
            let _ = tx.send((going, done));
            ctx.request_repaint();
        });
    }

    pub fn follow_twins(&mut self, ctx: &Context) {
        let Some(job) = &self.twins.job else {
            return;
        };
        let Ok((mut going, done)) = job.try_recv() else {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        };
        self.twins.job = None;
        let gone = |id: &TrackId| id.path().is_some_and(|p| !p.exists());
        going.instead.retain(|id, _| gone(id));
        self.replace_files(&going.instead);
        let left: Vec<&PathBuf> = going.files.iter().filter(|f| f.exists()).collect();
        if let Err(e) = &done {
            crate::log::write(&format!("could not recycle the repeated files: {e}"));
        }
        self.notify(match left.len() {
            0 => format!(
                "{} para a Lixeira",
                count(going.files.len(), "arquivo foi", "arquivos foram")
            ),
            n => format!(
                "{} sair do lugar. Veja se outro programa os usa.",
                count(n, "arquivo não pôde", "arquivos não puderam")
            ),
        });
        self.start_scan();
    }
}

fn show(ui: &mut Ui, group: &mut Group, playing: Option<&TrackId>) {
    let frame = egui::Frame::new()
        .fill(theme().surface)
        .corner_radius(10)
        .inner_margin(12);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let first = &group.files[0];
        let name = format!("{} · {}", first.title, first.artist);
        ui.add(Label::new(RichText::new(name).font(bold(15.0))).truncate());
        let mut toggled = None;
        for (i, t) in group.files.iter().enumerate() {
            ui.horizontal(|ui| {
                let mut keep = group.keep[i];
                let now = playing == Some(&t.id);
                let text = if keep { "Fica" } else { "Sai" };
                let check = ui.add_enabled(!now, egui::Checkbox::new(&mut keep, text));
                if check.clicked() {
                    toggled = Some(i);
                }
                ui.vertical(|ui| {
                    let mut facts = vec![t.quality(), twins::size(t.size)];
                    if !t.album.is_empty() {
                        facts.push(t.album.clone());
                    }
                    if now {
                        facts.push("tocando agora".into());
                    }
                    ui.add(Label::new(facts.join(" · ")).truncate());
                    let place = t.id.as_str();
                    let text = RichText::new(place).color(theme().muted).size(12.5);
                    ui.add(Label::new(text).truncate()).on_hover_text(place);
                });
            });
        }
        if let Some(i) = toggled {
            group.toggle(i);
        }
    });
    ui.add_space(8.0);
}

pub fn settings(app: &mut App, ui: &mut Ui) {
    ui.add_space(24.0);
    ui.label(RichText::new("Músicas repetidas").font(bold(16.0)));
    let text = "Acha a mesma música em formatos ou pastas diferentes. Você escolhe qual fica.";
    ui.label(RichText::new(text).color(theme().muted));
    ui.add_space(4.0);
    if secondary_button(ui, icon::SEARCH, "Procurar repetidas").clicked() {
        let view = crate::app::View::Twins;
        app.actions.push(crate::app::Action::Go(view));
    }
}
