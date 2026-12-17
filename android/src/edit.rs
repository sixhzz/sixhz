//! The editor of tags on the phone: one track, or a whole album at once. Each file is changed on a
//! copy, checked, and only then written over the original, which Android asks the listener about.
//! What is being written is noted down, so that it can be finished if the phone turns off midway.

use crate::app::{App, Sheet};
use crate::bridge;
use crate::library::{Track, fold};
use crate::queue::SavedQueue;
use crate::source::TrackId;
use crate::store;
use crate::tags::{self, Change, Cover};
use crate::touch::{self, card, note, pill};
use crate::widgets::*;
use eframe::egui::{self, Context, RichText, Sense, TextureHandle, Ui, vec2};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

/// In the folder of the app.
const FOLDER: &str = "edit";
const NOTE: &str = "edit.json";

/// The file that is written now, and the copy with what goes in it.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Pending {
    target: PathBuf,
    copy: PathBuf,
}

#[derive(Default, Clone, PartialEq)]
struct Fields {
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    number: String,
    year: String,
}

/// What Android was asked about.
enum Work {
    /// These files, with this change.
    Change(Vec<Arc<Track>>, Change),
    /// The one that was left halfway.
    Finish(Pending),
}

struct Done {
    files: usize,
    failed: Option<String>,
}

#[derive(Default)]
pub struct Edit {
    tracks: Vec<Arc<Track>>,
    album: bool,
    before: Fields,
    now: Fields,
    picture: Option<(Vec<u8>, TextureHandle)>,
    asked: Option<Work>,
    job: Option<Receiver<Done>>,
    /// Looked for when the app opens.
    left: Option<Pending>,
    /// What played when the writing began, and whether it was playing.
    paused: Option<(SavedQueue, bool)>,
}

impl Edit {
    pub fn open(dir: &Path) -> Edit {
        Edit {
            left: left(dir),
            ..Default::default()
        }
    }

    fn busy(&self) -> bool {
        self.asked.is_some() || self.job.is_some()
    }
}

/// A change that was cut short. What ended well, or never began, is cleaned up.
fn left(dir: &Path) -> Option<Pending> {
    let (left, _): (Pending, bool) = crate::files::load_at(dir, NOTE);
    let there = left.copy.is_file() && left.target.is_file();
    if there && !tags::same(&left.target, &left.copy).unwrap_or(false) {
        return Some(left);
    }
    forget(dir, &left);
    None
}

fn forget(dir: &Path, pending: &Pending) {
    let _ = std::fs::remove_file(dir.join(NOTE));
    if pending.copy.starts_with(dir) {
        let _ = std::fs::remove_file(&pending.copy);
    }
}

/// Puts the copy in the place of the file, and looks whether all of it arrived.
fn put(dir: &Path, pending: &Pending) -> anyhow::Result<()> {
    store::save(dir, NOTE, pending)?;
    let there = || tags::same(&pending.target, &pending.copy).unwrap_or(false);
    // Once more when the first time was cut short.
    let done = (0..2).any(|_| bridge::put_file(&pending.target, &pending.copy) && there());
    anyhow::ensure!(done, "o Android não deixou gravar o arquivo");
    forget(dir, pending);
    Ok(())
}

fn change_all(dir: &Path, tracks: &[Arc<Track>], change: &Change) -> Done {
    let mut files = 0;
    for track in tracks {
        let Some(target) = track.id.path().map(Path::to_path_buf) else {
            continue;
        };
        let folder = dir.join(FOLDER);
        let ending = target.extension().unwrap_or_default();
        let pending = Pending {
            copy: folder.join("copy").with_extension(ending),
            target,
        };
        let work = || {
            std::fs::create_dir_all(&folder)?;
            tags::make(&pending.target, change, &pending.copy)?;
            put(dir, &pending)
        };
        // The tag reader may panic on a broken file, which is then left as it is.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("o arquivo não pôde ser lido")));
        if let Err(e) = result {
            crate::log::write(&format!("could not change the tags: {e:#}"));
            return Done {
                files,
                failed: Some(format!("“{}”: {e}", track.title)),
            };
        }
        files += 1;
    }
    Done {
        files,
        failed: None,
    }
}

/// The one thing all of them have, or nothing.
fn common<'a>(mut all: impl Iterator<Item = &'a str>) -> String {
    let first = all.next().unwrap_or_default();
    match all.all(|s| s == first) {
        true => first.to_string(),
        false => String::new(),
    }
}

/// Whether these can be edited here: a file of the phone, or those of one album.
pub fn fits(tracks: &[Arc<Track>]) -> bool {
    let Some(first) = tracks.first() else {
        return false;
    };
    let album = |t: &Track| (fold(&t.album), fold(&t.album_artist));
    let of = album(first);
    let one_album = || !first.album.is_empty() && tracks.iter().all(|t| album(t) == of);
    // The PC corrects its own files, and their copies follow when they are copied again.
    let own = |t: &Arc<Track>| t.id.path().is_some() && !crate::downloads::is_copy(t);
    tracks.iter().all(own) && (tracks.len() == 1 || one_album())
}

