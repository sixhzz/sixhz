//! The player of the paired PC on the phone: what plays there, with its controls and its queue, and
//! the music passing from one to the other. It looks unlike the phone's own player, in the accent
//! colour, so that it is always clear which of the two a button moves.

use crate::app::{App, Sheet, Tab};
use crate::bridge;
use crate::client::{self, Follower, News, Order};
use crate::icons::{self, Icon};
use crate::library::Track;
use crate::link;
use crate::pages::{
    ROW, Tap, Transport, cover_and_words, output_button, rows_from, seek_bar, spinner, transport,
};
use crate::queue::{Queue, SavedQueue};
use crate::source::TrackId;
use crate::touch::{self, TOUCH, icon_button, note, row};
use crate::widgets::*;
use eframe::egui::{self, Align2, Context, Rect, RichText, Sense, Ui, pos2, vec2};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

/// The state that lives in [`App`].
#[derive(Default)]
pub struct Remote {
    /// The music plays on the PC, and the phone only controls it.
    pub on: bool,
    follower: Option<Arc<Follower>>,
    /// As of this frame.
    news: News,
    moving: Option<Receiver<Moved>>,
    /// The whole queue of the phone when the PC took it over.
    sent: Option<SavedQueue>,
    seeking: Option<f64>,
    volume: Option<f32>,
    /// The queue was opened and has not shown the track that plays yet.
    looking: bool,
}

impl Remote {
    pub fn moving(&self) -> bool {
        self.moving.is_some()
    }

    fn order(&self, order: Order) {
        if let Some(follower) = &self.follower {
            follower.order(order);
        }
    }
}

/// How a pass of the music from one to the other ended.
enum Moved {
    ToPc {
        /// The whole queue of the phone, to be kept; none for music chosen for the PC.
        sent: Option<SavedQueue>,
        left: usize,
    },
    ToPhone(link::Queue),
    /// The PC did not take it: the phone goes on if it was playing.
    Refused {
        why: String,
        resume: bool,
    },
    /// The PC did not give it back.
    Silent(String),
}

impl App {
    /// Starts to keep up with the PC, when one is paired.
    pub fn follow_pc(&mut self, ctx: &Context) {
        self.remote = Remote::default();
        let Some(pc) = self.settings.pc.clone() else {
            return;
        };
        let ctx = ctx.clone();
        let follower = Arc::new(Follower::start(pc, move || ctx.request_repaint()));
        let weak = Arc::downgrade(&follower);
        bridge::on_shown(move |visible| {
            if let Some(follower) = weak.upgrade() {
                follower.show(visible);
            }
        });
        self.remote.follower = Some(follower);
    }

    pub fn pc_name(&self) -> String {
        let name = self.settings.pc.as_ref().map_or("", |pc| pc.name.as_str());
        match name {
            "" | "PC" => "PC".into(),
            name => format!("PC {name}"),
        }
    }

