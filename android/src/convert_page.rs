//! The converter on the phone: the format, the quality, and how far it is. The new files go to a
//! folder of their own in the shared music folder.

use crate::app::{App, Sheet};
use crate::bridge;
use crate::convert::{self, Format, Job, Rate};
use crate::effect::Effect;
use crate::library::Track;
use crate::touch::{self, chip, note, pill};
use crate::widgets::*;
use eframe::egui::{self, Context, RichText, Ui};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// In the folder of the app: where files are while they are made.
const WORKSHOP: &str = "convert";
/// In the music folder of the phone.
const FOLDER: &str = "Convertidas";

/// It goes on when Android closes the screens, and the next ones find it here.
static JOB: Mutex<Option<Job>> = Mutex::new(None);

fn job() -> MutexGuard<'static, Option<Job>> {
    JOB.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub struct Converter {
    tracks: Vec<Arc<Track>>,
    /// Waits for the permission that old versions of Android ask for.
    asked: bool,
}

fn folder() -> PathBuf {
    let first = bridge::music_folders().into_iter().next();
    first
        .unwrap_or_else(|| PathBuf::from("/storage/emulated/0/Music"))
        .join(FOLDER)
}

impl App {
    pub fn open_converter(&mut self, tracks: Vec<Arc<Track>>) {
        self.converter = Converter {
            tracks,
            asked: false,
        };
        // Chosen each time: a forgotten one would change every copy.
        self.settings.convert.effect = Default::default();
        self.open(Sheet::Convert);
    }

    fn convert(&mut self, ctx: &Context) {
        let tracks = self.converter.tracks.clone();
        let shop = self.data_dir().join(WORKSHOP);
        let (sources, choice) = (self.sources(), self.settings.convert);
        let mut job = job();
        if job.is_none() {
            let tell = Box::new(bridge::converting);
            *job = Some(Job::start(
                ctx,
                sources,
                tracks,
                choice,
                &folder(),
                &shop,
                tell,
            ));
        }
    }

    pub fn tick_converter(&mut self, ctx: &Context) {
        if self.converter.asked
            && let Some(yes) = bridge::take_grant(bridge::Files::Write)
        {
            self.converter.asked = false;
            match yes {
                true => self.convert(ctx),
                false => self.notify("O Android precisa da sua permissão para gravar."),
            }
        }
        let mut job = job();
        let Some(going) = job.as_ref().map(|j| j.going(ctx)).filter(|g| g.over) else {
            return;
        };
        *job = None;
        drop(job);
        if self.sheets.last() == Some(&Sheet::Convert) {
            self.close();
        }
        self.notify(going.summary());
        self.start_scan();
    }
}

pub fn page(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Converter músicas");
    let going = job().as_ref().map(|j| j.going(ui.ctx()));
    if let Some(going) = going {
        ui.add_space(8.0);
        ui.add(egui::ProgressBar::new(going.part).fill(theme().accent));
        ui.add_space(8.0);
        let text = format!("{} de {} · {}", going.done, going.all, going.now);
        ui.add(egui::Label::new(RichText::new(text).font(body(16.0))).truncate());
        ui.add_space(8.0);
        if pill(ui, "Parar", false).clicked()
            && let Some(job) = &*job()
        {
            job.stop();
        }
        ui.add_space(8.0);
        note(ui, "Pode fechar esta tela: a conversão continua.");
        return;
    }
    let before = app.settings.convert;
    let mut now = before;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        for format in Format::ALL {
            if chip(ui, format.name(), now.format == format).clicked() {
                now.format = format;
            }
        }
    });
    note(ui, now.format.about());
    ui.add_space(8.0);
    touch::heading(ui, "Qualidade");
    ui.horizontal_wrapped(|ui| match now.format {
        Format::Mp3 => {
            for (rate, name) in Rate::ALL {
                if chip(ui, name, now.mp3 == rate).clicked() {
                    now.mp3 = rate;
                }
            }
        }
        _ => {
            for (cd, name) in convert::DEPTHS {
                if chip(ui, name, now.cd == cd).clicked() {
                    now.cd = cd;
                }
            }
        }
    });
    touch::heading(ui, "Efeito");
    ui.horizontal_wrapped(|ui| {
        for (effect, name) in Effect::offered([app.settings.effect, now.effect]) {
            if chip(ui, &name, now.effect == effect).clicked() {
                now.effect = effect;
            }
        }
    });
    if now != before {
        app.settings.convert = now;
        app.changed();
    }
    if let Some(text) = now.warning(&app.converter.tracks) {
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new(text).color(theme().accent).size(14.5)).wrap());
    }
    ui.add_space(12.0);
    let n = app.converter.tracks.len();
    let text = format!("Converter {}", count(n, "música", "músicas"));
    let ready = n > 0 && !app.converter.asked;
    let go = ui.add_enabled_ui(ready, |ui| pill(ui, &text, true));
    if go.inner.clicked() {
        // From Android 11 on an app may add music to the shared folders by itself.
        if bridge::sdk() < 30 {
            app.converter.asked = true;
            bridge::ask_files(bridge::Files::Write, &[]);
        } else {
            app.convert(ui.ctx());
        }
    }
    ui.add_space(8.0);
    note(
        ui,
        &format!("Vão para a pasta Music/{FOLDER}. {}", convert::PROMISE),
    );
    ui.add_space(16.0);
}
