//! What the screens show of [`crate::downloads`]: the button of an album or a playlist, how far the
//! copies are, and what they take of the phone.

use crate::app::App;
use crate::bridge;
use crate::client;
use crate::downloads;
use crate::icons::Icon;
use crate::library::{Library, Track};
use crate::touch::{heading, icon_button, note, pill};
use crate::widgets::*;
use eframe::egui::{self, Context, Rect, RichText, Sense, Ui, pos2, vec2};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// What the screens keep of the copies from one frame to the next.
#[derive(Default)]
pub struct Copies {
    /// The change that these are of.
    version: Option<u64>,
    here: HashSet<String>,
    waiting: HashSet<String>,
    size: (usize, u64),
    /// The listener is asked whether all may go.
    deleting: bool,
    /// What is only on the PC.
    away: Option<Away>,
    /// The listener is asked whether all may come, with this much room on the phone.
    asking: Option<u64>,
}

struct Away {
    /// The two libraries that were compared.
    pc: Arc<Library>,
    own: Arc<Library>,
    tracks: Vec<Arc<Track>>,
}

/// Android gets slow, and refuses updates, when nothing is left.
const SPARE: u64 = 1_000_000_000;

/// The first of these that fit in so many bytes.
fn fitting(tracks: &[Arc<Track>], room: u64) -> &[Arc<Track>] {
    let mut sum = 0;
    let fit = tracks.iter().take_while(|t| {
        sum += t.size;
        sum <= room
    });
    &tracks[..fit.count()]
}

fn of_pc(track: &Track) -> Option<&str> {
    client::token(&track.id)
}

fn size(bytes: u64) -> String {
    let mega = bytes as f64 / 1e6;
    match mega {
        m if m >= 1000.0 => format!("{} GB", crate::eq::decimal(m / 1000.0, 1)),
        m => format!("{:.0} MB", m.max(1.0)),
    }
}