    /// Asks for news only while something on screen shows them, and takes in what came.
    pub fn tick_pc(&mut self, ctx: &Context) {
        let Some(follower) = self.remote.follower.clone() else {
            return;
        };
        let sheet = self.sheets.last();
        let queue = sheet == Some(&Sheet::PcQueue);
        // The bar is under every page, and the card on the first page of "No PC".
        let card = self.tab == Tab::Pc && self.pages.is_empty();
        let shown = if self.sheets.is_empty() {
            self.remote.on || card
        } else {
            queue || sheet == Some(&Sheet::Pc)
        };
        follower.want(shown, queue);
        self.remote.news = follower.news();
        if let Some(why) = follower.take_refused() {
            self.notify(why);
        }
        self.follow_move();
        // The phone was told to play, as from its lock screen: the PC is no longer the player.
        if self.remote.on && self.player.is_playing() {
            self.remote.on = false;
        }
        let playing = |news: &News| news.playing.as_ref().is_some_and(|p| p.playing);
        if shown && self.remote.news.trouble.is_none() && playing(&self.remote.news) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if self.remote.moving() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn pass(&mut self, work: impl FnOnce(client::Pc) -> Moved + Send + 'static) {
        let Some(pc) = self.settings.pc.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.remote.moving = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(work(pc));
        });
    }

    /// The PC was chosen as the output: it goes on with the queue of the phone.
    pub fn hand_over(&mut self) {
        if self.remote.on || self.remote.moving() {
            return;
        }
        let saved = self.player.save();
        let playing = self.player.is_playing();
        // Silent here before there is sound there.
        self.player.pause();
        self.player.stop_cast();
        let (queue, left) = client::outgoing(&saved, playing);
        if queue.tracks.is_empty() {
            // Nothing to pass on: the phone controls what the PC has.
            self.remote.on = true;
            if left > 0 {
                self.notify(
                    "As músicas da fila só existem no celular, e o PC não pode tocá-las. Escolha \
                     músicas em “No PC”.",
                );
            }
            return;
        }
        self.pass(move |pc| match pc.hand_over(&queue) {
            Ok(()) => Moved::ToPc {
                sent: Some(saved),
                left,
            },
            Err(e) => Moved::Refused {
                why: e.to_string(),
                resume: playing,
            },
        });
    }

    /// An output of the phone was chosen while the PC played: the music comes back.
    pub fn bring_back(&mut self) {
        if !self.remote.on || self.remote.moving() {
            return;
        }
        self.pass(|pc| {
            let back = pc.queue().and_then(|queue| {
                if queue.playing {
                    pc.order(&Order::Pause)?;
                }
                Ok(queue)
            });
            match back {
                Ok(queue) => Moved::ToPhone(queue),
                Err(e) => Moved::Silent(e.to_string()),
            }
        });
    }

    /// Music chosen on the phone for the PC. Without `shuffle` the PC keeps its own.
    pub fn play_on_pc(&mut self, tracks: Vec<Arc<Track>>, start: usize, shuffle: Option<bool>) {
        if self.remote.moving() {
            return;
        }
        let playing = self.remote.news.playing.as_ref();
        let mut queue = Queue::new((start + tracks.len()) as u64);
        queue.shuffle = shuffle.unwrap_or_else(|| playing.is_some_and(|p| p.shuffle));
        queue.repeat = playing.map_or_else(Default::default, |p| p.repeat());
        let first = queue.replace(tracks, start);
        let (queue, left) = client::outgoing(&queue.save(first, 0.0), true);
        if queue.tracks.is_empty() {
            return self.notify(
                "Estas músicas só existem no celular, e o PC não pode tocá-las. Para ouvi-las, \
                 escolha uma saída do celular.",
            );
        }
        self.pass(move |pc| match pc.hand_over(&queue) {
            Ok(()) => Moved::ToPc { sent: None, left },
            Err(e) => Moved::Refused {
                why: e.to_string(),
                resume: false,
            },
        });
    }

    pub fn add_on_pc(&mut self, tracks: &[Arc<Track>], next: bool) {
        let tokens: Vec<String> = (tracks.iter())
            .filter_map(|t| client::token(&t.id).map(str::to_string))
            .collect();
        let left = tracks.len() - tokens.len();
        if next {
            // Each one goes right after the one that plays: the last one first.
            for token in tokens.into_iter().rev() {
                self.remote.order(Order::After(token));
            }
        } else {
            for token in tokens {
                self.remote.order(Order::Add(token));
            }
        }
        self.tell_left(left);
    }

    fn tell_left(&mut self, left: usize) {
        if left > 0 {
            let some = count(
                left,
                "música que só existe no celular ficou",
                "músicas que só existem no celular ficaram",
            );
            self.notify(format!("{some} de fora."));
        }
    }

    fn follow_move(&mut self) {
        let Some(rx) = &self.remote.moving else {
            return;
        };
        let moved = match rx.try_recv() {
            Ok(moved) => Some(moved),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
        };
        self.remote.moving = None;
        match moved {
            None => {}
            Some(Moved::ToPc { sent, left }) => {
                self.remote.on = true;
                self.remote.sent = sent;
                self.tell_left(left);
            }
            Some(Moved::Refused { why, resume }) => {
                if resume && !self.player.is_playing() {
                    self.player.toggle();
                }
                self.notify(if why == client::OLD_PC {
                    "Para passar a música para o PC, atualize o sixhz do PC.".to_string()
                } else {
                    format!("A música não passou para o PC: {why}.")
                });
            }
            Some(Moved::ToPhone(queue)) => self.take_back(&queue),
            Some(Moved::Silent(why)) => {
                self.remote.on = false;
                self.notify(format!(
                    "A fila do PC não veio: {why}. A do celular continua onde estava."
                ));
            }
        }
    }

    fn take_back(&mut self, queue: &link::Queue) {
        self.remote.on = false;
        let saved = client::incoming(queue, self.remote.sent.take().as_ref());
        let (lib, pc) = (self.lib.clone(), self.pc_lib.clone());
        let strangers: HashMap<TrackId, Arc<Track>> =
            client::strangers(queue, |id| pc.track(id).is_some());
        let find = |id: &TrackId| {
            let known = lib.track(id).or_else(|| pc.track(id));
            known.or_else(|| strangers.get(id)).cloned()
        };
        let taken = self.player.take_over(&saved, find, queue.playing);
        let left = queue.tracks.iter().filter(|t| t.id.is_empty()).count();
        if !taken && !queue.tracks.is_empty() {
            self.notify("O que tocava no PC não está na biblioteca dele, e ficou lá.");
        } else if left > 0 {
            let some = count(left, "música ficou", "músicas ficaram");
            self.notify(format!("{some} no PC, fora da biblioteca dele."));
        }
    }
}

