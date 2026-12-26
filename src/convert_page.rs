//! The window of the converter on the PC: the format, the quality, the folder, and how far it is.

use crate::app::{Action, App};
use crate::convert::{Choice, Format, Going, Job, Rate};
use crate::effect::Effect;
use crate::library::Track;
use crate::pages::{chip, note};
use crate::widgets::*;
use eframe::egui::{self, Context, Id, Label, RichText, Ui};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// In the data folder: where files are while they are made.
const WORKSHOP: &str = "convert";

#[derive(Default)]
pub struct Converter {
    /// What the window is open for.
    tracks: Option<Vec<Arc<Track>>>,
    pub job: Option<Job>,
    /// How the last one ended, and where, while its window is open.
    ended: Option<(Going, PathBuf)>,
    picked: Option<Receiver<Option<PathBuf>>>,
}

/// Where new files go until the listener chooses a folder.
fn usual() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").unwrap_or_default();
    Path::new(&home).join("Music").join("Convertidas")
}

impl App {
    /// Opens the window, with the one that is going when there is one.
    pub fn open_converter(&mut self, tracks: Vec<Arc<Track>>) {
        self.converter.ended = None;
        self.converter.tracks = Some(tracks);
        // Chosen each time: a forgotten one would change every copy.
        self.settings.convert.effect = Default::default();
    }

    pub fn start_conversion(&mut self, ctx: &Context, tracks: Vec<Arc<Track>>, to: &Path) {
        if self.converter.job.is_some() {
            return;
        }
        let shop = self.data_dir().join(WORKSHOP);
        let (sources, choice) = (self.sources(), self.settings.convert);
        let job = Job::start(ctx, sources, tracks, choice, to, &shop, Box::new(|_| ()));
        self.converter.job = Some(job);
    }