impl App {
    pub fn tick_downloads(&mut self, ctx: &Context) {
        let version = self.downloads.version();
        if self.copies.version != Some(version) {
            let first = self.copies.version.is_none();
            let was = std::mem::take(&mut self.copies.here);
            let (here, waiting) = self.downloads.tokens();
            let changed = here != was;
            self.copies = Copies {
                version: Some(version),
                here,
                waiting,
                size: self.downloads.size(),
                deleting: self.copies.deleting,
                away: None,
                asking: self.copies.asking,
            };
            // The library learns of them all at the end, or every now and then.
            if changed
                && !first
                && (!self.downloads.working() || self.copies.here.len().is_multiple_of(20))
            {
                self.start_scan();
            }
        }
        if let Some(text) = self.downloads.take_note() {
            self.start_scan();
            self.notify(text);
        }
        if self.downloads.working() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    /// Those of the PC that the phone has in no file.
    pub fn only_on_pc(&self, tracks: &[Arc<Track>]) -> Vec<Arc<Track>> {
        let away = |t: &&Arc<Track>| {
            of_pc(t).is_some_and(|token| !self.copies.here.contains(token)) && !self.lists.has(t)
        };
        tracks.iter().filter(away).cloned().collect()
    }

    /// Everything of the PC that can still be copied.
    fn all_away(&mut self) -> Vec<Arc<Track>> {
        let same = |a: &Arc<Library>, b| Arc::ptr_eq(a, b);
        if let Some(away) = &self.copies.away
            && same(&away.pc, &self.pc_lib)
            && same(&away.own, &self.lib)
        {
            return away.tracks.clone();
        }
        let mut away = self.only_on_pc(&self.pc_lib.tracks);
        // The file of these has a whole album.
        away.retain(|t| !t.inside);
        self.copies.away = Some(Away {
            pc: self.pc_lib.clone(),
            own: self.lib.clone(),
            tracks: away.clone(),
        });
        away
    }

    pub fn has_copy(&self, track: &Track) -> bool {
        of_pc(track).is_some_and(|t| self.copies.here.contains(t))
    }

    pub fn download(&mut self, tracks: &[Arc<Track>]) {
        let wanted = self.only_on_pc(tracks);
        match self.downloads.add(wanted.iter().map(|t| (**t).clone())) {
            Ok(0) => self.notify("Já está no celular, ou a caminho."),
            Ok(n) => {
                let what = count(n, "música vai", "músicas vão");
                self.notify(format!(
                    "{what} ser copiada{}",
                    if n == 1 { "" } else { "s" }
                ));
            }
            Err(e) => self.notify(format!("{e}.")),
        }
        self.copies.version = None;
    }

    /// The copies that these tracks have on the phone.
    fn copies_of(&self, tracks: &[Arc<Track>]) -> HashSet<String> {
        let token = |t: &Arc<Track>| match of_pc(t) {
            Some(token) => Some(token.to_string()),
            None if downloads::is_copy(t) => self.downloads.token_of(&t.id),
            None => None,
        };
        let all = tracks.iter().filter_map(token);
        all.filter(|t| self.copies.here.contains(t)).collect()
    }

    fn delete_copies(&mut self, tokens: &HashSet<String>) {
        self.downloads.remove(tokens);
        let what = count(tokens.len(), "cópia apagada", "cópias apagadas");
        self.notify(format!("{what}. No PC nada mudou."));
        self.copies.version = None;
        self.start_scan();
    }
}

/// In the menu of a track, an album, an artist, a folder or a list.
pub fn menu(app: &mut App, ui: &mut Ui, tracks: &[Arc<Track>]) {
    if !app.only_on_pc(tracks).is_empty() && ui.button("Baixar para o celular").clicked() {
        app.download(tracks);
    }
    let copies = app.copies_of(tracks);
    if !copies.is_empty() && ui.button("Apagar a cópia do celular").clicked() {
        app.delete_copies(&copies);
    }
}

/// Under the buttons of an album or a list that has music of the PC.
pub fn button(app: &mut App, ui: &mut Ui, tracks: &[Arc<Track>]) {
    if !tracks.iter().any(|t| of_pc(t).is_some()) {
        return;
    }
    ui.add_space(8.0);
    let waits = |t: &&Arc<Track>| of_pc(t).is_some_and(|t| app.copies.waiting.contains(t));
    let coming = tracks.iter().filter(waits).count();
    let away = app.only_on_pc(tracks);
    if coming > 0 {
        note(ui, &format!("Baixando para o celular: faltam {coming}."));
    } else if away.is_empty() {
        note(ui, "Guardado no celular: toca também sem o PC.");
    } else {
        let bytes = away.iter().map(|t| t.size).sum();
        let text = format!("Baixar para o celular · {}", size(bytes));
        if pill(ui, &text, false).clicked() {
            app.download(&away);
        }
    }
}

fn bytes(tracks: &[Arc<Track>]) -> u64 {
    tracks.iter().map(|t| t.size).sum()
}

/// On the page of the PC: all of its music comes at once, after the listener sees how much it is.
pub fn all(app: &mut App, ui: &mut Ui) {
    if app.downloads.working() {
        return;
    }
    let away = app.all_away();
    if away.is_empty() {
        return;
    }
    let text = match away.len() == app.pc_lib.tracks.len() {
        true => format!("Baixar tudo para o celular · {}", size(bytes(&away))),
        false => format!("Baixar o que falta · {}", size(bytes(&away))),
    };
    if pill(ui, &text, false).clicked() {
        app.copies.asking = bridge::free_space(app.downloads.dir()).or(Some(u64::MAX));
    }
}

/// The question before that, which takes the place of the page, so that it fits in a small phone.
/// False when nothing is asked.
pub fn asking(app: &mut App, ui: &mut Ui) -> bool {
    let Some(free) = app.copies.asking else {
        return false;
    };
    let away = app.all_away();
    if app.downloads.working() || away.is_empty() {
        app.copies.asking = None;
        return false;
    }
    egui::ScrollArea::vertical()
        .id_salt("all")
        .auto_shrink(false)
        .show(ui, |ui| question(app, ui, &away, free));
    true
}

fn question(app: &mut App, ui: &mut Ui, away: &[Arc<Track>], free: u64) {
    heading(ui, "Baixar para o celular");
    let fit = fitting(away, free.saturating_sub(SPARE));
    let songs = count(away.len(), "música", "músicas");
    let mut text = format!("{songs}, {}.", size(bytes(away)));
    if free < u64::MAX {
        text += &format!(" O celular tem {} livres.", size(free));
    }
    if fit.is_empty() {
        text += " Não cabe nenhuma: libere espaço antes.";
    } else if fit.len() < away.len() {
        let some = count(fit.len(), "cabe", "cabem");
        text += &format!(" Não cabe tudo: {some}, na ordem da biblioteca.");
    }
    text += " Mantenha o PC ligado e o celular no mesmo Wi-Fi. Se a conexão cair, continua de \
             onde parou.";
    note(ui, &text);
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if !fit.is_empty() {
            let go = format!("Baixar {}", count(fit.len(), "música", "músicas"));
            if pill(ui, &go, true).clicked() {
                app.copies.asking = None;
                app.download(fit);
            }
        }
        if pill(ui, "Agora não", false).clicked() {
            app.copies.asking = None;
        }
    });
}