/// What is said when there is nothing to show yet, or the PC does not answer.
fn silence(news: &News) -> &'static str {
    match (&news.trouble, &news.playing) {
        (Some(_), _) => "Sem conexão com o PC. Tentando de novo…",
        (None, None) => "Conectando ao PC…",
        (None, Some(_)) => "Nada tocando",
    }
}

fn toggle_icon(playing: bool) -> Icon {
    if playing { Icon::Pause } else { Icon::Play }
}

/// The bar of what plays, while that is on the PC: tap it for the player.
pub fn bar(app: &mut App, ui: &mut Ui) {
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click());
    let ink = theme().on_accent;
    let news = app.remote.news.clone();
    let playing = news.playing.clone().unwrap_or_default();
    let middle = rect.center().y;
    let at = pos2(rect.left() + 30.0, middle);
    icons::paint(ui.painter(), at, 24.0, Icon::Pc, ink);
    let left = rect.left() + 58.0;
    let width = rect.width() - 58.0 - 64.0;
    let title = match &playing.track {
        Some(t) if news.trouble.is_none() => t.title.as_str(),
        _ => silence(&news),
    };
    let under = format!("Tocando no {}", app.pc_name());
    let p = ui.painter();
    line(p, pos2(left, middle - 21.0), width, title, bold(16.0), ink);
    line(p, pos2(left, middle + 2.0), width, &under, body(13.5), ink);
    let center = pos2(rect.right() - 34.0, middle);
    let button = Rect::from_center_size(center, vec2(TOUCH, TOUCH));
    let tapped = ui.interact(button, egui::Id::unique("pc-toggle"), Sense::click());
    icons::paint(
        ui.painter(),
        center,
        22.0,
        toggle_icon(playing.playing),
        ink,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &under));
    if tapped.clicked() {
        app.remote.order(Order::Toggle);
    } else if response.clicked() {
        app.open(Sheet::Pc);
    }
}

