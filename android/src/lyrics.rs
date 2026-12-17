//! The words of what plays, following the music. They come from the `.lrc` beside the file, from
//! its tags, from the PC for its tracks and, if the listener turns it on, from lrclib.net.

use crate::app::App;
use crate::icons::Icon;
use crate::library::Track;
use crate::source::TrackId;
use crate::touch::{choice, note, pill};
use crate::web;
use crate::widgets::*;
use crate::words::{self, Found, Line, Lyrics, Query, Source, Unreachable, Words};
use eframe::egui::{self, Align, Label, RichText, Sense, Ui};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// How long the lines stay where the finger left them before they follow the music again.
const HOLD: Duration = Duration::from_secs(4);

#[derive(Default)]
pub struct LyricsPage {
    cache: words::Shared,
    /// The track looked for, and whether lrclib.net could be asked then.
    key: Option<(TrackId, bool)>,
    found: Option<Found>,
    job: Option<Receiver<Found>>,
    /// The line that the page was last moved to.
    line: Option<usize>,
    touched: Option<Instant>,
}

fn ask_lrclib(query: &Query) -> Result<Option<Words>, Unreachable> {
    let seconds = query.seconds.to_string();
    let values = [
        ("artist_name", &*query.artist),
        ("track_name", &*query.title),
        ("album_name", &*query.album),
        ("duration", &*seconds),
    ];
    let (status, body) = web::get(&web::query(words::LRCLIB, &values)).ok_or(Unreachable)?;
    words::read_answer(status, &String::from_utf8_lossy(&body))
}

impl App {
    fn look_for_words(&mut self, ui: &Ui, track: &Arc<Track>) {
        let online = self.settings.online_lyrics;
        let key = (track.id.clone(), online);
        if self.words.key.as_ref() != Some(&key) {
            self.words.key = Some(key);
            self.words.found = None;
            self.words.line = None;
            let (tx, rx) = mpsc::channel();
            self.words.job = Some(rx);
            let (track, ctx) = (track.clone(), ui.ctx().clone());
            let (dir, cache) = (self.data_dir(), self.words.cache.clone());
            let pc = self.settings.pc.clone();
            std::thread::spawn(move || {
                let here = || match track.id.path() {
                    Some(path) => words::local(path),
                    None => {
                        let words = pc?.words(crate::client::token(&track.id)?)?;
                        let source = Source::Pc;
                        Some(Lyrics { words, source })
                    }
                };
                let find = || words::find(&track, here, online, &dir, &cache, ask_lrclib);
                // A file that makes the tag reader panic just has no lyrics.
                let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(find));
                let _ = tx.send(found.unwrap_or_default());
                ctx.request_repaint();
            });
        }
        if let Some(rx) = &self.words.job {
            match rx.try_recv() {
                Ok(found) => {
                    self.words.found = Some(found);
                    self.words.job = None;
                }
                Err(TryRecvError::Disconnected) => self.words.job = None,
                Err(TryRecvError::Empty) => {}
            }
        }
    }
}

pub fn page(app: &mut App, ui: &mut Ui) {
    let Some(entry) = app.player.current() else {
        app.close();
        return;
    };
    let track = entry.track.clone();
    app.look_for_words(ui, &track);
    ui.add(Label::new(RichText::new(&track.title).font(serif(24.0))).truncate());
    ui.add(Label::new(RichText::new(&track.artist).color(theme().muted)).truncate());
    ui.add_space(8.0);
    let Some(found) = app.words.found.clone() else {
        crate::pages::spinner(ui, "Procurando a letra…");
        return;
    };
    let Some(lyrics) = found.lyrics else {
        return none(app, ui, found.failed);
    };
    match &lyrics.words {
        Words::Instrumental => note(ui, "Esta música é instrumental."),
        Words::Plain(text) => {
            egui::ScrollArea::vertical()
                .id_salt(("words", &track.id))
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.add(Label::new(RichText::new(text).size(18.0)).wrap());
                    from(ui, lyrics.source);
                });
        }
        Words::Synced(lines) => synced(app, ui, &track, lines, lyrics.source),
    }
}

fn from(ui: &mut Ui, source: Source) {
    ui.add_space(18.0);
    note(
        ui,
        match source {
            Source::File => "Do arquivo .lrc ao lado da música",
            Source::Tags => "Das informações do arquivo",
            Source::Pc => "Do PC",
            Source::Online => "De lrclib.net",
        },
    );
    ui.add_space(24.0);
}

fn synced(app: &mut App, ui: &mut Ui, track: &Track, lines: &[Line], source: Source) {
    let now = words::current_line(lines, app.player.position());
    let held = app.words.touched.is_some_and(|t| t.elapsed() < HOLD);
    let moves = app.words.line != now && !held;
    let mut to = None;
    let area = egui::ScrollArea::vertical()
        .id_salt(("words", &track.id))
        .auto_shrink(false)
        .show(ui, |ui| {
            let height = ui.clip_rect().height();
            ui.add_space(height * 0.1);
            for (i, line) in lines.iter().enumerate() {
                let (font, ink) = match now {
                    Some(n) if n == i => (bold(23.0), theme().text),
                    Some(n) if i < n => (bold(20.0), theme().muted.gamma_multiply(0.7)),
                    _ => (bold(20.0), theme().muted),
                };
                let text = match line.text.is_empty() {
                    true => "· · ·",
                    false => &line.text,
                };
                let text = RichText::new(text).font(font).color(ink);
                let response = ui.add(Label::new(text).wrap().sense(Sense::click()));
                ui.add_space(12.0);
                if response.clicked() {
                    to = Some(line.at);
                }
                if moves && now == Some(i) {
                    response.scroll_to_me(Some(Align::Center));
                }
            }
            from(ui, source);
            ui.add_space(height * 0.4);
        });
    let finger = ui.input(|i| i.pointer.interact_pos().filter(|_| i.pointer.any_down()));
    let dragged = ui.input(|i| i.pointer.is_decidedly_dragging());
    if dragged && finger.is_some_and(|p| area.inner_rect.contains(p)) {
        app.words.touched = Some(Instant::now());
    }
    if moves {
        app.words.line = now;
    }
    if let Some(at) = to {
        app.player.seek(at);
        app.words.touched = None;
    }
    if app.player.is_playing() {
        // The next line may begin before the next look at the player.
        ui.ctx().request_repaint_after(Duration::from_millis(80));
    }
}

fn none(app: &mut App, ui: &mut Ui, failed: bool) {
    if failed {
        note(
            ui,
            "O lrclib.net não respondeu. Veja se o celular está na internet.",
        );
        ui.add_space(8.0);
        if pill(ui, "Tentar de novo", false).clicked() {
            app.words.key = None;
        }
        return;
    }
    note(
        ui,
        match app.settings.online_lyrics {
            true => "Esta música não tem letra no arquivo nem no lrclib.net.",
            false => "Esta música não tem letra no arquivo nem em um .lrc ao lado dele.",
        },
    );
    ui.add_space(8.0);
    setting(app, ui);
}

/// Whether the internet may be asked, also in the settings.
pub fn setting(app: &mut App, ui: &mut Ui) {
    let on = app.settings.online_lyrics;
    let name = "Buscar letras na internet";
    let about = "Envia título, artista e álbum para lrclib.net";
    if choice(ui, Icon::Lyrics, name, about, on).clicked() {
        app.settings.online_lyrics = !on;
        app.changed();
    }
}