/// What the menu of a track or of an album says.
pub fn label(tracks: &[Arc<Track>]) -> &'static str {
    match tracks.len() {
        1 => "Corrigir título, artista e capa",
        _ => "Corrigir o álbum",
    }
}

impl App {
    pub fn edit_tags(&mut self, tracks: Vec<Arc<Track>>) {
        if self.edit.busy() || !fits(&tracks) {
            return;
        }
        let of = |get: fn(&Track) -> &str| common(tracks.iter().map(|t| get(t)));
        let years: Vec<String> = (tracks.iter())
            .map(|t| t.year.map(|y| y.to_string()).unwrap_or_default())
            .collect();
        let fields = Fields {
            title: of(|t| &t.title),
            artist: of(|t| &t.artist),
            album: of(|t| &t.album),
            album_artist: of(|t| &t.album_artist),
            number: match tracks[0].number {
                0 => String::new(),
                n => n.to_string(),
            },
            year: common(years.iter().map(String::as_str)),
        };
        self.edit = Edit {
            album: tracks.len() > 1,
            tracks,
            before: fields.clone(),
            now: fields,
            left: self.edit.left.take(),
            ..Default::default()
        };
        self.open(Sheet::Edit);
    }

    /// Everything that happens on each frame for the editor.
    pub fn tick_edit(&mut self, ctx: &Context) {
        if let Some(bytes) = bridge::take_picture() {
            self.take_picture(ctx, bytes);
        }
        if self.edit.asked.is_some()
            && let Some(yes) = bridge::take_grant(bridge::Files::Write)
            && let Some(work) = self.edit.asked.take()
        {
            if yes {
                self.write(ctx, work);
            } else {
                self.notify("Nada foi mudado: o Android precisa da sua permissão para gravar.");
            }
        }
        let Some(job) = &self.edit.job else {
            return;
        };
        match job.try_recv() {
            Ok(done) => self.written(done),
            Err(TryRecvError::Disconnected) => self.edit.job = None,
            Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(200)),
        }
    }

    fn take_picture(&mut self, ctx: &Context, bytes: Vec<u8>) {
        let read = image::load_from_memory(&bytes).ok();
        let Some(image) = read.map(|i| i.thumbnail(600, 600).to_rgba8()) else {
            return self.notify("Essa imagem não pôde ser lida");
        };
        let size = [image.width() as usize, image.height() as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, &image);
        let texture = ctx.load_texture("new-cover", image, egui::TextureOptions::LINEAR);
        self.edit.picture = Some((bytes, texture));
    }

    fn ask_to_write(&mut self, work: Work) {
        let files: Vec<PathBuf> = match &work {
            Work::Change(tracks, _) => (tracks.iter())
                .filter_map(|t| t.id.path().map(Path::to_path_buf))
                .collect(),
            Work::Finish(pending) => vec![pending.target.clone()],
        };
        self.edit.asked = Some(work);
        bridge::ask_files(bridge::Files::Write, &files);
    }

    fn write(&mut self, ctx: &Context, work: Work) {
        let touched = |id: &TrackId| match &work {
            Work::Change(tracks, _) => tracks.iter().any(|t| t.id == *id),
            Work::Finish(pending) => id.path() == Some(&pending.target),
        };
        // A file is not written over while it is read.
        if self.player.entries().iter().any(|e| touched(&e.track.id)) {
            let playing = self.player.is_playing();
            self.edit.paused = Some((self.player.save(), playing));
            self.player.pause();
        }
        let (tx, rx) = mpsc::channel();
        self.edit.job = Some(rx);
        let (dir, ctx) = (self.data_dir(), ctx.clone());
        std::thread::spawn(move || {
            let done = match work {
                Work::Change(tracks, change) => change_all(&dir, &tracks, &change),
                Work::Finish(pending) => Done {
                    files: 1,
                    failed: put(&dir, &pending).err().map(|e| e.to_string()),
                },
            };
            let _ = tx.send(done);
            ctx.request_repaint();
        });
    }

    fn written(&mut self, done: Done) {
        self.edit.job = None;
        if let Some((saved, playing)) = self.edit.paused.take() {
            let known: Vec<_> = self.player.entries().into_iter().map(|e| e.track).collect();
            let find = |id: &TrackId| known.iter().find(|t| t.id == *id).cloned();
            self.player.take_over(&saved, find, playing);
        }
        self.edit.left = left(&self.data_dir());
        match done.failed {
            Some(why) => self.notify(format!("Não deu certo com {why}")),
            None => {
                if self.sheets.last() == Some(&Sheet::Edit) {
                    self.close();
                }
                let files = count(done.files, "arquivo corrigido", "arquivos corrigidos");
                self.notify(files);
            }
        }
        self.start_scan();
    }
}

/// On the first page, while a change waits to be finished.
pub fn left_card(app: &mut App, ui: &mut Ui) {
    let Some(left) = &app.edit.left else {
        return;
    };
    if app.edit.busy() || app.settings.basic {
        return;
    }
    let name = left.target.file_name().unwrap_or_default();
    let text = format!(
        "A correção de “{}” parou no meio e o arquivo pode não tocar até ela terminar. A cópia \
         completa está guardada.",
        name.to_string_lossy()
    );
    let left = left.clone();
    if card(ui, "Terminar de salvar", &text, "Terminar") {
        app.ask_to_write(Work::Finish(left));
    }
    ui.add_space(12.0);
}

