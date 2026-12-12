//! The "Mesma vibe" page: choose a track, get the ones that sound like it.

use crate::app::{Action, App};
use crate::library::{Library, Track};
use crate::pages::{List, note};
use crate::source::TrackId;
use crate::widgets::*;
use eframe::egui::{
    self, Label, Rect, RichText, ScrollArea, Sense, TextEdit, Ui, Vec2, pos2, vec2,
};
use std::sync::Arc;
use std::time::Duration;

const MOST: usize = 40;

/// The list on screen and what it was made from.
struct Shown {
    base: TrackId,
    version: u64,
    lib: Arc<Library>,
    tracks: Vec<Arc<Track>>,
}

#[derive(Default)]
pub struct VibePage {
    base: Option<TrackId>,
    text: String,
    shown: Option<Shown>,
}

impl VibePage {
    pub fn choose(&mut self, id: TrackId) {
        self.base = Some(id);
        self.text.clear();
    }
}

impl App {
    pub fn vibe_page(&mut self, ui: &mut Ui, lib: &Arc<Library>) {
        ui.label(RichText::new("Mesma vibe").font(serif(32.0)));
        let text = "Escolha uma música e o sixhz acha as parecidas na sua biblioteca.";
        ui.label(RichText::new(text).color(theme().muted));
        ui.add_space(6.0);
        ui.add(
            TextEdit::singleline(&mut self.vibe.text)
                .id(egui::Id::unique("vibe-search"))
                .hint_text("Digite o nome de uma música ou artista")
                .margin(egui::Margin::symmetric(12, 8))
                .desired_width(420.0),
        );
        ui.add_space(8.0);

        if !self.vibe.text.trim().is_empty() {
            return self.vibe_choices(ui, lib);
        }
        // Something to begin with: what is playing, or the last thing that was.
        let known = |id: &TrackId| lib.track(id).is_some();
        if !self.vibe.base.as_ref().is_some_and(known) {
            let playing = self.player.current().map(|e| e.track.id.clone());
            let heard = self.settings.history.iter().cloned();
            self.vibe.base = playing.into_iter().chain(heard).find(known);
        }
        let Some(base) = self.vibe.base.as_ref().and_then(|id| lib.track(id)) else {
            return;
        };

        let missing = self.sounds.missing();
        if missing > 0 {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(76.0), Sense::hover());
            self.track_cover(ui, rect, 6.0, base);
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new("Parecidas com").color(theme().muted));
                let title = RichText::new(&base.title).font(serif(24.0));
                ui.add(Label::new(title).truncate());
                let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 18.0));
                self.artists_line(
                    ui,
                    rect,
                    (&base.artist, lib.credits(base)),
                    (body(14.0), theme().muted),
                    ui.scope_id().with("artists"),
                    |name| format!("Ir para o artista {name}"),
                );
            });
        });
        ui.add_space(8.0);
        if self.sounds.is_missing(&base.id) {
            self.sounds.hurry(&base.id);
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(16.0).color(theme().accent));
                note(ui, "Ouvindo essa música");
            });
            return;
        }

        // While the library is being measured, the list changes only now and then.
        let version = if missing > 0 {
            self.sounds.measured() / 100
        } else {
            u64::MAX
        };
        let shown = match self.vibe.shown.take() {
            Some(s) if s.base == base.id && s.version == version && Arc::ptr_eq(&s.lib, lib) => s,
            _ => Shown {
                base: base.id.clone(),
                version,
                lib: lib.clone(),
                tracks: self.sounds.similar(lib, base, MOST, 0),
            },
        };
        if shown.tracks.is_empty() {
            note(ui, "Não há outras músicas na biblioteca para comparar.");
        } else {
            let before = self.actions.len();
            self.play_buttons(ui, &shown.tracks);
            if missing > 0 {
                let text = format!(
                    "Conhecendo suas músicas: {} de {}. A lista melhora até terminar.",
                    lib.tracks.len().saturating_sub(missing),
                    lib.tracks.len()
                );
                note(ui, &text);
            }
            ui.add_space(8.0);
            // Another track starts at the top of its own list.
            ui.push_id(&shown.base, |ui| {
                self.track_list(ui, &shown.tracks, List::Mixed);
            });
            // The order is the point of this list, even when shuffle was left on.
            for action in &mut self.actions[before..] {
                if let Action::Play(tracks, start) = action {
                    *action = Action::PlayInOrder(std::mem::take(tracks), *start);
                }
            }
        }
        self.vibe.shown = Some(shown);
    }

    /// What the search found. A click chooses, instead of playing.
    fn vibe_choices(&mut self, ui: &mut Ui, lib: &Library) {
        let found = lib.search_tracks(&self.vibe.text);
        if found.is_empty() {
            let text = format!("Nada encontrado para “{}”.", self.vibe.text.trim());
            return note(ui, &text);
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical()
            .id_salt("vibe-choices")
            .auto_shrink([false, false])
            .show_rows(ui, 56.0, found.len(), |ui, rows| {
                for track in &found[rows] {
                    let size = vec2(ui.available_width(), 56.0);
                    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                    if response.hovered() || response.has_focus() {
                        ui.painter().rect_filled(rect, 6.0, theme().surface);
                    }
                    focus_ring(ui, &response, rect.shrink(2.0), 6.0);
                    let cover = Rect::from_min_size(rect.min + vec2(6.0, 6.0), Vec2::splat(44.0));
                    self.track_cover(ui, cover, 4.0, track);
                    let at = pos2(cover.right() + 12.0, rect.top() + 8.0);
                    let width = rect.right() - at.x - 12.0;
                    let p = ui.painter();
                    line(p, at, width, &track.title, body(14.5), theme().text);
                    let below = at + vec2(0.0, 21.0);
                    line(p, below, width, &track.artist, body(12.5), theme().muted);
                    if as_button(ui, response, &format!("Escolher {}", track.title)).clicked() {
                        self.actions.push(Action::Vibe(track.id.clone()));
                    }
                }
            });
    }
}
