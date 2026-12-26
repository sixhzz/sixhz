//! "Automáticas": the playlists of `smart.rs` on the PC.

use crate::app::{Action, App, View};
use crate::library::{Library, Track};
use crate::pages::{List, empty, summary, title};
use crate::smart::{self, Plays, RULES, Rule};
use crate::widgets::*;
use eframe::egui::{RichText, ScrollArea, Sense, Ui, pos2, vec2};
use std::sync::Arc;

/// The list on the page, made again when what it comes from changes.
#[derive(Default)]
pub struct SmartPage {
    made: Option<Made>,
}

struct Made {
    rule: Rule,
    lib: Arc<Library>,
    listens: usize,
    stars: usize,
    hour: u64,
    tracks: Vec<Arc<Track>>,
}

impl App {
    pub fn smart_page(&mut self, ui: &mut Ui, lib: &Arc<Library>, rule: Option<Rule>) {
        let Some(rule) = rule else {
            return self.smart_list(ui);
        };
        let hour = crate::app::now() / 3600;
        let stars = (self.settings.ratings.values())
            .map(|s| usize::from(*s))
            .sum();
        let fresh = self.smart.made.as_ref().is_some_and(|m| {
            (m.rule, m.listens, m.stars, m.hour) == (rule, self.listens.len(), stars, hour)
                && Arc::ptr_eq(&m.lib, lib)
        });
        if !fresh {
            let plays = Plays::new(&self.listens);
            let of = |t: &Track| self.stars(t);
            self.smart.made = Some(Made {
                rule,
                lib: lib.clone(),
                listens: self.listens.len(),
                stars,
                hour,
                tracks: smart::pick(rule, &lib.tracks, &plays, of, hour * 3600 + 3600),
            });
        }
        let tracks = (self.smart.made.as_ref()).map_or_else(Vec::new, |m| m.tracks.clone());
        if tracks.is_empty() {
            title(ui, rule.name(), "");
            return empty(ui, icon::PLAYLIST, "Nada por aqui ainda", rule.empty());
        }
        title(
            ui,
            rule.name(),
            &format!("{}. {}", rule.about(), summary(&tracks)),
        );
        ui.horizontal_wrapped(|ui| {
            self.play_buttons(ui, &tracks);
            let save = secondary_button(ui, icon::ADD, "Salvar como playlist");
            let why = "Guarda as músicas como estão agora. Esta lista continua mudando sozinha.";
            if save.on_hover_text(why).clicked() {
                let ids = tracks.iter().map(|t| t.id.clone()).collect();
                self.actions.push(Action::AskNewPlaylist(ids));
            }
        });
        ui.add_space(8.0);
        self.track_list(ui, &tracks, List::Mixed);
    }

    fn smart_list(&mut self, ui: &mut Ui) {
        title(
            ui,
            "Automáticas",
            "Playlists que se montam sozinhas, por regra",
        );
        ScrollArea::vertical()
            .id_salt("smart")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for rule in RULES {
                    let size = vec2(ui.available_width().min(760.0), 58.0);
                    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                    if response.hovered() || response.has_focus() {
                        ui.painter().rect_filled(rect, 8.0, theme().surface);
                    }
                    ui.painter().text(
                        pos2(rect.left() + 26.0, rect.center().y),
                        eframe::egui::Align2::CENTER_CENTER,
                        icon::PLAYLIST,
                        glyph(18.0),
                        theme().accent,
                    );
                    let at = pos2(rect.left() + 54.0, rect.top() + 9.0);
                    let room = rect.width() - 64.0;
                    line(
                        ui.painter(),
                        at,
                        room,
                        rule.name(),
                        bold(15.0),
                        theme().text,
                    );
                    let at = at + vec2(0.0, 21.0);
                    line(
                        ui.painter(),
                        at,
                        room,
                        rule.about(),
                        body(13.0),
                        theme().muted,
                    );
                    if as_button(ui, response, rule.name()).clicked() {
                        self.actions.push(Action::Go(View::Smart(Some(rule))));
                    }
                }
                if !self.settings.basic {
                    ui.add_space(10.0);
                    let new = secondary_button(ui, icon::ADD, "Criar com a minha regra");
                    let why = "Escolha notas, vezes ouvidas, qualidade, datas e palavras. A \
                               playlist se monta e se atualiza sozinha.";
                    if new.on_hover_text(why).clicked() {
                        self.new_rule();
                    }
                }
                ui.add_space(10.0);
                let text = "Elas mudam com o que você ouve e com as músicas que chegam.";
                ui.label(RichText::new(text).color(theme().muted));
            });
    }
}