/// How far the copies are, while there are some.
pub fn progress(app: &mut App, ui: &mut Ui) {
    let Some(p) = app.downloads.progress() else {
        return;
    };
    ui.horizontal(|ui| {
        let width = ui.available_width() - 56.0;
        ui.allocate_ui(vec2(width, 48.0), |ui| {
            ui.set_min_size(vec2(width, 48.0));
            ui.vertical(|ui| {
                let text = format!("Baixando {} de {}", (p.done + 1).min(p.all), p.all);
                ui.label(RichText::new(text).font(bold(15.0)));
                let (rect, _) = ui.allocate_exact_size(vec2(width, 4.0), Sense::hover());
                ui.painter().rect_filled(rect, 2.0, theme().line);
                let end = pos2(rect.left() + rect.width() * p.part, rect.bottom());
                let done = Rect::from_min_max(rect.min, end);
                ui.painter().rect_filled(done, 2.0, theme().accent);
                let under = match &p.stuck {
                    Some(why) => format!("Esperando: {why}."),
                    None => p.title.clone(),
                };
                let text = RichText::new(under).color(theme().muted).size(13.5);
                ui.add(egui::Label::new(text).truncate());
            });
        });
        let text = "Parar de baixar";
        if icon_button(ui, Icon::Close, 18.0, theme().muted, text).clicked() {
            app.downloads.cancel();
            app.notify("A cópia parou. O que já chegou fica no celular.");
        }
    });
    ui.add_space(4.0);
}

/// What the copies take of the phone, in the settings.
pub fn settings(app: &mut App, ui: &mut Ui) {
    let (files, bytes) = app.copies.size;
    if files == 0 && app.settings.pc.is_none() {
        return;
    }
    heading(ui, "Baixadas do PC");
    progress(app, ui);
    if files == 0 {
        note(
            ui,
            "Abra um álbum ou uma playlist do PC e toque em “Baixar para o celular” para ouvir \
             fora de casa, sem Wi-Fi. Para levar a biblioteca inteira, use “Baixar tudo” na aba \
             No PC.",
        );
        return;
    }
    let songs = count(files, "música", "músicas");
    note(
        ui,
        &format!(
            "{songs} · {}. Aparecem na biblioteca do celular. Se o sixhz for desinstalado, o \
             Android as apaga junto; no PC nada muda.",
            size(bytes)
        ),
    );
    ui.add_space(8.0);
    if !app.copies.deleting {
        if pill(ui, "Apagar as baixadas", false).clicked() {
            app.copies.deleting = true;
        }
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if pill(ui, "Apagar todas", true).clicked() {
            let all = app.copies.here.clone();
            app.copies.deleting = false;
            app.delete_copies(&all);
        }
        if pill(ui, "Cancelar", false).clicked() {
            app.copies.deleting = false;
        }
    });
}