/// On "No PC": what plays there, to control it also while the music plays on the phone.
pub fn card(app: &mut App, ui: &mut Ui) {
    if app.remote.on {
        // The bar below says it all.
        return;
    }
    let news = app.remote.news.clone();
    let playing = news.playing.clone().unwrap_or_default();
    let (rect, response) = row(ui, 60.0);
    ui.painter().rect_filled(rect, 12.0, theme().surface);
    let middle = rect.center().y;
    let at = pos2(rect.left() + 26.0, middle);
    icons::paint(ui.painter(), at, 22.0, Icon::Pc, theme().accent);
    let mut text = rect;
    text.min.x += 50.0;
    text.max.x -= if playing.track.is_some() { 54.0 } else { 8.0 };
    match &playing.track {
        Some(t) if news.trouble.is_none() => {
            let what = if playing.playing {
                "Tocando no PC"
            } else {
                "Pausado no PC"
            };
            let under = format!("{what} · {}", t.artist);
            touch::two_lines(ui, text, &t.title, &under, theme().text);
        }
        _ => touch::two_lines(ui, text, "Controlar o PC", silence(&news), theme().text),
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Controlar o PC"));
    if playing.track.is_some() {
        let center = pos2(rect.right() - 28.0, middle);
        let button = Rect::from_center_size(center, vec2(TOUCH, TOUCH));
        let tapped = ui.interact(button, egui::Id::unique("pc-card-toggle"), Sense::click());
        icons::paint(
            ui.painter(),
            center,
            20.0,
            toggle_icon(playing.playing),
            theme().text,
        );
        if tapped.clicked() {
            return app.remote.order(Order::Toggle);
        }
    }
    if response.clicked() {
        app.open(Sheet::Pc);
    }
}

/// The band in the accent colour behind the top of the sheets of the PC, with its name beside the
/// button that closes.
pub fn dress(app: &App, ui: &Ui, screen: Rect, [left, top, right, _]: [f32; 4]) {
    let band = Rect::from_min_size(screen.min, vec2(screen.width(), top + 60.0));
    let p = ui.painter();
    p.rect_filled(screen, 0.0, theme().bg);
    p.rect_filled(band, 0.0, theme().accent);
    let from = screen.left() + left + 16.0 + TOUCH + 8.0;
    let at = pos2(from, screen.top() + top + 8.0 + TOUCH / 2.0 - 12.0);
    let width = screen.right() - right - 16.0 - from;
    let text = format!("Tocando no {}", app.pc_name());
    line(p, at, width, &text, bold(17.0), theme().on_accent);
}

pub fn player(app: &mut App, ui: &mut Ui) {
    ui.add_space(6.0);
    ui.spacing_mut().item_spacing.y = 4.0;
    let news = app.remote.news.clone();
    if let Some(why) = &news.trouble {
        let text = format!("{} ({why})", silence(&news));
        let text = RichText::new(text).color(theme().accent).size(14.5);
        ui.add(egui::Label::new(text).wrap());
    }
    let Some(playing) = news.playing.clone() else {
        if news.trouble.is_none() {
            spinner(ui, silence(&news));
        }
        return pass_button(app, ui);
    };
    let Some(now) = playing.track.clone() else {
        ui.add_space(16.0);
        note(
            ui,
            "Nada está tocando no PC. Escolha músicas em “No PC”, com o PC como saída, ou toque \
             algo no sixhz de lá.",
        );
        return pass_button(app, ui);
    };
    let words = [now.title.as_str(), now.artist.as_str(), now.album.as_str()];
    cover_and_words(app, ui, &now.cover_id(), words, 425.0);
    let at = news.position();
    if let Some(to) = seek_bar(ui, &mut app.remote.seeking, at, now.duration) {
        app.remote.order(Order::Seek(to));
    }
    let buttons = Transport {
        playing: playing.playing,
        shuffle: playing.shuffle,
        repeat: playing.repeat(),
    };
    if let Some(tap) = transport(ui, buttons) {
        app.remote.order(match tap {
            Tap::Toggle => Order::Toggle,
            Tap::Next => Order::Next,
            Tap::Previous => Order::Previous,
            Tap::Shuffle(on) => Order::Shuffle(on),
            Tap::Repeat(repeat) => Order::Repeat(repeat),
        });
    }
    volume(app, ui, playing.volume);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if app.remote.on {
            output_button(app, ui, TOUCH * 2.0);
        } else {
            // The output of the phone is not the one of this music.
            ui.add_space(ui.available_width() - TOUCH * 2.0);
        }
        let (heart, ink) = if now.favorite {
            (Icon::HeartFull, theme().accent)
        } else {
            (Icon::Heart, theme().text)
        };
        if icon_button(ui, heart, 22.0, ink, "Favorita no PC").clicked() {
            app.remote.order(Order::Favorite);
        }
        if icon_button(ui, Icon::Queue, 22.0, theme().text, "Fila do PC").clicked() {
            app.remote.looking = true;
            app.open(Sheet::PcQueue);
        }
    });
    pass_button(app, ui);
}