    pub fn follow_converter(&mut self, ctx: &Context) {
        if let Some(rx) = &self.converter.picked {
            match rx.try_recv() {
                Ok(folder) => {
                    self.converter.picked = None;
                    if folder.is_some() {
                        self.settings.convert_to = folder;
                        self.changed();
                    }
                }
                Err(TryRecvError::Disconnected) => self.converter.picked = None,
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(150));
                }
            }
        }
        let Some(going) = self.converter.job.as_ref().map(|j| j.going(ctx)) else {
            return;
        };
        if !going.over {
            return;
        }
        let job = self.converter.job.take();
        let to = job.map(|j| j.to).unwrap_or_default();
        // The new files are in the library too when its folders have them.
        if self.settings.folders.iter().any(|f| to.starts_with(f)) {
            self.start_scan();
        }
        match self.converter.tracks {
            Some(_) => self.converter.ended = Some((going, to)),
            None => self.notify(going.summary()),
        }
    }

    pub fn converter_window(&mut self, ctx: &Context) {
        let Some(tracks) = self.converter.tracks.clone() else {
            return;
        };
        let mut close = false;
        let modal = egui::Modal::new(Id::unique("converter")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(RichText::new("Converter músicas").font(serif(22.0)));
            ui.add_space(6.0);
            if let Some(going) = self.converter.job.as_ref().map(|j| j.going(ctx)) {
                close = self.conversion_going(ui, &going);
            } else if let Some((going, to)) = &self.converter.ended {
                ui.add(Label::new(going.summary()).wrap());
                if going.size > 0 {
                    note(ui, &crate::twins::size(going.size));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if going.size > 0 && primary_button(ui, icon::FOLDER, "Abrir a pasta").clicked()
                    {
                        let _ = std::process::Command::new("explorer").arg(to).spawn();
                    }
                    close = secondary_button(ui, "", "Fechar").clicked();
                });
            } else {
                close = self.conversion_choices(ui, tracks);
            }
        });
        if close || modal.should_close() {
            self.converter.tracks = None;
            self.converter.ended = None;
        }
    }

    /// What is chosen before it begins. True to close the window.
    fn conversion_choices(&mut self, ui: &mut Ui, tracks: Vec<Arc<Track>>) -> bool {
        let before = self.settings.convert;
        let mut now = before;
        choices(ui, &mut now, self.settings.effect);
        if now != before {
            self.settings.convert = now;
            self.changed();
        }
        if let Some(text) = now.warning(&tracks) {
            ui.add_space(8.0);
            ui.add(Label::new(RichText::new(text).color(theme().accent)).wrap());
        }
        let to = self.settings.convert_to.clone().unwrap_or_else(usual);
        ui.add_space(12.0);
        ui.label(RichText::new("Pasta").font(bold(14.0)));
        ui.add(Label::new(RichText::new(to.to_string_lossy()).color(theme().muted)).truncate());
        ui.add_space(4.0);
        let waiting = self.converter.picked.is_some();
        let other = ui.add_enabled_ui(!waiting, |ui| {
            secondary_button(ui, icon::FOLDER, "Escolher outra pasta")
        });
        if other.inner.clicked() {
            let (tx, rx) = mpsc::channel();
            self.converter.picked = Some(rx);
            std::thread::spawn(move || {
                let dialog =
                    rfd::FileDialog::new().set_title("Onde guardar as músicas convertidas");
                let _ = tx.send(dialog.pick_folder());
            });
        }
        ui.add_space(8.0);
        note(ui, crate::convert::PROMISE);
        ui.add_space(10.0);
        let text = format!("Converter {}", count(tracks.len(), "música", "músicas"));
        ui.horizontal(|ui| {
            if primary_button(ui, "", &text).clicked() {
                self.start_conversion(ui.ctx(), tracks, &to);
            }
            secondary_button(ui, "", "Cancelar").clicked()
        })
        .inner
    }

    fn conversion_going(&mut self, ui: &mut Ui, going: &Going) -> bool {
        let text = format!("{} de {}", going.done, going.all);
        ui.add(egui::ProgressBar::new(going.part).fill(theme().accent));
        ui.add_space(4.0);
        ui.add(Label::new(format!("{text} · {}", going.now)).truncate());
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if secondary_button(ui, "", "Parar").clicked()
                && let Some(job) = &self.converter.job
            {
                job.stop();
            }
            let hint =
                "A conversão continua. Para ver de novo, use “Converter” no menu de uma música";
            (secondary_button(ui, "", "Continuar em segundo plano").on_hover_text(hint)).clicked()
        })
        .inner
    }

    /// Of the menu of some tracks.
    pub fn converter_menu(&self, ui: &mut Ui, tracks: &[Arc<Track>]) -> Option<Action> {
        let shown = !self.settings.basic && crate::convert::fits(tracks);
        (shown && ui.button("Converter para outro formato").clicked())
            .then(|| Action::Convert(tracks.to_vec()))
    }
}

/// `heard` is the effect of the player.
fn choices(ui: &mut Ui, choice: &mut Choice, heard: Effect) {
    ui.horizontal(|ui| {
        for format in Format::ALL {
            if chip(ui, choice.format == format, format.name()).clicked() {
                choice.format = format;
            }
        }
    });
    note(ui, choice.format.about());
    ui.add_space(8.0);
    ui.label(RichText::new("Qualidade").font(bold(14.0)));
    ui.horizontal_wrapped(|ui| match choice.format {
        Format::Mp3 => {
            for (rate, name) in Rate::ALL {
                if chip(ui, choice.mp3 == rate, name).clicked() {
                    choice.mp3 = rate;
                }
            }
        }
        _ => {
            for (cd, name) in crate::convert::DEPTHS {
                if chip(ui, choice.cd == cd, name).clicked() {
                    choice.cd = cd;
                }
            }
        }
    });
    ui.add_space(8.0);
    ui.label(RichText::new("Efeito").font(bold(14.0)));
    ui.horizontal_wrapped(|ui| {
        for (effect, name) in Effect::offered([heard, choice.effect]) {
            if chip(ui, choice.effect == effect, &name).clicked() {
                choice.effect = effect;
            }
        }
    });
}
