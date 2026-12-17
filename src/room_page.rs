//! The room correction, on the page of the equalizer.

use crate::app::App;
use crate::room::{Choice, Impulse, LARGEST};
use crate::widgets::*;
use eframe::egui::{Context, Label, RichText, Ui};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

type Taken = Result<(Choice, Arc<Impulse>), String>;

/// The file being chosen, and what went wrong with the last one.
#[derive(Default)]
pub struct Import {
    /// None when the dialog was closed without a choice.
    chosen: Option<Receiver<Option<Taken>>>,
    error: Option<String>,
}

fn take(dir: &Path, file: &Path) -> Taken {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let unreadable = |e: std::io::Error| format!("Não foi possível ler “{name}”: {e}");
    if std::fs::metadata(file).map_err(unreadable)?.len() > LARGEST {
        return Err(format!("“{name}” é grande demais para um impulso."));
    }
    let bytes = std::fs::read(file).map_err(unreadable)?;
    Choice::take(dir, &name, bytes)
}

impl App {
    fn choose_room(&mut self) {
        if self.room_file.chosen.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.room_file = Import {
            chosen: Some(rx),
            error: None,
        };
        let dir = self.data_dir();
        // The dialog blocks, so it gets its own thread and playback goes on.
        std::thread::spawn(move || {
            let file = rfd::FileDialog::new()
                .set_title("Escolha o arquivo de impulso")
                .add_filter("Impulso", &["wav", "flac", "aif", "aiff"])
                .pick_file();
            let _ = tx.send(file.map(|f| take(&dir, &f)));
        });
    }

    pub fn poll_room(&mut self, ctx: &Context) {
        let Some(rx) = &self.room_file.chosen else {
            return;
        };
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                return ctx.request_repaint_after(Duration::from_millis(150));
            }
            Ok(Some(Ok((choice, impulse)))) => self.use_room(choice, impulse),
            Ok(Some(Err(error))) => self.room_file.error = Some(error),
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {}
        }
        self.room_file.chosen = None;
    }

    pub fn use_room(&mut self, choice: Choice, impulse: Arc<Impulse>) {
        self.settings.room = choice;
        self.room = Some(impulse);
        self.apply_room();
        self.changed();
    }

    pub fn room_part(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Correção de sala").font(bold(16.0)));
        let saved = self.settings.room.clone();
        let mut on = saved.on;
        if !saved.name.is_empty() {
            let text = format!("Corrigir com “{}”", saved.name);
            if ui.checkbox(&mut on, text).clicked() {
                self.settings.room.on = on;
                self.apply_room();
                self.changed();
            }
            if let Some(room) = &self.room {
                ui.label(RichText::new(room.describe()).color(theme().muted));
            }
        }
        if let Some(error) = &self.room_file.error {
            ui.add(Label::new(error).wrap());
        }
        ui.horizontal(|ui| {
            if secondary_button(ui, icon::FOLDER, "Escolher o arquivo de impulso").clicked() {
                self.choose_room();
            }
            if !saved.name.is_empty() && ui.button("Remover").clicked() {
                let dir = self.data_dir();
                self.settings.room.remove(&dir);
                self.room = None;
                self.apply_room();
                self.changed();
            }
        });
        let text = "Um filtro de convolução (arquivo WAV de impulso, como os do REW ou do rePhase) \
                    corrige o som da sala, das caixas ou do fone. Se o filtro aumentar alguma \
                    frequência, o volume geral baixa o necessário para o som não distorcer.";
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
    }
}