/// The music passes from one to the other with one tap.
fn pass_button(app: &mut App, ui: &mut Ui) {
    ui.add_space(8.0);
    if app.remote.moving() {
        return spinner(ui, "Passando a música…");
    }
    let width = ui.available_width();
    if app.remote.on {
        if touch::wide(ui, Icon::Phone, "Trazer para o celular", false, width).clicked() {
            app.bring_back();
        }
    } else if touch::wide(ui, Icon::Pc, "Tocar no PC a fila daqui", false, width).clicked() {
        app.hand_over();
    }
}

/// The volume of the PC, which follows the finger.
fn volume(app: &mut App, ui: &mut Ui, heard: f32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (spot, _) = ui.allocate_exact_size(vec2(32.0, TOUCH), Sense::hover());
        let ink = theme().muted;
        icons::paint(ui.painter(), spot.center(), 20.0, Icon::Volume, ink);
        let size = vec2(ui.available_width() - 48.0, TOUCH);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 20.0, 4.0));
        if let Some(p) = response.interact_pointer_pos() {
            let part = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
            let new = (part * 100.0).round() / 100.0;
            if app.remote.volume != Some(new) {
                app.remote.volume = Some(new);
                app.remote.order(Order::Volume(new));
            }
        } else {
            app.remote.volume = None;
        }
        let shown = app.remote.volume.unwrap_or(heard).clamp(0.0, 1.0);
        let x = track.left() + track.width() * shown;
        let p = ui.painter();
        p.rect_filled(track, 2.0, theme().line);
        let filled = Rect::from_min_max(track.min, pos2(x, track.bottom()));
        p.rect_filled(filled, 2.0, theme().accent);
        p.circle_filled(pos2(x, track.center().y), 9.0, theme().text);
        let percent = format!("{:.0}%", shown * 100.0);
        let at = pos2(rect.right() + 46.0, rect.center().y);
        p.text(at, Align2::RIGHT_CENTER, percent, body(14.0), ink);
        response.widget_info(|| {
            egui::WidgetInfo::slider(true, f64::from(shown * 100.0), "Volume do PC")
        });
    });
}

pub fn queue(app: &mut App, ui: &mut Ui) {
    ui.add_space(6.0);
    let news = app.remote.news.clone();
    let playing = news.playing.clone().unwrap_or_default();
    touch::title(ui, "Fila do PC");
    if news.playing.is_some() && playing.queue.is_none() {
        ui.add_space(8.0);
        return note(ui, "Para ver a fila do PC aqui, atualize o sixhz do PC.");
    }
    if let Some(why) = &news.trouble {
        note(ui, &format!("{} ({why})", silence(&news)));
    }
    let queue = &news.queue;
    if queue.tracks.is_empty() {
        if news.playing.is_none() && news.trouble.is_none() {
            spinner(ui, silence(&news));
        } else if news.trouble.is_none() {
            note(ui, "A fila do PC está vazia.");
        }
        return;
    }
    note(ui, &count(queue.tracks.len(), "música", "músicas"));
    let now = playing.track.as_ref().map(|t| t.uid);
    let at = (queue.tracks.iter()).position(|t| Some(t.uid) == now);
    let first = at.filter(|_| std::mem::take(&mut app.remote.looking));
    let mut jump = None;
    rows_from(ui, "pc-queue", first).show_rows(ui, ROW, queue.tracks.len(), |ui, rows| {
        for i in rows {
            let t = &queue.tracks[i];
            let (rect, response) = row(ui, ROW);
            let ink = if Some(i) == at {
                theme().accent
            } else {
                theme().text
            };
            let text = rect.shrink2(vec2(6.0, 0.0));
            touch::two_lines(ui, text, &t.title, &t.artist, ink);
            if response.clicked() {
                jump = Some(t.uid);
            }
        }
    });
    if let Some(uid) = jump {
        app.remote.order(Order::Entry(uid));
    }
}