/// A name over a box to type in. Whether it has the keyboard, and whether that just changed.
fn field(ui: &mut Ui, name: &str, hint: &str, text: &mut String, width: f32) -> (bool, bool) {
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.label(RichText::new(name).color(theme().muted).size(13.5));
        let edit = egui::TextEdit::singleline(text)
            .hint_text(hint)
            .char_limit(300)
            .font(body(17.0))
            .background_color(theme().surface)
            .margin(vec2(12.0, 12.0))
            .desired_width(width);
        let response = ui.add(edit);
        let moved = response.gained_focus() || response.lost_focus();
        (response.has_focus(), moved)
    })
    .inner
}

pub fn page(app: &mut App, ui: &mut Ui) {
    let Some(first) = app.edit.tracks.first().cloned() else {
        app.close();
        return;
    };
    let album = app.edit.album;
    touch::title(
        ui,
        match album {
            true => "Corrigir o álbum",
            false => "Corrigir a música",
        },
    );
    if album {
        let n = count(app.edit.tracks.len(), "arquivo", "arquivos");
        note(
            ui,
            &format!("Vale para {n}. O que ficar em branco não muda."),
        );
    }
    ui.add_space(8.0);
    let width = ui.available_width();
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(96.0, 96.0), Sense::hover());
        match &app.edit.picture {
            Some((_, texture)) => {
                egui::Image::new(texture)
                    .corner_radius(8.0)
                    .paint_at(ui, rect);
            }
            None => app.cover(ui, rect, 8.0, &first.id, &first.album),
        }
        ui.add_space(8.0);
        if pill(ui, "Trocar a capa", false).clicked() {
            bridge::choose_picture();
        }
    });
    ui.add_space(8.0);
    let mixed = if album { "Vários" } else { "" };
    let now = &mut app.edit.now;
    let mut states = Vec::new();
    if !album {
        states.push(field(ui, "Título", "", &mut now.title, width));
    }
    states.push(field(ui, "Artista", mixed, &mut now.artist, width));
    states.push(field(ui, "Álbum", mixed, &mut now.album, width));
    let name = "Artista do álbum";
    states.push(field(ui, name, mixed, &mut now.album_artist, width));
    ui.horizontal(|ui| {
        let half = (width - 12.0) / 2.0;
        ui.spacing_mut().item_spacing.x = 12.0;
        states.push(field(ui, "Ano", mixed, &mut now.year, half));
        if !album {
            states.push(field(ui, "Faixa nº", "", &mut now.number, half));
        }
    });
    if states.iter().any(|s| s.1) {
        bridge::keyboard(states.iter().any(|s| s.0));
    }
    ui.add_space(12.0);
    if app.edit.busy() {
        crate::pages::spinner(ui, "Gravando…");
        return;
    }
    let change = change_of(&app.edit);
    let wrong = wrong(&app.edit);
    if let Some(wrong) = wrong {
        ui.label(RichText::new(wrong).color(theme().accent));
    }
    let ready = wrong.is_none() && !change.is_empty();
    let save = ui.add_enabled_ui(ready, |ui| pill(ui, "Salvar no arquivo", true));
    if save.inner.clicked() {
        bridge::keyboard(false);
        let tracks = app.edit.tracks.clone();
        app.ask_to_write(Work::Change(tracks, change));
    }
    ui.add_space(8.0);
    note(
        ui,
        "O som não é alterado, e o resto das informações do arquivo continua como está. O Android \
         pergunta antes de gravar.",
    );
    ui.add_space(16.0);
}

fn wrong(edit: &Edit) -> Option<&'static str> {
    let is_number = |text: &str| text.trim().is_empty() || text.trim().parse::<u32>().is_ok();
    if !edit.album && edit.now.title.trim().is_empty() {
        return Some("A música precisa de um título.");
    }
    (!is_number(&edit.now.number) || !is_number(&edit.now.year))
        .then_some("O ano e o número da faixa são só números.")
}

fn change_of(edit: &Edit) -> Change {
    let (now, before) = (&edit.now, &edit.before);
    let text = |now: &String, before: &String| {
        let blank = now.trim().is_empty() && edit.album;
        (now.trim() != before.trim() && !blank).then(|| now.trim().to_string())
    };
    let single = |now, before| text(now, before).filter(|_| !edit.album);
    Change {
        title: single(&now.title, &before.title),
        artist: text(&now.artist, &before.artist),
        album: text(&now.album, &before.album),
        album_artist: text(&now.album_artist, &before.album_artist),
        year: text(&now.year, &before.year),
        number: single(&now.number, &before.number),
        cover: match &edit.picture {
            Some((bytes, _)) => Cover::New(bytes.clone()),
            None => Cover::Keep,
        },
    }
}

/// For the tests of the screens.
pub fn type_title(app: &mut App, title: &str) {
    app.edit.now.title = title.into();
}
