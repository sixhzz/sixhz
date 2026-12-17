//! What the middle of the window shows: home, albums, artists, track lists and settings.

use crate::app::{Action, App, View};
use crate::library::{Album, Credit, Grade, Library, Track, fold};
use crate::listens::{Listen, Period, Recap};
use crate::onward::AtEnd;
use crate::qobuz::{self, Tab};
use crate::source::TrackId;
use crate::theme::THEMES;
use crate::widgets::*;
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Id, Key, Label, Layout, Modifiers, PointerButton, Rect,
    Response, RichText, Role, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, WidgetInfo, pos2,
    vec2,
};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TILE: f32 = 156.0;
/// The width of an artist's round picture in a row of them.
const ROUND: f32 = 112.0;
const GAP: f32 = 20.0;
const ROW: f32 = 52.0;
const ZOOMS: [f32; 5] = [0.9, 1.0, 1.1, 1.25, 1.5];
const LICENSES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");

/// Where a track list is shown, which decides its columns, numbers and menu.
#[derive(Clone, Copy, PartialEq)]
pub enum List {
    Album,
    Mixed,
    /// Like `Mixed`, numbered from the bottom: the list is upside down.
    Backwards,
    Playlist(usize),
    /// A track chosen here plays by itself, and similar ones follow.
    Search,
}

/// What a list of tracks can be sorted by. `Number` is the order the list has of itself.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Column {
    #[default]
    Number,
    Title,
    Album,
    Quality,
    Time,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Sort {
    pub by: Column,
    pub down: bool,
}

impl Sort {
    /// A second click on the same column turns the order around.
    fn choose(&mut self, by: Column) {
        *self = Sort {
            by,
            down: self.by == by && !self.down,
        };
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum AlbumOrder {
    #[default]
    Artist,
    Title,
    Year,
    Added,
}

/// What the pages keep between frames: orders chosen, and lists that are slow to make.
#[derive(Default)]
pub struct PageState {
    tracks: Sorted,
    favorites: Sorted,
    order: AlbumOrder,
    /// The quality shown in "Álbuns"; `None` is all of them.
    grade: Option<Grade>,
    albums: Option<Albums>,
    found: Option<Found>,
    top: Option<Top>,
    focus: Option<Id>,
    all_unreadable: bool,
    all_problems: bool,
    all_doubtful: bool,
    licenses: Option<Licenses>,
}

/// A list of tracks in the order chosen, kept until the library, the order or the list changes.
#[derive(Default)]
struct Sorted {
    sort: Sort,
    grade: Option<Grade>,
    made: Option<Made>,
}

struct Made {
    sort: Sort,
    grade: Option<Grade>,
    lib: Arc<Library>,
    from: Vec<TrackId>,
    about: String,
    /// How many of the whole list fall under "Todas" and each grade.
    counts: Counts,
    tracks: Vec<Arc<Track>>,
}

/// The albums of "Álbuns" in the order and quality chosen.
struct Albums {
    order: AlbumOrder,
    grade: Option<Grade>,
    lib: Arc<Library>,
    counts: Counts,
    shown: Vec<usize>,
}

/// Indexed like [`GRADES`].
type Counts = [usize; 4];

const GRADES: [(Option<Grade>, &str); 4] = [
    (None, "Todas"),
    (Some(Grade::HiRes), "Alta resolução"),
    (Some(Grade::Lossless), "Sem perdas"),
    (Some(Grade::Lossy), "Com perdas"),
];

fn counts(grades: impl Iterator<Item = Option<Grade>>) -> Counts {
    let mut counts = [0; 4];
    for grade in grades {
        counts[0] += 1;
        if let Some(i) = GRADES.iter().position(|g| g.0.is_some() && g.0 == grade) {
            counts[i] += 1;
        }
    }
    counts
}

/// A grade that no longer has anything to show gives way to all of them.
fn still_there(grade: Option<Grade>, counts: &Counts) -> Option<Grade> {
    let i = GRADES.iter().position(|g| g.0 == grade).unwrap_or(0);
    grade.filter(|_| counts[i] > 0)
}

impl Sorted {
    /// `ids` are the tracks of the list; `None` is the whole library.
    fn tracks(&mut self, lib: &Arc<Library>, ids: Option<&[TrackId]>) -> &Made {
        let fresh = self.made.as_ref().is_some_and(|m| {
            m.sort == self.sort
                && m.grade == self.grade
                && Arc::ptr_eq(&m.lib, lib)
                && ids.is_none_or(|ids| m.from == ids)
        });
        if !fresh {
            self.made = None;
        }
        self.made.get_or_insert_with(|| {
            let all = ids.map_or_else(|| lib.tracks.clone(), |ids| known(lib, ids));
            let counts = counts(all.iter().map(|t| Some(t.grade())));
            self.grade = still_there(self.grade, &counts);
            let shown: Vec<Arc<Track>> = all
                .into_iter()
                .filter(|t| self.grade.is_none_or(|g| t.grade() == g))
                .collect();
            Made {
                sort: self.sort,
                grade: self.grade,
                lib: lib.clone(),
                from: ids.unwrap_or_default().to_vec(),
                about: summary(&shown),
                counts,
                tracks: sorted(&shown, self.sort),
            }
        })
    }
}

impl Albums {
    fn new(lib: &Arc<Library>, order: AlbumOrder, grade: Option<Grade>) -> Albums {
        let counts = counts(lib.albums.iter().map(Album::grade));
        let grade = still_there(grade, &counts);
        let shown = album_order(lib, order)
            .into_iter()
            .filter(|&i| grade.is_none_or(|g| lib.albums[i].grade() == Some(g)))
            .collect();
        Albums {
            order,
            grade,
            lib: lib.clone(),
            counts,
            shown,
        }
    }
}

/// What a search found, and whether each row of pictures is shown whole.
struct Found {
    query: String,
    lib: Arc<Library>,
    artists: Vec<usize>,
    albums: Vec<usize>,
    tracks: Vec<Arc<Track>>,
    all_artists: bool,
    all_albums: bool,
}

impl Found {
    fn new(lib: &Arc<Library>, query: &str) -> Found {
        Found {
            query: query.to_string(),
            lib: lib.clone(),
            artists: lib.search_artists(query),
            albums: lib.search_albums(query),
            tracks: lib.search_tracks(query),
            all_artists: false,
            all_albums: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.artists.is_empty() && self.albums.is_empty() && self.tracks.is_empty()
    }
}

/// An artist's most heard tracks.
struct Top {
    artist: String,
    listens: usize,
    lib: Arc<Library>,
    tracks: Vec<Arc<Track>>,
}

/// The licences, cut into lines as wide as the window.
#[derive(Default)]
struct Licenses {
    columns: usize,
    lines: Vec<&'static str>,
}

/// The track being moved in a playlist, by where it is shown.
struct Dragged(usize);

impl App {
    pub fn page(&mut self, ui: &mut Ui) {
        let lib = self.lib.clone();
        if !self.search.trim().is_empty() {
            return self.search_page(ui, &lib);
        }
        match self.view.clone() {
            View::Settings => self.settings_page(ui),
            View::Equalizer => self.equalizer_page(ui),
            View::Lyrics => crate::lyrics::page(self, ui),
            View::Recap => self.recap_page(ui),
            View::Qobuz => self.qobuz_page(ui),
            View::Playlist(i) => self.playlist_page(ui, &lib, i),
            _ if lib.tracks.is_empty() => self.welcome(ui),
            View::Smart(rule) => self.smart_page(ui, &lib, rule),
            View::Twins => self.twins_page(ui, &lib),
            View::Home => self.home(ui, &lib),
            View::Vibe => self.vibe_page(ui, &lib),
            View::Albums => self.albums_page(ui, &lib),
            View::Album(id) => match lib.album_of(&id) {
                Some(i) => self.album_page(ui, &lib.albums[i]),
                None => empty(
                    ui,
                    icon::ALBUM,
                    "Álbum não encontrado",
                    "Este álbum não está mais na biblioteca.",
                ),
            },
            View::Artists => self.artists_page(ui, &lib),
            View::Artist(name) => self.artist_page(ui, &lib, &name),
            View::Tracks => self.sorted_page(ui, &lib, false),
            View::Favorites => self.sorted_page(ui, &lib, true),
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        ui.add_space(ui.available_height() * 0.24);
        ui.vertical_centered(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(84.0), Sense::hover());
            logo(ui.painter(), rect.center(), 84.0);
            ui.add_space(10.0);
            if self.scanning() {
                ui.label(RichText::new("Lendo suas músicas").font(serif(30.0)));
                return;
            }
            let text = if self.settings.folders.is_empty() {
                "Onde estão suas músicas?"
            } else {
                "Nenhuma música nessas pastas"
            };
            ui.label(RichText::new(text).font(serif(30.0)));
            ui.add_space(2.0);
            let text =
                "Escolha uma pasta com arquivos FLAC, ALAC, WAV, AIFF, MP3, AAC ou Ogg Vorbis.";
            ui.label(RichText::new(text).color(theme().muted));
            ui.add_space(16.0);
            if primary_button(ui, icon::FOLDER, "Escolher pasta").clicked() {
                self.actions.push(Action::PickFolder);
            }
        });
    }

    fn home(&mut self, ui: &mut Ui, lib: &Library) {
        let mut recent: Vec<usize> = Vec::new();
        for id in &self.settings.history {
            if let Some(i) = lib.album_of(id)
                && !recent.contains(&i)
            {
                recent.push(i);
            }
        }
        let added = album_order(lib, AlbumOrder::Added);
        let hi_res: Vec<usize> = (0..lib.albums.len())
            .filter(|&i| lib.albums[i].hi_res())
            .collect();
        ScrollArea::vertical()
            .id_salt("home")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = ui.available_width() - 12.0;
                let columns = columns(width, TILE);
                let size = tile_size(width, columns);
                for (name, albums) in [
                    ("Ouvidos recentemente", recent),
                    ("Adicionados recentemente", added),
                    ("Em alta resolução", hi_res),
                ] {
                    if albums.is_empty() {
                        continue;
                    }
                    ui.add_space(6.0);
                    heading(ui, name, None);
                    ui.add_space(6.0);
                    ui.push_id(name, |ui| {
                        self.album_row(ui, lib, &albums[..albums.len().min(columns)], size);
                    });
                    ui.add_space(18.0);
                }
                self.follow_focus(ui);
            });
    }

    fn albums_page(&mut self, ui: &mut Ui, lib: &Arc<Library>) {
        title(ui, "Álbuns", &count(lib.albums.len(), "álbum", "álbuns"));
        let mut order = self.pages.order;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Ordenar por").color(theme().muted));
            for (o, name) in [
                (AlbumOrder::Artist, "Artista"),
                (AlbumOrder::Title, "Título"),
                (AlbumOrder::Year, "Ano"),
                (AlbumOrder::Added, "Adicionados há pouco"),
            ] {
                if chip(ui, order == o, name).clicked() {
                    order = o;
                }
            }
        });
        self.pages.order = order;
        let grade = self.pages.grade;
        let mut albums = match self.pages.albums.take() {
            Some(kept)
                if kept.order == order && kept.grade == grade && Arc::ptr_eq(&kept.lib, lib) =>
            {
                kept
            }
            _ => Albums::new(lib, order, grade),
        };
        let mut grade = albums.grade;
        ui.horizontal_wrapped(|ui| grade_pills(ui, &mut grade, &albums.counts));
        ui.add_space(10.0);
        if grade != albums.grade {
            albums = Albums::new(lib, order, grade);
        }
        self.pages.grade = albums.grade;
        // Each order and quality has its own place in the list, and starts at the top.
        ui.push_id((order, grade), |ui| self.album_grid(ui, lib, &albums.shown));
        self.pages.albums = Some(albums);
    }

    fn album_grid(&mut self, ui: &mut Ui, lib: &Library, albums: &[usize]) {
        ScrollArea::vertical()
            .id_salt(("grid", &format!("{:?}", self.view)))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.album_rows(ui, lib, albums);
                self.follow_focus(ui);
            });
    }

    /// Every album, in rows that fill the width.
    fn album_rows(&mut self, ui: &mut Ui, lib: &Library, albums: &[usize]) {
        let width = ui.available_width() - 12.0;
        let columns = columns(width, TILE);
        let size = tile_size(width, columns);
        let height = size + 50.0 + GAP;
        rows(ui, height, albums.len().div_ceil(columns), |ui, row| {
            let from = row * columns;
            let to = (from + columns).min(albums.len());
            self.album_row(ui, lib, &albums[from..to], size);
            ui.add_space(GAP);
        });
    }

    fn album_row(&mut self, ui: &mut Ui, lib: &Library, albums: &[usize], size: f32) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for &i in albums {
                self.album_tile(ui, &lib.albums[i], size);
            }
        });
    }

    fn album_tile(&mut self, ui: &mut Ui, album: &Album, size: f32) {
        let (_, rect) = ui.allocate_space(vec2(size, size + 50.0));
        let id = ui.scope_id().with(("album", album.cover_key()));
        let response = ui.interact(rect, id, Sense::click());
        let response = as_button(ui, response, &format!("Abrir {}", album.title));
        if response.clicked() {
            let key = album.cover_key().clone();
            self.actions.push(Action::Go(View::Album(key)));
        }
        if !ui.is_rect_visible(rect) {
            return;
        }
        let cover = Rect::from_min_size(rect.min, Vec2::splat(size));
        self.cover(ui, cover, 6.0, album.cover_key(), &album.title);
        if album.hi_res() {
            let t = &album.tracks[0];
            let text = match t.bits.unwrap_or(0) {
                1 => t.codec.clone(),
                bits => format!("{bits}/{}", crate::output::khz(t.rate)),
            };
            badge(ui, cover, &text);
        } else if album.grade() == Some(Grade::Lossy) {
            lossy_tag(ui, cover, &album.tracks[0].codec);
        }
        focus_ring(ui, &response, cover.expand(2.0), 8.0);
        let at = pos2(rect.left(), cover.bottom() + 7.0);
        line(
            ui.painter(),
            at,
            size,
            &album.title,
            bold(14.0),
            theme().text,
        );
        line(
            ui.painter(),
            at + vec2(0.0, 20.0),
            size,
            &album.artist,
            body(13.0),
            theme().muted,
        );

        let play =
            Rect::from_center_size(cover.right_bottom() - vec2(28.0, 28.0), Vec2::splat(40.0));
        let play_response = ui.interact(play, id.with("play"), Sense::click());
        if response.hovered() || play_response.hovered() || play_response.has_focus() {
            ui.painter()
                .circle_filled(play.center(), 20.0, theme().accent);
            ui.painter().text(
                play.center(),
                Align2::CENTER_CENTER,
                icon::PLAY,
                glyph(16.0),
                theme().on_accent,
            );
        }
        focus_ring(ui, &play_response, play, 20.0);
        let play_label = format!("Tocar {}", album.title);
        if as_button(ui, play_response, &play_label).clicked() {
            self.actions.push(Action::Play(album.tracks.clone(), 0));
        }
        response.context_menu(|ui| self.menu(ui, &album.tracks, None));
    }

    fn album_page(&mut self, ui: &mut Ui, album: &Album) {
        ScrollArea::vertical()
            .id_salt(("album", album.cover_key()))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let size = (ui.available_width() * 0.3).clamp(150.0, 232.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
                    self.cover(ui, rect, 8.0, album.cover_key(), &album.title);
                    ui.add_space(18.0);
                    ui.vertical(|ui| {
                        ui.add_space(((size - 190.0) / 2.0).max(0.0));
                        let text = RichText::new(&album.title).font(serif(34.0));
                        ui.add(Label::new(text).wrap());
                        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 22.0));
                        self.artists_line(
                            ui,
                            rect,
                            (&album.artist, &album.credits),
                            (bold(16.0), theme().accent),
                            ui.scope_id().with("artist-link"),
                            str::to_string,
                        );
                        let mut facts: Vec<String> = Vec::new();
                        facts.extend(album.year.map(|y| y.to_string()));
                        facts.extend((!album.genre.is_empty()).then(|| album.genre.clone()));
                        facts.push(count(album.tracks.len(), "faixa", "faixas"));
                        facts.push(long_time(album.seconds()));
                        ui.label(RichText::new(facts.join(", ")).color(theme().muted));
                        let quality = album.tracks[0].quality();
                        let same = album.tracks.iter().all(|t| t.quality() == quality);
                        ui.horizontal(|ui| {
                            if same {
                                let ink = if album.hi_res() {
                                    theme().gold
                                } else {
                                    theme().muted
                                };
                                ui.label(RichText::new(quality).color(ink));
                            }
                            if let Some(dr) =
                                self.dynamics.album(album).filter(|_| !self.settings.basic)
                            {
                                crate::dr::chip(ui, dr);
                            }
                            let odd = |t: &&Arc<Track>| self.origins.is_doubtful(t);
                            if !self.settings.basic
                                && let Some(track) = album.tracks.iter().find(odd)
                            {
                                let text = RichText::new("Origem suspeita").font(bold(12.0));
                                ui.label(text.color(theme().accent))
                                    .on_hover_text(self.origins.describe(track));
                            }
                        });
                        ui.add_space(8.0);
                        self.play_buttons(ui, &album.tracks);
                        if !self.settings.basic && crate::rip::is_cd(&album.tracks) {
                            ui.add_space(6.0);
                            let hint = "Compara com as ripagens de outras pessoas pela internet. \
                                        Só vai o número que identifica o CD";
                            let check = text_button(
                                ui,
                                "Conferir no AccurateRip",
                                "Conferir no AccurateRip",
                            );
                            if check.on_hover_text(hint).clicked() {
                                let tracks = album.tracks.clone();
                                (self.actions).push(Action::Rip(album.title.clone(), tracks));
                            }
                        }
                    });
                });
                ui.add_space(18.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                let discs = album.tracks.last().map_or(1, |t| t.disc);
                let mut disc = 0;
                for i in 0..album.tracks.len() {
                    if discs > 1 && album.tracks[i].disc != disc {
                        disc = album.tracks[i].disc;
                        ui.add_space(10.0);
                        let text = format!("Disco {disc}");
                        ui.label(RichText::new(text).font(bold(14.0)).color(theme().muted));
                        ui.add_space(4.0);
                    }
                    self.track_row(ui, &album.tracks, i, List::Album);
                }
                ui.add_space(24.0);
                let subject = crate::about::Subject::album(album);
                self.about_part(ui, "Sobre o álbum", subject);
                self.follow_focus(ui);
            });
    }

    fn artists_page(&mut self, ui: &mut Ui, lib: &Library) {
        title(
            ui,
            "Artistas",
            &count(lib.artists.len(), "artista", "artistas"),
        );
        ScrollArea::vertical()
            .id_salt("artists")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                rows(ui, 64.0, lib.artists.len(), |ui, i| {
                    let artist = &lib.artists[i];
                    let name = &artist.name;
                    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 64.0));
                    let id = ui.scope_id().with(("artist", i));
                    let response = ui.interact(rect, id, Sense::click());
                    if response.hovered() || response.has_focus() {
                        ui.painter().rect_filled(rect, 6.0, theme().surface);
                    }
                    focus_ring(ui, &response, rect.shrink(2.0), 6.0);
                    let cover = Rect::from_min_size(rect.min + vec2(8.0, 8.0), Vec2::splat(48.0));
                    self.cover(ui, cover, 24.0, artist.cover(lib), name);
                    let at = pos2(cover.right() + 14.0, rect.top() + 12.0);
                    let width = rect.right() - at.x - 12.0;
                    line(ui.painter(), at, width, name, bold(15.0), theme().text);
                    let text = works(artist);
                    line(
                        ui.painter(),
                        at + vec2(0.0, 21.0),
                        width,
                        &text,
                        body(13.0),
                        theme().muted,
                    );
                    if as_button(ui, response, name).clicked() {
                        self.actions.push(Action::Go(View::Artist(name.clone())));
                    }
                });
                self.follow_focus(ui);
            });
    }

    fn artist_page(&mut self, ui: &mut Ui, lib: &Arc<Library>, name: &str) {
        let Some(artist) = lib.artist(name) else {
            return empty(
                ui,
                icon::ARTIST,
                "Artista não encontrado",
                "Este artista não está mais na biblioteca.",
            );
        };
        let (name, albums) = (artist.name.as_str(), &artist.albums);
        let tracks = artist.tracks(lib);
        let top = self.most_heard(lib, name);
        ScrollArea::vertical()
            .id_salt(("artist", name))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let size = (ui.available_width() * 0.25).clamp(120.0, 180.0);
                    let (_, rect) = ui.allocate_space(Vec2::splat(size));
                    self.cover(ui, rect, size / 2.0, artist.cover(lib), name);
                    ui.add_space(18.0);
                    ui.vertical(|ui| {
                        ui.add_space(((size - 150.0) / 2.0).max(0.0));
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.label(
                            RichText::new("Artista")
                                .font(bold(13.0))
                                .color(theme().muted),
                        );
                        ui.add(Label::new(RichText::new(name).font(serif(34.0))).wrap());
                        let seconds = tracks.iter().map(|t| t.seconds).sum();
                        let about = format!(
                            "{}, {}, {}",
                            works(artist),
                            count(tracks.len(), "faixa", "faixas"),
                            long_time(seconds)
                        );
                        ui.label(RichText::new(about).color(theme().muted));
                        ui.add_space(8.0);
                        self.play_buttons(ui, &tracks);
                    });
                });
                ui.add_space(24.0);
                if !top.is_empty() {
                    heading(ui, "Mais ouvidas", None);
                    ui.add_space(4.0);
                    ui.push_id("top", |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for i in 0..top.len() {
                            self.track_row(ui, &top, i, List::Mixed);
                        }
                    });
                    ui.add_space(24.0);
                }
                if !albums.is_empty() {
                    heading(ui, "Álbuns", None);
                    ui.add_space(6.0);
                    ui.push_id("albums", |ui| self.album_rows(ui, lib, albums));
                }
                if !artist.guest.is_empty() {
                    ui.add_space(6.0);
                    heading(ui, "Participações", None);
                    ui.add_space(4.0);
                    ui.push_id("guest", |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for i in 0..artist.guest.len() {
                            self.track_row(ui, &artist.guest, i, List::Mixed);
                        }
                    });
                    ui.add_space(24.0);
                }
                let subject = crate::about::Subject::artist(artist);
                self.about_part(ui, "Sobre o artista", subject);
                self.follow_focus(ui);
            });
    }

    /// What the internet says of the artist or the album, or the way to turn that on.
    fn about_part(&mut self, ui: &mut Ui, name: &str, subject: crate::about::Subject) {
        if self.settings.basic {
            return;
        }
        ui.spacing_mut().item_spacing.y = 4.0;
        heading(ui, name, None);
        ui.add_space(4.0);
        let room = ui.available_width().min(760.0);
        ui.allocate_ui(vec2(room, 0.0), |ui| {
            ui.set_width(room);
            if !self.settings.online_about {
                if text_button(ui, "Buscar na internet", "Buscar na internet").clicked() {
                    self.actions.push(Action::SetOnlineAbout(true));
                }
                let text = RichText::new(crate::about::PRIVACY).color(theme().muted);
                ui.add(Label::new(text).wrap());
                return;
            }
            let dir = self.store.dir().to_path_buf();
            self.about.follow(ui.ctx(), &dir, subject);
            let button = |ui: &mut Ui, name: &str| text_button(ui, name, name).clicked();
            if let Some(link) = self.about.show(ui, button) {
                ui.ctx().open_url(egui::OpenUrl::new_tab(link));
            }
        });
        ui.add_space(24.0);
    }

    fn most_heard(&mut self, lib: &Arc<Library>, artist: &str) -> Vec<Arc<Track>> {
        if let Some(top) = &self.pages.top
            && top.artist == artist
            && top.listens == self.listens.len()
            && Arc::ptr_eq(&top.lib, lib)
        {
            return top.tracks.clone();
        }
        let tracks = most_heard(lib, &self.listens, artist);
        self.pages.top = Some(Top {
            artist: artist.to_string(),
            listens: self.listens.len(),
            lib: lib.clone(),
            tracks: tracks.clone(),
        });
        tracks
    }

    fn search_page(&mut self, ui: &mut Ui, lib: &Arc<Library>) {
        let query = self.search.trim().to_string();
        let mut found = match self.pages.found.take() {
            Some(f) if f.query == query && Arc::ptr_eq(&f.lib, lib) => f,
            _ => Found::new(lib, &query),
        };
        if found.is_empty() {
            title(ui, "Busca", "");
            empty(
                ui,
                icon::SEARCH,
                &format!("Nada encontrado para “{query}”"),
                "Confira se o nome está escrito certo, ou busque só uma parte dele.",
            );
        } else {
            ScrollArea::vertical()
                .id_salt(("search", &query))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.found_artists(ui, lib, &mut found);
                    self.found_albums(ui, lib, &mut found);
                    if !found.tracks.is_empty() {
                        heading(ui, "Faixas", None);
                        ui.add_space(4.0);
                        self.track_rows(ui, &found.tracks, List::Search);
                    }
                    ui.add_space(16.0);
                    self.follow_focus(ui);
                });
        }
        self.pages.found = Some(found);
    }

    fn found_artists(&mut self, ui: &mut Ui, lib: &Library, found: &mut Found) {
        let all = &found.artists;
        if all.is_empty() {
            return;
        }
        let width = ui.available_width() - 12.0;
        let columns = columns(width, ROUND);
        let size = tile_size(width, columns);
        let more = (all.len() > columns).then_some((&mut found.all_artists, "os artistas"));
        heading(ui, "Artistas", more);
        ui.add_space(6.0);
        let shown = if found.all_artists {
            all.len()
        } else {
            all.len().min(columns)
        };
        ui.push_id("artists", |ui| {
            rows(ui, size + 30.0 + GAP, shown.div_ceil(columns), |ui, row| {
                let from = row * columns;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    for &i in &all[from..(from + columns).min(shown)] {
                        self.artist_tile(ui, lib, i, size);
                    }
                });
                ui.add_space(GAP);
            });
        });
    }

    fn found_albums(&mut self, ui: &mut Ui, lib: &Library, found: &mut Found) {
        let all = &found.albums;
        if all.is_empty() {
            return;
        }
        let columns = columns(ui.available_width() - 12.0, TILE);
        let more = (all.len() > columns).then_some((&mut found.all_albums, "os álbuns"));
        heading(ui, "Álbuns", more);
        ui.add_space(6.0);
        let shown = if found.all_albums {
            all.len()
        } else {
            all.len().min(columns)
        };
        ui.push_id("albums", |ui| self.album_rows(ui, lib, &all[..shown]));
    }

    /// A round picture with the name below.
    fn artist_tile(&mut self, ui: &mut Ui, lib: &Library, index: usize, size: f32) {
        let artist = &lib.artists[index];
        let name = &artist.name;
        let (_, rect) = ui.allocate_space(vec2(size, size + 30.0));
        let id = ui.scope_id().with(("artist", index));
        let response = ui.interact(rect, id, Sense::click());
        if ui.is_rect_visible(rect) {
            let cover = Rect::from_min_size(rect.min, Vec2::splat(size));
            self.cover(ui, cover, size / 2.0, artist.cover(lib), name);
            focus_ring(ui, &response, cover.expand(2.0), size / 2.0 + 2.0);
            let at = pos2(rect.left(), cover.bottom() + 8.0);
            let used = centered_line(ui.painter(), at, size, name, bold(14.0), theme().text);
            if response.hovered() {
                let stroke = Stroke::new(1.0, theme().text);
                ui.painter()
                    .hline(used.x_range(), used.bottom() - 1.0, stroke);
            }
        }
        if as_button(ui, response, name).clicked() {
            self.actions.push(Action::Go(View::Artist(name.clone())));
        }
    }

    fn playlist_page(&mut self, ui: &mut Ui, lib: &Library, i: usize) {
        let Some(playlist) = self.settings.playlists.get(i) else {
            return empty(
                ui,
                icon::PLAYLIST,
                "Playlist não encontrada",
                "Esta playlist não existe mais.",
            );
        };
        let name = playlist.name.clone();
        let tracks = known(lib, &playlist.tracks);
        let missing = playlist.tracks.len() - tracks.len();
        let mut about = if tracks.is_empty() {
            String::new()
        } else {
            summary(&tracks)
        };
        if missing > 0 {
            let text = count(missing, "faixa não encontrada", "faixas não encontradas");
            about = format!("{about}{}{text}", if about.is_empty() { "" } else { ", " });
        }
        title(ui, &name, &about);
        ui.horizontal_wrapped(|ui| {
            if !tracks.is_empty() {
                self.play_pair(ui, &tracks);
            }
            if secondary_button(ui, icon::EDIT, "Renomear").clicked() {
                self.actions.push(Action::AskRenamePlaylist(i));
            }
            if !tracks.is_empty() {
                self.more_button(ui, &tracks);
            }
            if icon_button(ui, icon::DELETE, 15.0, theme().muted, "Excluir playlist").clicked() {
                self.actions.push(Action::AskDeletePlaylist(i));
            }
        });
        ui.add_space(8.0);
        if tracks.is_empty() {
            return empty(
                ui,
                icon::PLAYLIST,
                "Nenhuma música ainda",
                "Para adicionar músicas, abra o menu de uma faixa ou clique com o botão direito \
                 em um álbum.",
            );
        }
        self.track_list(ui, &tracks, List::Playlist(i));
    }

    /// "Faixas" and "Favoritas", which can be sorted by their columns.
    fn sorted_page(&mut self, ui: &mut Ui, lib: &Arc<Library>, favorites: bool) {
        let (name, kept) = if favorites {
            ("Favoritas", &mut self.pages.favorites)
        } else {
            ("Faixas", &mut self.pages.tracks)
        };
        let mut state = std::mem::take(kept);
        let ids = favorites.then_some(self.settings.favorites.as_slice());
        let made = state.tracks(lib, ids);
        if made.tracks.is_empty() {
            title(ui, name, "");
            empty(
                ui,
                icon::HEART,
                "Nenhuma favorita ainda",
                "Use o coração ao lado de uma faixa para guardá-la aqui.",
            );
        } else {
            title(ui, name, &made.about);
            let mut grade = made.grade;
            ui.horizontal_wrapped(|ui| {
                self.play_pair(ui, &made.tracks);
                self.more_button(ui, &made.tracks);
                if !favorites {
                    // Beside the buttons, so the list loses no height.
                    ui.add_space(12.0);
                    grade_pills(ui, &mut grade, &made.counts);
                }
            });
            ui.add_space(8.0);
            let mut sort = made.sort;
            list_header(ui, &mut sort);
            let list = if sort
                == (Sort {
                    by: Column::Number,
                    down: true,
                }) {
                List::Backwards
            } else {
                List::Mixed
            };
            let place = (made.sort, made.grade);
            ui.push_id(place, |ui| self.track_list(ui, &made.tracks, list));
            state.sort = sort;
            state.grade = grade;
        }
        *if favorites {
            &mut self.pages.favorites
        } else {
            &mut self.pages.tracks
        } = state;
    }

    pub fn play_buttons(&mut self, ui: &mut Ui, tracks: &[Arc<Track>]) {
        ui.horizontal_wrapped(|ui| {
            self.play_pair(ui, tracks);
            self.more_button(ui, tracks);
        });
    }

    fn play_pair(&mut self, ui: &mut Ui, tracks: &[Arc<Track>]) {
        if primary_button(ui, icon::PLAY, "Tocar").clicked() {
            self.actions.push(Action::Play(tracks.to_vec(), 0));
        }
        if secondary_button(ui, icon::SHUFFLE, "Aleatório").clicked() {
            self.actions.push(Action::PlayShuffled(tracks.to_vec()));
        }
    }

    fn more_button(&mut self, ui: &mut Ui, tracks: &[Arc<Track>]) {
        let more = icon_button(ui, icon::MORE, 15.0, theme().muted, "Mais opções");
        egui::Popup::menu(&more).show(|ui| self.menu(ui, tracks, None));
    }

    pub fn track_list(&mut self, ui: &mut Ui, tracks: &[Arc<Track>], list: List) {
        ScrollArea::vertical()
            .id_salt(("tracks", &format!("{:?}", self.view)))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.track_rows(ui, tracks, list);
                ui.add_space(16.0);
                self.follow_focus(ui);
            });
    }

    fn track_rows(&mut self, ui: &mut Ui, tracks: &[Arc<Track>], list: List) {
        let all = rows(ui, ROW, tracks.len(), |ui, i| {
            self.track_row(ui, tracks, i, list);
        });
        if let List::Playlist(p) = list {
            self.drop_track(ui, p, all, tracks.len());
        }
    }

    fn track_row(&mut self, ui: &mut Ui, tracks: &[Arc<Track>], i: usize, list: List) {
        let track = &tracks[i];
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW));
        let id = row_id(ui, i);
        let movable = matches!(list, List::Playlist(_));
        let sense = if movable {
            Sense::click_and_drag()
        } else {
            Sense::click()
        };
        let response = ui.interact(rect, id, sense);
        let name = format!("{}, {}", track.title, track.artist);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &name));
        if response.has_focus() {
            arrow_keys(ui, id, i, tracks.len());
        }
        let by_key = response.clicked() && !response.clicked_by(PointerButton::Primary);
        if !ui.is_rect_visible(rect) {
            if by_key {
                self.play_row(tracks, i, list);
            }
            return;
        }
        if movable && response.drag_started_by(PointerButton::Primary) {
            egui::DragAndDrop::set_payload(ui.ctx(), Dragged(i));
        }
        let moving = egui::DragAndDrop::payload::<Dragged>(ui.ctx());
        let current = self
            .player
            .current()
            .is_some_and(|e| e.track.id == track.id);
        let over = moving.is_none() && ui.rect_contains_pointer(rect);
        if over || response.has_focus() || moving.is_some_and(|d| d.0 == i) {
            ui.painter().rect_filled(rect, 6.0, theme().surface);
        }
        focus_ring(ui, &response, rect.shrink(2.0), 6.0);
        let y = rect.center().y;
        let parts = Parts::of(rect, list != List::Album);

        let play = ui.interact(parts.number, id.with("play"), Sense::CLICK);
        if over || current {
            let playing = current && self.player.is_playing();
            let symbol = if playing && over {
                icon::PAUSE
            } else if current && !over {
                icon::VOLUME
            } else {
                icon::PLAY
            };
            let ink = if current {
                theme().accent
            } else {
                theme().text
            };
            ui.painter().text(
                parts.number.center(),
                Align2::CENTER_CENTER,
                symbol,
                glyph(14.0),
                ink,
            );
        } else {
            let n = match list {
                List::Album if track.number > 0 => track.number as usize,
                List::Backwards => tracks.len() - i,
                _ => i + 1,
            };
            ui.painter().text(
                parts.number.center(),
                Align2::CENTER_CENTER,
                n,
                body(13.0),
                theme().muted,
            );
        }
        let x = parts.title.left();
        let width = parts.title.width();
        let ink = if current {
            theme().accent
        } else {
            theme().text
        };
        line(
            ui.painter(),
            pos2(x, y - 20.0),
            width,
            &track.title,
            body(14.5),
            ink,
        );
        let muted = theme().muted;
        let lib = self.lib.clone();
        self.artists_line(
            ui,
            Rect::from_min_size(pos2(x, y + 1.0), vec2(width, 0.0)),
            (&track.artist, lib.credits(track)),
            (body(12.5), muted),
            id.with("artist"),
            |name| format!("Ir para o artista {name}"),
        );
        if let Some(r) = parts.album
            && !track.album.is_empty()
        {
            let at = pos2(r.left(), y - 9.0);
            let used = line(
                ui.painter(),
                at,
                r.width() - 16.0,
                &track.album,
                body(13.0),
                muted,
            );
            let label = format!("Ir para o álbum {}", track.album);
            if link(ui, used, id.with("album"), Sense::CLICK, muted, &label).clicked() {
                self.actions.push(Action::Go(View::Album(track.id.clone())));
            }
        }
        if let Some(r) = parts.quality {
            let ink = if track.hi_res() {
                theme().gold
            } else {
                theme().muted
            };
            let width = r.width() - 8.0;
            line(
                ui.painter(),
                pos2(r.left(), y - 8.0),
                width,
                &track.quality(),
                body(12.0),
                ink,
            );
        }
        ui.painter().text(
            parts.time.right_center() - vec2(6.0, 0.0),
            Align2::RIGHT_CENTER,
            clock(track.seconds),
            body(13.0),
            theme().muted,
        );
        let heart = Rect::from_center_size(parts.heart.center(), Vec2::splat(32.0));
        self.heart(ui, heart, &track.id);

        let more = Rect::from_center_size(parts.more.center(), Vec2::splat(32.0));
        let more_response = ui.interact(more, id.with("more"), Sense::click());
        paint_icon_button(ui, more, &more_response, icon::MORE, 14.0, theme().muted);
        let more_response = as_button(ui, more_response, "Mais opções");
        let one = std::slice::from_ref(track);
        let place = match list {
            List::Playlist(p) => Some((p, i)),
            _ => None,
        };
        egui::Popup::menu(&more_response).show(|ui| self.menu(ui, one, place));

        let play = as_button(ui, play, &format!("Tocar {}", track.title));
        if play.clicked() || by_key || response.double_clicked() {
            self.play_row(tracks, i, list);
        }
        response.context_menu(|ui| self.menu(ui, one, place));
    }

    /// What a click on a row's number, Enter on the row or a double click does.
    fn play_row(&mut self, tracks: &[Arc<Track>], i: usize, list: List) {
        let track = &tracks[i];
        let current = self
            .player
            .current()
            .is_some_and(|e| e.track.id == track.id);
        if current {
            return self.player.toggle();
        }
        // Without the similar ones, the other results are what follows.
        let similar = self.settings.ending() == AtEnd::Similar;
        let alone = list == List::Search && similar;
        self.actions.push(if alone {
            Action::Play(vec![track.clone()], 0)
        } else {
            Action::Play(tracks.to_vec(), i)
        });
    }

    /// A line of artists at the top of `room`, in which each name leads to that person's page.
    /// Names the library does not know are plain text.
    pub fn artists_line(
        &mut self,
        ui: &Ui,
        room: Rect,
        (text, credits): (&str, &[Credit]),
        style: (FontId, Color32),
        id: Id,
        label: impl Fn(&str) -> String,
    ) {
        let names: Vec<_> = credits.iter().map(|c| c.at.clone()).collect();
        let (at, width) = (room.min, room.width());
        if let Some(k) = names_line(ui, at, width, (text, &names), style, id, label) {
            let name = self.lib.artists[credits[k].artist].name.clone();
            self.actions.push(Action::Go(View::Artist(name)));
        }
    }

    /// While a track of a playlist is dragged, shows where it would land, and moves it there when
    /// it is let go.
    fn drop_track(&mut self, ui: &Ui, playlist: usize, all: Rect, count: usize) {
        let ctx = ui.ctx();
        let (Some(dragged), Some(pointer)) = (
            egui::DragAndDrop::payload::<Dragged>(ctx),
            ctx.pointer_latest_pos(),
        ) else {
            return;
        };
        let view = ui.clip_rect();
        if !view.expand2(vec2(24.0, ROW)).contains(pointer) {
            return;
        }
        // Near an edge, the list comes along.
        let pull = if pointer.y < view.top() + ROW {
            view.top() + ROW - pointer.y
        } else if pointer.y > view.bottom() - ROW {
            view.bottom() - ROW - pointer.y
        } else {
            0.0
        };
        if pull != 0.0 {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            let none = egui::style::ScrollAnimation::none();
            ui.scroll_with_delta_animation(vec2(0.0, pull * dt * 10.0), none);
            ctx.request_repaint();
        }
        let slot = (((pointer.y - all.top()) / ROW).round().max(0.0) as usize).min(count);
        let y = all.top() + slot as f32 * ROW;
        let accent = theme().accent;
        ui.painter()
            .hline(all.x_range(), y, Stroke::new(2.0, accent));
        ui.painter()
            .circle_filled(pos2(all.left() + 4.0, y), 4.0, accent);
        if ui.input(|i| i.pointer.any_released())
            && let Some(to) = landing(dragged.0, slot)
        {
            let real = self.real_places(playlist);
            if let (Some(&from), Some(&to)) = (real.get(dragged.0), real.get(to)) {
                self.actions
                    .push(Action::MoveInPlaylist(playlist, from, to));
            }
        }
    }

    /// Where each track shown in a playlist really is: missing files are not shown.
    fn real_places(&self, playlist: usize) -> Vec<usize> {
        let Some(p) = self.settings.playlists.get(playlist) else {
            return Vec::new();
        };
        (p.tracks.iter().enumerate())
            .filter(|(_, id)| self.lib.track(id).is_some())
            .map(|(at, _)| at)
            .collect()
    }

    /// `place` is the playlist and position, when the menu belongs to a track inside one.
    pub fn menu(&mut self, ui: &mut Ui, tracks: &[Arc<Track>], place: Option<(usize, usize)>) {
        ui.set_min_width(210.0);
        let mut chosen = None;
        if ui.button("Tocar em seguida").clicked() {
            chosen = Some(Action::PlayNext(tracks.to_vec()));
        }
        if ui.button("Adicionar à fila").clicked() {
            chosen = Some(Action::Enqueue(tracks.to_vec()));
        }
        let ids = || tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        ui.menu_button("Adicionar à playlist", |ui| {
            for (i, p) in self.settings.playlists.iter().enumerate() {
                if ui.button(&p.name).clicked() {
                    chosen = Some(Action::AddToPlaylist(i, ids()));
                }
            }
            if ui.button("Nova playlist").clicked() {
                chosen = Some(Action::AskNewPlaylist(ids()));
            }
        });
        if let [track] = tracks {
            ui.separator();
            let now = self.stars(track);
            let named = |stars: u8| count(stars.into(), "estrela", "estrelas");
            let title = match now {
                0 => "Dar uma nota".to_string(),
                _ => format!("Nota: {}", named(now)),
            };
            ui.menu_button(title, |ui| {
                for stars in (1..=crate::sync::STARS).rev() {
                    if ui.selectable_label(now == stars, named(stars)).clicked() {
                        chosen = Some(Action::Rate(track.id.clone(), stars));
                    }
                }
                if now > 0 && ui.button("Tirar a nota").clicked() {
                    chosen = Some(Action::Rate(track.id.clone(), 0));
                }
            });
            if !self.settings.basic && ui.button("Músicas na mesma vibe").clicked() {
                chosen = Some(Action::Vibe(track.id.clone()));
            }
            if ui.button("Ir para o álbum").clicked() {
                chosen = Some(Action::Go(View::Album(track.id.clone())));
            }
            if ui.button("Ir para o artista").clicked() {
                // The first one named on the track, who is usually the album's artist.
                let first = self.lib.credits(track).first();
                let name = first.map_or(&track.album_artist, |c| &self.lib.artists[c.artist].name);
                chosen = Some(Action::Go(View::Artist(name.clone())));
            }
            let known = track.id.file().is_some() && !self.settings.basic;
            if known && ui.button("Detalhes do arquivo").clicked() {
                chosen = Some(Action::Details(track.clone()));
            }
            if !self.settings.basic && ui.button("Espectrograma").clicked() {
                chosen = Some(Action::Spectrum(track.clone()));
            }
            if !self.settings.basic && ui.button("Card para compartilhar").clicked() {
                chosen = Some(Action::Card(track.clone()));
            }
        }
        if let Some((playlist, shown)) = place {
            ui.separator();
            // The list on screen leaves out missing files, so these are the real positions.
            let real = self.real_places(playlist);
            let up = shown.checked_sub(1);
            let down = Some(shown + 1).filter(|&to| to < real.len());
            for (label, to) in [("Mover para cima", up), ("Mover para baixo", down)] {
                if ui
                    .add_enabled(to.is_some(), egui::Button::new(label))
                    .clicked()
                    && let (Some(&from), Some(&to)) =
                        (real.get(shown), to.and_then(|t| real.get(t)))
                {
                    chosen = Some(Action::MoveInPlaylist(playlist, from, to));
                }
            }
            if ui.button("Remover desta playlist").clicked() {
                chosen = (real.get(shown)).map(|&at| Action::RemoveFromPlaylist(playlist, at));
            }
        }
        if let Some(action) = chosen {
            self.actions.push(action);
            ui.close();
        }
    }

    /// Keyboard focus that lands outside the view brings the page along to it. Called at the end
    /// of what a scroll area shows.
    fn follow_focus(&mut self, ui: &Ui) {
        let focused = ui.memory(|m| m.focused());
        if focused == self.pages.focus {
            return;
        }
        let Some(id) = focused else {
            self.pages.focus = None;
            return;
        };
        let Some(r) = ui.ctx().read_response(id) else {
            return;
        };
        self.pages.focus = focused;
        let clip = ui.clip_rect();
        // A widget of this area is cut by its edge just like this; one elsewhere is not.
        let inside = r.layer_id == ui.layer_id() && r.interact_rect == r.rect.intersect(clip);
        if inside && !clip.contains_rect(r.rect) {
            r.scroll_to_me(None);
        }
    }

    fn qobuz_page(&mut self, ui: &mut Ui) {
        if self.qobuz.session.is_some() {
            return self.qobuz_favorites(ui);
        }
        title(ui, "Conta Qobuz", "");
        ScrollArea::vertical()
            .id_salt("qobuz")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(520.0);
                self.qobuz_form(ui);
                if let Some(error) = &self.qobuz.error {
                    ui.add_space(10.0);
                    error_text(ui, error);
                }
                ui.add_space(28.0);
                qobuz_notice(ui);
                ui.add_space(24.0);
            });
    }

    fn qobuz_favorites(&mut self, ui: &mut Ui) {
        // The first visit loads them; after an error, only the button tries again.
        if self.qobuz.favorites.is_none() && self.qobuz.error.is_none() {
            self.qobuz.refresh();
        }
        let about = self.qobuz.session.as_ref().map_or(String::new(), |s| {
            let plan = s.plan.as_ref().map(|p| format!(", plano {p}"));
            format!("{}{}", s.name, plan.unwrap_or_default())
        });
        title(ui, "Favoritas no Qobuz", &about);
        ui.horizontal(|ui| {
            let loading = self.qobuz.loading();
            ui.add_enabled_ui(!loading, |ui| {
                if secondary_button(ui, icon::REFRESH, "Atualizar").clicked() {
                    self.qobuz.refresh();
                }
            });
            if secondary_button(ui, "", "Sair da conta").clicked() {
                self.qobuz.sign_out();
            }
            if loading {
                ui.add(egui::Spinner::new().size(16.0).color(theme().accent));
                ui.label(RichText::new("Buscando suas favoritas").color(theme().muted));
            }
        });
        if let Some(error) = &self.qobuz.error {
            ui.add_space(4.0);
            error_text(ui, error);
        }
        ui.add_space(4.0);
        note(
            ui,
            "O sixhz ainda não toca o catálogo do Qobuz. Um clique abre o álbum no site deles.",
        );
        qobuz_notice(ui);
        ui.add_space(8.0);

        // Taken out while it is drawn, because covers need the rest of the app.
        let Some(favorites) = self.qobuz.favorites.take() else {
            return;
        };
        ui.horizontal(|ui| {
            for (tab, label) in [
                (
                    Tab::Albums,
                    count(favorites.albums.len(), "álbum", "álbuns"),
                ),
                (
                    Tab::Tracks,
                    count(favorites.tracks.len(), "faixa", "faixas"),
                ),
                (
                    Tab::Artists,
                    count(favorites.artists.len(), "artista", "artistas"),
                ),
            ] {
                if chip(ui, self.qobuz.tab == tab, &label).clicked() {
                    self.qobuz.tab = tab;
                }
            }
        });
        ui.add_space(8.0);
        match self.qobuz.tab {
            Tab::Albums if favorites.albums.is_empty() => {
                note(ui, "Você não tem álbuns favoritos no Qobuz.");
            }
            Tab::Tracks if favorites.tracks.is_empty() => {
                note(ui, "Você não tem faixas favoritas no Qobuz.");
            }
            Tab::Artists if favorites.artists.is_empty() => {
                note(ui, "Você não tem artistas favoritos no Qobuz.");
            }
            Tab::Albums => self.qobuz_albums(ui, &favorites.albums),
            Tab::Tracks => self.qobuz_tracks(ui, &favorites.tracks),
            Tab::Artists => {
                ScrollArea::vertical()
                    .id_salt("qobuz-artists")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        rows(ui, 30.0, favorites.artists.len(), |ui, i| {
                            let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 30.0));
                            let name = &favorites.artists[i];
                            let at = rect.left_center() - vec2(0.0, 10.0);
                            line(
                                ui.painter(),
                                at,
                                rect.width(),
                                name,
                                body(15.0),
                                theme().text,
                            );
                        });
                    });
            }
        }
        self.qobuz.favorites = Some(favorites);
    }

    fn qobuz_albums(&mut self, ui: &mut Ui, albums: &[qobuz::FavoriteAlbum]) {
        ScrollArea::vertical()
            .id_salt("qobuz-albums")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = ui.available_width() - 12.0;
                let columns = columns(width, TILE);
                let size = tile_size(width, columns);
                rows(
                    ui,
                    size + 50.0 + GAP,
                    albums.len().div_ceil(columns),
                    |ui, row| {
                        let from = row * columns;
                        let to = (from + columns).min(albums.len());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = GAP;
                            for album in &albums[from..to] {
                                self.qobuz_tile(ui, album, size);
                            }
                        });
                        ui.add_space(GAP);
                    },
                );
                self.follow_focus(ui);
            });
    }

    fn qobuz_tile(&mut self, ui: &mut Ui, album: &qobuz::FavoriteAlbum, size: f32) {
        let (rect, response) = ui.allocate_exact_size(vec2(size, size + 50.0), Sense::click());
        let cover = Rect::from_min_size(rect.min, Vec2::splat(size));
        self.cover(ui, cover, 6.0, &album.cover, &album.title);
        if let Some(text) = &album.badge {
            badge(ui, cover, text);
        }
        focus_ring(ui, &response, cover.expand(2.0), 8.0);
        let at = pos2(rect.left(), cover.bottom() + 7.0);
        line(
            ui.painter(),
            at,
            size,
            &album.title,
            bold(14.0),
            theme().text,
        );
        line(
            ui.painter(),
            at + vec2(0.0, 20.0),
            size,
            &album.artist,
            body(13.0),
            theme().muted,
        );
        open_on_qobuz(ui, response, &album.title, album.url.as_deref());
    }

    fn qobuz_tracks(&mut self, ui: &mut Ui, tracks: &[qobuz::FavoriteTrack]) {
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical()
            .id_salt("qobuz-tracks")
            .auto_shrink([false, false])
            .show_rows(ui, ROW, tracks.len(), |ui, rows| {
                for track in &tracks[rows] {
                    let size = vec2(ui.available_width(), ROW);
                    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                    if response.hovered() || response.has_focus() {
                        ui.painter().rect_filled(rect, 6.0, theme().surface);
                    }
                    focus_ring(ui, &response, rect.shrink(2.0), 6.0);
                    let cover = Rect::from_min_size(rect.min + vec2(6.0, 6.0), Vec2::splat(40.0));
                    self.cover(ui, cover, 4.0, &track.cover, &track.album);
                    let y = rect.center().y;
                    let x = cover.right() + 12.0;
                    let album = rect.left() + rect.width() * 0.5;
                    let quality = rect.right() - 190.0;
                    let p = ui.painter();
                    let width = album - x - 16.0;
                    line(
                        p,
                        pos2(x, y - 20.0),
                        width,
                        &track.title,
                        body(14.5),
                        theme().text,
                    );
                    line(
                        p,
                        pos2(x, y + 1.0),
                        width,
                        &track.artist,
                        body(12.5),
                        theme().muted,
                    );
                    let width = quality - album - 16.0;
                    line(
                        p,
                        pos2(album, y - 9.0),
                        width,
                        &track.album,
                        body(13.0),
                        theme().muted,
                    );
                    let ink = if track.hi_res {
                        theme().gold
                    } else {
                        theme().muted
                    };
                    line(
                        p,
                        pos2(quality, y - 8.0),
                        124.0,
                        &track.quality,
                        body(12.0),
                        ink,
                    );
                    p.text(
                        pos2(rect.right() - 12.0, y),
                        Align2::RIGHT_CENTER,
                        clock(track.seconds),
                        body(13.0),
                        theme().muted,
                    );
                    open_on_qobuz(ui, response, &track.title, track.url.as_deref());
                }
            });
    }

    fn qobuz_form(&mut self, ui: &mut Ui) {
        let text = format!(
            "Para entrar, você precisa de um app_id emitido pelo Qobuz em seu nome. \
             O sixhz não vem com um. Peça por e-mail a {}; a aprovação depende do Qobuz.",
            qobuz::CONTACT
        );
        // The address is there to be copied.
        let text = RichText::new(text).color(theme().muted);
        ui.add(Label::new(text).wrap().selectable(true));
        ui.add_space(14.0);
        let busy = self.qobuz.busy();
        let mut enter = false;
        ui.add_enabled_ui(!busy, |ui| {
            let account = &mut self.qobuz;
            for (label, value, secret) in [
                ("app_id", &mut account.app_id, false),
                ("E-mail da conta Qobuz", &mut account.email, false),
                ("Senha", &mut account.password, true),
            ] {
                let name = ui.label(RichText::new(label).font(bold(13.0)));
                let edit = egui::TextEdit::singleline(value)
                    .password(secret)
                    .margin(egui::Margin::symmetric(10, 7))
                    .desired_width(360.0);
                let field = ui.add(edit).labelled_by(name.id);
                enter |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(4.0);
            }
        });
        ui.add_space(8.0);
        let mut clicked = false;
        ui.horizontal(|ui| {
            let ready = self.qobuz.ready();
            ui.add_enabled_ui(ready, |ui| {
                clicked = primary_button(ui, "", "Entrar").clicked();
            });
            if busy {
                ui.add(egui::Spinner::new().size(16.0).color(theme().accent));
                ui.label(RichText::new("Falando com o Qobuz").color(theme().muted));
            }
        });
        if clicked || enter {
            self.qobuz.sign_in();
        }
        ui.add_space(10.0);
        let text = "A senha vai só para o Qobuz e não é guardada. A sessão fica no \
                    Gerenciador de Credenciais do Windows.";
        ui.add(egui::Label::new(RichText::new(text).color(theme().muted)).wrap());
    }

    fn settings_page(&mut self, ui: &mut Ui) {
        title(ui, "Ajustes", "");
        ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(640.0));
                let basic = self.settings.basic;
                self.mode_choice(ui);
                ui.add_space(24.0);
                ui.label(RichText::new("Tema").font(bold(16.0)));
                ui.horizontal_wrapped(|ui| {
                    for t in &THEMES {
                        if theme_tile(ui, t, t.id == theme().id).clicked() {
                            self.actions.push(Action::SetTheme(t.id));
                        }
                    }
                });

                ui.add_space(24.0);
                ui.label(RichText::new("Tamanho da interface").font(bold(16.0)));
                self.zoom_choices(ui);

                self.playback_choices(ui);

                ui.add_space(24.0);
                ui.label(RichText::new("Pastas de música").font(bold(16.0)));
                for (i, folder) in self.settings.folders.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icon::FOLDER).font(glyph(15.0)).color(theme().muted));
                        let room = ui.available_width() - 40.0;
                        ui.scope(|ui| {
                            ui.set_max_width(room);
                            let path = folder.display().to_string();
                            ui.add(Label::new(path).selectable(true).truncate());
                        });
                        if icon_button(ui, icon::CLOSE, 11.0, theme().muted, "Tirar da biblioteca").clicked() {
                            self.actions.push(Action::RemoveFolder(i));
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if secondary_button(ui, icon::ADD, "Adicionar pasta").clicked() {
                        self.actions.push(Action::PickFolder);
                    }
                    if !self.settings.folders.is_empty()
                        && secondary_button(ui, icon::REFRESH, "Procurar músicas novas").clicked()
                    {
                        self.actions.push(Action::Rescan);
                    }
                });
                self.unreadable_files(ui);
                crate::servers_page::settings(self, ui);
                if !basic {
                    self.verify_files(ui);
                    crate::organize::settings(self, ui);
                    crate::twins_page::settings(self, ui);
                }

                ui.add_space(24.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Saída de áudio").font(bold(16.0)));
                    if icon_button(ui, icon::REFRESH, 12.0, theme().muted, "Atualizar a lista").clicked() {
                        self.actions.push(Action::RefreshDevices);
                    }
                });
                let exclusive = self.settings.exclusive;
                let chosen = self.settings.device.clone();
                let here = self.player.casting().is_none();
                if ui.radio(here && chosen.is_none(), "Padrão do Windows").clicked() {
                    self.actions.push(Action::SetOutput(None, exclusive));
                }
                for d in &self.devices {
                    if ui.radio(here && chosen.as_ref() == Some(&d.id), &d.name).clicked() {
                        self.actions.push(Action::SetOutput(Some(d.id.clone()), exclusive));
                    }
                }
                if let Some(id) = &chosen
                    && !self.devices.iter().any(|d| d.id == *id)
                {
                    let text = "O dispositivo escolhido não está conectado. O som sai pelo padrão do Windows.";
                    ui.label(RichText::new(text).color(theme().accent));
                }
                self.limit_choice(ui);
                if !basic {
                    self.speakers_choice(ui);
                    self.advanced_output(ui);
                }

                ui.add_space(24.0);
                ui.label(RichText::new("Atalhos").font(bold(16.0)));
                egui::Grid::new("shortcuts").spacing([24.0, 6.0]).show(ui, |ui| {
                    for (keys, what) in crate::app::SHORTCUTS {
                        ui.label(keys);
                        ui.label(RichText::new(what).color(theme().muted));
                        ui.end_row();
                    }
                });
                if !basic {
                    crate::discord::settings(self, ui);
                    crate::social::lastfm_settings(self, ui);
                    crate::social::party_settings(self, ui);
                }
                crate::remote::settings(self, ui);

                self.about(ui);
                ui.add_space(24.0);
                self.follow_focus(ui);
            });
        self.licenses(ui.ctx());
    }

    /// Basic or advanced: what the app shows and runs.
    fn mode_choice(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Modo do app").font(bold(16.0)));
        ui.horizontal_wrapped(|ui| {
            for (basic, name) in [(true, "Básico"), (false, "Avançado")] {
                let chosen = self.settings.basic == basic;
                if chip(ui, chosen, name).clicked() && !chosen {
                    self.actions.push(Action::SetBasic(basic));
                }
            }
        });
        let text = if self.settings.basic {
            "Só o essencial: tocar, biblioteca, fila, playlists e volume. O resto não aparece nem \
             roda, e gasta menos memória e processador. Seus ajustes do modo avançado continuam \
             guardados."
        } else {
            "Tudo liberado: equalizador, modo exclusivo, análises, letras, retrospectiva e as \
             outras funções."
        };
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
    }

    fn playback_choices(&mut self, ui: &mut Ui) {
        ui.add_space(24.0);
        ui.label(RichText::new("Reprodução").font(bold(16.0)));
        ui.label("Quando a fila acabar");
        let ending = self.settings.ending();
        ui.horizontal_wrapped(|ui| {
            for (which, name) in [
                (AtEnd::Next, "Próximo álbum ou pasta"),
                (AtEnd::Similar, "Músicas parecidas"),
                (AtEnd::Stop, "Parar"),
            ] {
                if which == AtEnd::Similar && self.settings.basic {
                    continue;
                }
                if chip(ui, ending == which, name).clicked() && ending != which {
                    self.actions.push(Action::SetAtEnd(which));
                }
            }
        });
        let text = match ending {
            AtEnd::Next => {
                "Depois de um álbum vem o próximo do artista, e depois o próximo artista. Depois \
                 de uma pasta vem a próxima pasta."
            }
            AtEnd::Similar => {
                "Quando a fila está acabando, o sixhz põe músicas na mesma vibe da última que \
                 você escolheu."
            }
            AtEnd::Stop => "A música para no fim da fila.",
        };
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
        if self.settings.basic {
            return;
        }
        ui.add_space(12.0);
        ui.label("Transição entre as músicas (crossfade)");
        let now = self.settings.crossfade;
        ui.horizontal_wrapped(|ui| {
            for seconds in (0..=crate::blend::MOST).step_by(2) {
                let name = match seconds {
                    0 => "Desligada".to_string(),
                    s => format!("{s} s"),
                };
                if chip(ui, now == seconds, &name).clicked() && now != seconds {
                    self.actions.push(Action::SetCrossfade(seconds));
                }
            }
        });
        let text = "Uma música entra suave sobre o fim da outra. As faixas seguidas de um mesmo \
                    álbum continuam emendadas sem pausa, como foram gravadas.";
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
        ui.add_space(8.0);
        if secondary_button(ui, icon::EQUALIZER, "Abrir o equalizador").clicked() {
            self.actions.push(Action::Go(View::Equalizer));
        }
    }

    /// The most the volume may be on the output that plays, to protect the ears.
    fn limit_choice(&mut self, ui: &mut Ui) {
        let Some(id) = self.output_id().cloned() else {
            return;
        };
        let name = self.devices.iter().find(|d| d.id == id);
        let name = name.map_or("esta saída", |d| d.name.as_str());
        ui.add_space(12.0);
        ui.label(RichText::new(format!("Volume máximo: {name}")).font(bold(14.0)));
        let now = self.settings.limits.get(&id).copied().unwrap_or(100);
        ui.horizontal_wrapped(|ui| {
            for percent in [100, 90, 80, 70, 60, 50, 40, 30] {
                let text = match percent {
                    100 => "Sem limite".to_string(),
                    less => format!("{less}%"),
                };
                if chip(ui, now == percent, &text).clicked() && now != percent {
                    self.actions.push(Action::SetLimit(id.clone(), percent));
                }
            }
        });
        let text = "Protege o ouvido: o volume do sixhz não passa disso nesta saída, nem pelo \
                    celular. Cada saída guarda o seu limite. Não vale para as caixas na rede, nem \
                    para o volume do Windows.";
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
    }

    /// What shapes the sound on its way out, for the advanced mode.
    fn advanced_output(&mut self, ui: &mut Ui) {
        ui.add_space(12.0);
        let mut on = self.settings.exclusive;
        if ui.checkbox(&mut on, "Modo exclusivo").clicked() {
            let chosen = self.settings.device.clone();
            self.actions.push(Action::SetOutput(chosen, on));
        }
        let text = "O áudio vai direto ao dispositivo, na resolução original de cada faixa. \
                    Enquanto uma música toca, os outros programas ficam sem som nele. \
                    Com o volume do sixhz em 100%, a reprodução é bit-perfect.";
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
        self.rate_choice(ui);
        self.filter_choice(ui);
        self.dsd_choice(ui);
        ui.add_space(12.0);
        let mut on = self.settings.meter;
        if ui.checkbox(&mut on, "Mostrar medidor de nível").clicked() {
            self.actions.push(Action::SetMeter(on));
        }
        let text = "Mostra ao lado do volume o nível do som que sai, em vermelho quando ele \
                    passa do máximo.";
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
        self.leveling_choice(ui);
        crate::lyrics::settings(self, ui);
        if !self.settings.basic {
            ui.add_space(12.0);
            let mut on = self.settings.online_about;
            let name = "Buscar biografias, créditos e resenhas na internet";
            if ui.checkbox(&mut on, name).clicked() {
                self.actions.push(Action::SetOnlineAbout(on));
            }
            let text = RichText::new(crate::about::PRIVACY).color(theme().muted);
            ui.add(Label::new(text).wrap());
        }
    }

    /// The rate exclusive mode plays at: each file's own, or always one.
    fn rate_choice(&mut self, ui: &mut Ui) {
        ui.add_space(12.0);
        ui.label(RichText::new("Taxa de saída").font(bold(14.0)));
        let always = crate::output::RATES
            .map(|r| (Some(r), format!("Sempre {} kHz", crate::output::khz(r))));
        let choices = [(None, "Original (recomendado)".to_string())]
            .into_iter()
            .chain(always);
        ui.horizontal_wrapped(|ui| {
            for (rate, name) in choices {
                let raised = self.settings.upsampling.is_some();
                let chosen = self.settings.out_rate == rate && !raised;
                if chip(ui, chosen, &name).clicked() && !chosen {
                    self.actions.push(Action::SetOutRate(rate));
                }
            }
        });
        let text = "No modo exclusivo, Original mantém a taxa de cada arquivo e é bit-perfect sempre que o dispositivo aceita.";
        ui.add(egui::Label::new(RichText::new(text).color(theme().muted)).wrap());
        ui.add_space(12.0);
        ui.label(RichText::new("Upsampling").font(bold(14.0)));
        let now = self.settings.upsampling;
        ui.horizontal_wrapped(|ui| {
            if chip(ui, now.is_none(), "Sem upsampling").clicked() && now.is_some() {
                self.actions.push(Action::SetUpsampling(None));
            }
            for most in crate::output::UPS {
                let name = format!("Até {} kHz", crate::output::khz(most));
                if chip(ui, now == Some(most), &name).clicked() && now != Some(most) {
                    self.actions.push(Action::SetUpsampling(Some(most)));
                }
            }
        });
        let text = "Dobra a taxa de cada música até onde você deixar e o DAC aceitar, com o filtro \
                    de reamostragem escolhido abaixo: 44,1 vira 88,2, 176,4 ou 352,8, e 48 vira \
                    96, 192 ou 384. Vale no modo exclusivo. O som deixa de ser bit-perfect e não \
                    ganha detalhe que não estava no arquivo: muda só quem faz a conversão.";
        ui.add(egui::Label::new(RichText::new(text).color(theme().muted)).wrap());
    }

    /// How DSD files reach the DAC.
    fn dsd_choice(&mut self, ui: &mut Ui) {
        use crate::dsd::Way;
        ui.add_space(12.0);
        ui.label(RichText::new("Arquivos DSD").font(bold(14.0)));
        let (now, mut level) = (self.settings.dsd, self.settings.dsd_level);
        ui.horizontal_wrapped(|ui| {
            for (way, name) in Way::ALL.into_iter().filter(|w| w.0 != Way::Native) {
                if chip(ui, now == way, name).clicked() && now != way {
                    self.actions.push(Action::SetDsd(way, level));
                }
            }
        });
        let text = if now == Way::Pcm {
            "Os arquivos DSF e DFF viram PCM no sixhz e tocam em qualquer dispositivo."
        } else {
            "O DSD vai sem mudança para o DAC, no modo exclusivo. Não dá para mudar o volume de um \
             DSD: ele só sai assim com o volume em 100% e sem limite, equalizador, volume igual, \
             crossfade nem correção de sala. Fora disso, ou se o DAC não aceitar, vira PCM e as \
             proteções de volume continuam valendo."
        };
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
        let text = "Igualar o volume do DSD convertido com o das outras músicas (até +6 dB)";
        if ui.checkbox(&mut level, text).clicked() {
            self.actions.push(Action::SetDsd(now, level));
        }
    }

    fn leveling_choice(&mut self, ui: &mut Ui) {
        ui.add_space(12.0);
        ui.label(RichText::new("Volume igual entre faixas").font(bold(14.0)));
        ui.horizontal_wrapped(|ui| {
            for (mode, name) in crate::loudness::Leveling::CHOICES {
                let chosen = self.settings.leveling == mode;
                if chip(ui, chosen, name).clicked() && !chosen {
                    self.actions.push(Action::SetLeveling(mode));
                }
            }
        });
        let text = "Deixa as músicas com volumes parecidos, pelas etiquetas ReplayGain ou por uma \
                    medição feita aos poucos, sem atrapalhar. Automático iguala o álbum inteiro \
                    quando ele toca em ordem. Isso muda o som, então o bit-perfect fica desligado \
                    enquanto estiver ativo.";
        ui.add(egui::Label::new(RichText::new(text).color(theme().muted)).wrap());
        let left = self.levels.missing();
        if self.settings.leveling != crate::loudness::Leveling::Off && left > 0 {
            let text = format!("Faltam medir {left} faixas. Até lá, elas tocam sem ajuste.");
            ui.label(RichText::new(text).color(theme().muted));
        }
    }

    /// The Chromecast, DLNA and AirPlay devices, looked for while this page is open.
    fn speakers_choice(&mut self, ui: &mut Ui) {
        self.speakers.look(ui.ctx(), false);
        // A browser that plays is shown with the remote control.
        let playing_on = self.player.casting().filter(|d| !d.is_browser());
        let mut found = self.speakers.devices();
        if let Some(d) = &playing_on
            && !found.iter().any(|f| f.id == d.id)
        {
            found.insert(0, d.clone());
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Aparelhos na rede").font(bold(14.0)));
            if self.speakers.searching() {
                ui.add(egui::Spinner::new().size(12.0).color(theme().muted));
            }
        });
        for d in found {
            let on = playing_on.as_ref().is_some_and(|p| p.id == d.id);
            let label = format!("{} ({})", d.name, d.about());
            if ui.radio(on, label).clicked() && !on {
                self.actions.push(Action::Cast(Box::new(d)));
            }
        }
        let text = if self.speakers.devices().is_empty() && !self.speakers.searching() {
            "Nenhum aparelho Chromecast, DLNA ou AirPlay encontrado. Ele e o PC precisam estar \
             na mesma rede. Na primeira vez, o Windows pode perguntar se o sixhz pode usar a \
             rede: permita, para o aparelho conseguir buscar as músicas."
        } else {
            "Na primeira vez, o Windows pode perguntar se o sixhz pode usar a rede: permita, \
             para o aparelho conseguir buscar as músicas. Fora do PC, o equalizador e o \
             bit-perfect não valem. Os que só têm AirPlay 2, como HomePod e Apple TV, ainda não \
             tocam."
        };
        ui.add(egui::Label::new(RichText::new(text).color(theme().muted)).wrap());
    }

    fn zoom_choices(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            for zoom in ZOOMS {
                let chosen = (self.settings.zoom - zoom).abs() < 0.01;
                let text = format!("{:.0}%", zoom * 100.0);
                if chip(ui, chosen, &text).clicked() && !chosen {
                    self.actions.push(Action::SetZoom(zoom));
                }
            }
        });
    }

    /// Only there when the last scan could not read something.
    fn unreadable_files(&mut self, ui: &mut Ui) {
        let all = self.unreadable.len();
        if all == 0 {
            return;
        }
        ui.add_space(24.0);
        let text = count(
            all,
            "arquivo não pôde ser lido",
            "arquivos não puderam ser lidos",
        );
        ui.label(RichText::new(text).font(bold(16.0)));
        note(
            ui,
            "Eles ficam fora da biblioteca até que possam ser lidos.",
        );
        ui.add_space(4.0);
        file_list(ui, &self.unreadable, &mut self.pages.all_unreadable);
    }

    fn verify_files(&mut self, ui: &mut Ui) {
        ui.add_space(24.0);
        ui.label(RichText::new("Verificar arquivos").font(bold(16.0)));
        note(
            ui,
            "Lê cada música até o fim para achar arquivos danificados, sem atrapalhar o que está tocando.",
        );
        ui.add_space(4.0);
        if let Some((done, total)) = self.verifier.progress() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0).color(theme().muted));
                ui.label(format!("Verificando {done} de {total}"));
                if secondary_button(ui, icon::CLOSE, "Cancelar").clicked() {
                    self.actions.push(Action::Verify(false));
                }
            });
        } else if secondary_button(ui, icon::REFRESH, "Verificar biblioteca").clicked() {
            self.actions.push(Action::Verify(true));
        }
        let all = self.verifier.problems.len();
        if all > 0 {
            ui.add_space(8.0);
            let text = count(all, "arquivo com problema", "arquivos com problema");
            ui.label(RichText::new(text).font(bold(14.0)));
            ui.add_space(4.0);
            file_list(ui, &self.verifier.problems, &mut self.pages.all_problems);
        }
        ui.add_space(24.0);
        ui.label(RichText::new("Falso hi-res").font(bold(16.0)));
        note(
            ui,
            "Procura arquivos de 24 bits que só têm 16, e FLACs que parecem feitos de um MP3 ou de \
             uma taxa menor. A conta dos bits é exata; o resto é uma estimativa pelo som.",
        );
        let left = self.origins.missing();
        if left > 0 {
            note(
                ui,
                &format!("Falta analisar {}.", count(left, "arquivo", "arquivos")),
            );
        }
        let all = self.origins.doubtful.len();
        if all > 0 {
            ui.add_space(8.0);
            let text = count(all, "arquivo suspeito", "arquivos suspeitos");
            ui.label(RichText::new(text).font(bold(14.0)));
            ui.add_space(4.0);
            file_list(ui, &self.origins.doubtful, &mut self.pages.all_doubtful);
        } else if left == 0 {
            note(ui, "Nenhum arquivo suspeito na biblioteca.");
        }
    }
}

/// Each file with why, a button that shows it in the Explorer, and the first five unless asked.
fn file_list(ui: &mut Ui, files: &[(PathBuf, String)], show_all: &mut bool) {
    let all = files.len();
    let shown = if *show_all { all } else { all.min(5) };
    for (path, why) in &files[..shown] {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let name = name.to_string_lossy();
        ui.horizontal(|ui| {
            let room = ui.available_width() - 44.0;
            ui.vertical(|ui| {
                ui.set_width(room);
                ui.spacing_mut().item_spacing.y = 2.0;
                let text = RichText::new(name.as_ref()).font(bold(14.0));
                let path_text = path.display().to_string();
                ui.add(Label::new(text).selectable(true).truncate())
                    .on_hover_text(path_text);
                let why = RichText::new(why).color(theme().muted);
                ui.add(Label::new(why).selectable(true).wrap());
            });
            let label = format!("Mostrar {name} no Explorer");
            if icon_button(ui, icon::FOLDER, 15.0, theme().muted, &label).clicked() {
                show_in_explorer(path);
            }
        });
        ui.add_space(4.0);
    }
    if all > 5 {
        let (text, label) = if *show_all {
            ("Ver menos", "Ver menos arquivos")
        } else {
            ("Ver todos", "Ver todos os arquivos")
        };
        if text_button(ui, text, label).clicked() {
            *show_all = !*show_all;
        }
    }
}

impl App {
    fn about(&mut self, ui: &mut Ui) {
        ui.add_space(24.0);
        ui.label(RichText::new("Sobre").font(bold(16.0)));
        ui.horizontal(|ui| {
            let (_, rect) = ui.allocate_space(Vec2::splat(48.0));
            logo(ui.painter(), rect.center(), 44.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let (_, rect) = ui.allocate_space(vec2(80.0, 26.0));
                let at = rect.left_center();
                let six =
                    (ui.painter()).text(at, Align2::LEFT_CENTER, "six", bold(20.0), theme().text);
                let hz = six.right_center();
                (ui.painter()).text(hz, Align2::LEFT_CENTER, "hz", bold(20.0), theme().accent);
                let version = format!("Versão {}", env!("CARGO_PKG_VERSION"));
                ui.label(RichText::new(version).color(theme().muted));
            });
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if secondary_button(ui, icon::FOLDER, "Abrir pasta de dados").clicked() {
                open_folder(self.data_folder());
            }
            if secondary_button(ui, "", "Licenças").clicked() {
                self.pages.licenses = Some(Licenses::default());
            }
        });
    }

    /// The licences of what sixhz is made with. Only the lines in view are laid out.
    fn licenses(&mut self, ctx: &egui::Context) {
        let Some(mut shown) = self.pages.licenses.take() else {
            return;
        };
        let font = FontId::monospace(12.5);
        let room = ctx.content_rect().size();
        let width = (room.x - 96.0).clamp(240.0, 680.0);
        let mut close = false;
        let modal = egui::Modal::new(Id::unique("licenses")).show(ctx, |ui| {
            ui.set_width(width);
            ui.label(RichText::new("Licenças").font(serif(22.0)));
            note(ui, "O sixhz é feito com estes programas de código aberto.");
            ui.add_space(6.0);
            let (advance, height) =
                ui.fonts_mut(|f| (f.glyph_width(&font, 'n'), f.row_height(&font)));
            let columns = ((width - 20.0) / advance.max(1.0)).max(20.0) as usize;
            if shown.columns != columns {
                shown = Licenses {
                    columns,
                    lines: wrapped(LICENSES, columns),
                };
            }
            ScrollArea::vertical()
                .id_salt("licenses")
                .max_height((room.y - 230.0).max(120.0))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    rows(ui, height, shown.lines.len(), |ui, i| {
                        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), height));
                        let text = shown.lines[i];
                        (ui.painter()).text(
                            rect.min,
                            Align2::LEFT_TOP,
                            text,
                            font.clone(),
                            theme().text,
                        );
                    });
                });
            ui.add_space(10.0);
            close = secondary_button(ui, "", "Fechar").clicked();
        });
        if !close && !modal.should_close() {
            self.pages.licenses = Some(shown);
        }
    }
}

/// "2 álbuns, 1 participação": what an artist has in the library.
fn works(artist: &crate::library::Artist) -> String {
    let mut parts = Vec::new();
    if !artist.albums.is_empty() || artist.guest.is_empty() {
        parts.push(count(artist.albums.len(), "álbum", "álbuns"));
    }
    if !artist.guest.is_empty() {
        let guest = artist.guest.len();
        parts.push(count(guest, "participação", "participações"));
    }
    parts.join(", ")
}

/// An artist's most played tracks that are in the library, at most five. Any track they are on
/// counts, also as a guest.
pub fn most_heard(lib: &Library, listens: &[Listen], artist: &str) -> Vec<Arc<Track>> {
    let Some(index) = lib.artist_index(artist) else {
        return Vec::new();
    };
    let key = fold(artist);
    let theirs = |l: &&Listen| match lib.track(&l.id) {
        Some(t) => lib.is_on(index, t),
        None => (lib.people_of(&l.artist).iter())
            .chain([&l.album_artist])
            .any(|name| fold(name) == key),
    };
    let heard: Vec<Listen> = listens.iter().filter(theirs).cloned().collect();
    if heard.is_empty() {
        return Vec::new();
    }
    let mut recap = Recap::new(&heard, Period::All, &chrono::Utc, lib);
    recap.find(&[lib]);
    let mut tracks: Vec<Arc<Track>> = Vec::new();
    for t in recap.songs.iter().filter_map(|s| s.track.clone()) {
        if lib.is_on(index, &t) && !tracks.iter().any(|k| k.id == t.id) {
            tracks.push(t);
        }
    }
    tracks.truncate(5);
    tracks
}

/// The tracks in the order asked for. Ties keep the order they came in.
pub fn sorted(tracks: &[Arc<Track>], sort: Sort) -> Vec<Arc<Track>> {
    let mut list = tracks.to_vec();
    let down = sort.down;
    match sort.by {
        Column::Number if down => list.reverse(),
        Column::Number => {}
        Column::Title => by_key(&mut list, down, |t| fold(&t.title)),
        Column::Album => {
            // Within an album, its own order.
            list.sort_by_key(|t| (t.disc, t.number));
            by_key(&mut list, down, |t| (fold(&t.album), fold(&t.album_artist)));
        }
        Column::Quality => by_key(&mut list, down, |t| (t.bits, t.rate, t.kbps)),
        Column::Time => by_key(&mut list, down, |t| (t.seconds * 1000.0) as u64),
    }
    list
}

fn by_key<K: Ord>(list: &mut [Arc<Track>], down: bool, key: impl Fn(&Track) -> K) {
    if down {
        list.sort_by_cached_key(|t| Reverse(key(t)));
    } else {
        list.sort_by_cached_key(|t| key(t));
    }
}

/// Indexes of the library's albums in the order asked for.
pub fn album_order(lib: &Library, order: AlbumOrder) -> Vec<usize> {
    let mut all: Vec<usize> = (0..lib.albums.len()).collect();
    let albums = &lib.albums;
    match order {
        AlbumOrder::Artist => {}
        AlbumOrder::Title => all.sort_by_cached_key(|&i| fold(&albums[i].title)),
        // Newest first, and those without a year at the end.
        AlbumOrder::Year => all.sort_by_key(|&i| Reverse(albums[i].year)),
        AlbumOrder::Added => all.sort_by_key(|&i| Reverse(albums[i].added)),
    }
    all
}

/// Where a dragged track ends up when it is let go above the row `slot`; `None` when it stays.
fn landing(from: usize, slot: usize) -> Option<usize> {
    let to = if slot > from { slot - 1 } else { slot };
    (to != from).then_some(to)
}

/// Cuts the text into lines of at most `columns` characters, at a space where there is one.
fn wrapped(text: &str, columns: usize) -> Vec<&str> {
    let mut lines = Vec::new();
    for whole in text.lines() {
        let mut rest = whole.trim_end();
        while let Some((limit, c)) = rest.char_indices().nth(columns) {
            let space = rest[..limit + c.len_utf8()]
                .rfind(' ')
                .filter(|&at| !rest[..at].trim().is_empty());
            let cut = space.unwrap_or(limit);
            lines.push(&rest[..cut]);
            rest = rest[cut..].trim_start();
        }
        lines.push(rest);
    }
    lines
}

/// The parts of a track row, from the right: menu, time, heart, quality and album. What is left
/// belongs to the title. The header above a list uses the same.
struct Parts {
    number: Rect,
    title: Rect,
    album: Option<Rect>,
    quality: Option<Rect>,
    heart: Rect,
    time: Rect,
    more: Rect,
}

impl Parts {
    fn of(rect: Rect, album: bool) -> Parts {
        let mut right = rect.right() - 6.0;
        let mut take = |width: f32| {
            right -= width;
            Rect::from_min_max(pos2(right, rect.top()), pos2(right + width, rect.bottom()))
        };
        let more = take(36.0);
        let time = take(52.0);
        let heart = take(36.0);
        let quality = (rect.width() > 640.0).then(|| take(156.0));
        let album = (album && rect.width() > 520.0).then(|| take(rect.width() * 0.24));
        let number = Rect::from_min_size(rect.min, vec2(48.0, rect.height()));
        let title = Rect::from_min_max(
            pos2(number.right() + 4.0, rect.top()),
            pos2(right - 16.0, rect.bottom()),
        );
        Parts {
            number,
            title,
            album,
            quality,
            heart,
            time,
            more,
        }
    }
}

/// Names of the columns above a list of tracks; a click sorts by one.
fn list_header(ui: &mut Ui, sort: &mut Sort) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 30.0));
    let parts = Parts::of(rect, true);
    let time = parts.heart.union(parts.time);
    for (column, area, text, name) in [
        (Column::Number, Some(parts.number), "#", "posição"),
        (Column::Title, Some(parts.title), "Título", "título"),
        (Column::Album, parts.album, "Álbum", "álbum"),
        (Column::Quality, parts.quality, "Qualidade", "qualidade"),
        (Column::Time, Some(time), "Duração", "duração"),
    ] {
        if let Some(area) = area {
            header_cell(ui, area, column, (text, name), sort);
        }
    }
    let y = rect.bottom() - 0.5;
    ui.painter()
        .hline(rect.x_range(), y, Stroke::new(1.0, theme().line));
}

fn header_cell(ui: &Ui, area: Rect, column: Column, (text, name): (&str, &str), sort: &mut Sort) {
    let id = ui.scope_id().with(("sort", column));
    let response = ui.interact(area, id, Sense::click());
    let on = sort.by == column;
    let ink = if on || response.hovered() {
        theme().text
    } else {
        theme().muted
    };
    let font = if on { bold(12.5) } else { body(12.5) };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, Color32::PLACEHOLDER);
    let arrow = if on { 14.0 } else { 0.0 };
    let width = galley.size().x + arrow;
    let y = area.center().y;
    let x = match column {
        Column::Number => area.center().x - width / 2.0,
        // The times are on the right of their column, and so is its name.
        Column::Time => area.right() - 6.0 - width,
        _ => area.left(),
    };
    let (text_x, arrow_x) = if column == Column::Time {
        (x + arrow, x + 5.0)
    } else {
        (x, x + galley.size().x + 9.0)
    };
    let top = y - galley.size().y / 2.0;
    ui.painter().galley(pos2(text_x, top), galley, ink);
    if on {
        let symbol = if sort.down { icon::DOWN } else { icon::UP };
        let at = pos2(arrow_x, y);
        (ui.painter()).text(at, Align2::CENTER_CENTER, symbol, glyph(9.0), ink);
    }
    focus_ring(ui, &response, area.shrink2(vec2(0.0, 3.0)), 4.0);
    let state = match (on, sort.down) {
        (false, _) => "",
        (true, false) => ", em ordem crescente",
        (true, true) => ", em ordem decrescente",
    };
    let mut response = as_button(ui, response, &format!("Ordenar por {name}{state}"));
    if column == Column::Number {
        response = response.on_hover_text("A ordem da própria lista");
    }
    if response.clicked() {
        sort.choose(column);
    }
}

/// Builds only the rows that can be seen, and one more at each end for the keyboard to go on to.
/// Works inside any scroll area; returns the space of all the rows.
fn rows(ui: &mut Ui, height: f32, count: usize, mut add: impl FnMut(&mut Ui, usize)) -> Rect {
    let (_, all) = ui.allocate_space(vec2(ui.available_width(), height * count as f32));
    let clip = ui.clip_rect();
    let from = |y: f32| ((y - all.top()) / height).max(0.0);
    let first = (from(clip.top()).floor() as usize).saturating_sub(1);
    let last = (from(clip.bottom()).ceil() as usize + 1).min(count);
    if first < last {
        let shown = Rect::from_x_y_ranges(
            all.x_range(),
            all.top() + first as f32 * height..=all.top() + last as f32 * height,
        );
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(shown)
                .layout(Layout::top_down(Align::Min)),
        );
        child.spacing_mut().item_spacing.y = 0.0;
        child.skip_ahead_auto_ids(first);
        for i in first..last {
            add(&mut child, i);
        }
    }
    all
}

fn row_id(ui: &Ui, i: usize) -> Id {
    ui.scope_id().with(("row", i))
}

/// Up and down move between the rows of a list, not into the buttons beside them.
fn arrow_keys(ui: &Ui, id: Id, i: usize, count: usize) {
    let arrows = egui::EventFilter {
        vertical_arrows: true,
        ..Default::default()
    };
    ui.memory_mut(|m| m.set_focus_lock_filter(id, arrows));
    let pressed = |key| ui.input_mut(|input| input.consume_key(Modifiers::NONE, key));
    let next = if pressed(Key::ArrowDown) {
        Some(i + 1).filter(|&n| n < count)
    } else if pressed(Key::ArrowUp) {
        i.checked_sub(1)
    } else {
        None
    };
    if let Some(n) = next {
        ui.memory_mut(|m| m.request_focus(row_id(ui, n)));
    }
}

fn qobuz_notice(ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(qobuz::NOTICE).color(theme().muted));
        ui.hyperlink_to("Termos de uso da API do Qobuz", qobuz::TERMS);
    });
}

fn open_on_qobuz(ui: &Ui, response: egui::Response, title: &str, url: Option<&str>) {
    let Some(url) = url else { return };
    let response = as_button(ui, response, &format!("Abrir {title} no Qobuz"));
    if response.on_hover_text("Abrir no site do Qobuz").clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
}

/// An error, which can be selected to be copied.
fn error_text(ui: &mut Ui, text: &str) {
    let text = RichText::new(text).color(theme().accent);
    ui.add(Label::new(text).wrap().selectable(true));
}

/// One of a few choices side by side.
pub fn chip(ui: &mut Ui, chosen: bool, text: &str) -> Response {
    let ink = if chosen { theme().text } else { theme().muted };
    ui.selectable_label(chosen, RichText::new(text).font(bold(14.0)).color(ink))
}

/// "Todas" and each quality that has something, with how many.
fn grade_pills(ui: &mut Ui, grade: &mut Option<Grade>, counts: &Counts) {
    for (&(g, name), &n) in GRADES.iter().zip(counts) {
        if n > 0 && chip(ui, *grade == g, &format!("{name} {n}")).clicked() {
            *grade = g;
        }
    }
}

/// A quiet button that is only its words.
fn text_button(ui: &mut Ui, text: &str, label: &str) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), bold(13.0), Color32::PLACEHOLDER);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(8.0, 6.0), Sense::click());
    let ink = if response.hovered() {
        theme().text
    } else {
        theme().muted
    };
    let at = rect.min + vec2(4.0, 3.0);
    let under = Rect::from_min_size(at, galley.size());
    ui.painter().galley(at, galley, ink);
    if response.hovered() {
        let stroke = Stroke::new(1.0, ink);
        ui.painter()
            .hline(under.x_range(), under.bottom() - 1.0, stroke);
    }
    focus_ring(ui, &response, rect, 4.0);
    as_button(ui, response, label)
}

/// Opens Explorer on the file, chosen, or on its folder when the file is gone.
pub fn show_in_explorer(path: &Path) {
    use std::os::windows::process::CommandExt;
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut explorer = std::process::Command::new("explorer.exe");
    if path.exists() {
        explorer.raw_arg(select_argument(&path));
    } else if let Some(folder) = path.parent() {
        explorer.arg(folder);
    }
    // Explorer always exists, and what it does next is between it and the person.
    drop(explorer.spawn());
}

/// Explorer wants the whole of `/select,"path"` as one argument, without quotes around it.
fn select_argument(path: &Path) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("/select,\"{}\"", path.display())
}

fn open_folder(folder: &Path) {
    drop(
        std::process::Command::new("explorer.exe")
            .arg(folder)
            .spawn(),
    );
}

/// The resolution, in the corner of a cover.
fn badge(ui: &Ui, cover: Rect, text: &str) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), bold(11.0), theme().on_accent);
    let rect = Rect::from_min_size(
        cover.left_top() + vec2(8.0, 8.0),
        galley.size() + vec2(12.0, 4.0),
    );
    ui.painter().rect_filled(rect, 4.0, theme().gold);
    ui.painter()
        .galley(rect.min + vec2(6.0, 2.0), galley, theme().on_accent);
}

/// Quieter than [`badge`]: lossy is worth knowing, not worth showing off.
fn lossy_tag(ui: &Ui, cover: Rect, codec: &str) {
    let galley = ui
        .painter()
        .layout_no_wrap(codec.to_string(), bold(10.0), Color32::WHITE);
    let rect = Rect::from_min_size(
        cover.left_top() + vec2(8.0, 8.0),
        galley.size() + vec2(10.0, 4.0),
    );
    ui.painter()
        .rect_filled(rect, 4.0, Color32::from_black_alpha(140));
    ui.painter()
        .galley(rect.min + vec2(5.0, 2.0), galley, Color32::WHITE);
}

fn columns(width: f32, tile: f32) -> usize {
    (((width + GAP) / (tile + GAP)) as usize).max(2)
}

fn tile_size(width: f32, columns: usize) -> f32 {
    ((width + GAP) / columns as f32 - GAP).floor()
}

pub fn title(ui: &mut Ui, text: &str, about: &str) {
    ui.label(RichText::new(text).font(serif(32.0)));
    if !about.is_empty() {
        ui.label(RichText::new(about).color(theme().muted));
    }
    ui.add_space(8.0);
}

/// The name of a part of a page. With `more`, a button at its end shows all of what was cut to one
/// row, or one row again; its name says of what.
fn heading(ui: &mut Ui, text: &str, more: Option<(&mut bool, &str)>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(text).font(serif(24.0)));
        if let Some((all, what)) = more {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = if *all { "Ver menos" } else { "Ver todos" };
                if text_button(ui, text, &format!("{text} {what}")).clicked() {
                    *all = !*all;
                }
            });
        }
    });
}

pub fn note(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(theme().muted));
}

/// What a page says when it has nothing to show.
pub fn empty(ui: &mut Ui, symbol: &str, title: &str, text: &str) {
    ui.add_space((ui.available_height() * 0.16).min(90.0));
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(symbol).font(glyph(34.0)).color(theme().muted));
        ui.add_space(8.0);
        ui.label(RichText::new(title).font(serif(24.0)));
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
    });
}

pub fn summary(tracks: &[Arc<Track>]) -> String {
    let seconds = tracks.iter().map(|t| t.seconds).sum();
    format!(
        "{}, {}",
        count(tracks.len(), "faixa", "faixas"),
        long_time(seconds)
    )
}

fn known(lib: &Library, ids: &[TrackId]) -> Vec<Arc<Track>> {
    ids.iter().filter_map(|p| lib.track(p).cloned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(album: &str, number: u32, title: &str, bits: Option<u32>, seconds: f64) -> Track {
        Track {
            id: TrackId::new(format!("C:/m/{album}/{number}.flac")),
            title: title.into(),
            artist: "Ana".into(),
            album_artist: "Ana".into(),
            album: album.into(),
            number,
            bits,
            rate: 44_100,
            seconds,
            ..Default::default()
        }
    }

    fn titles(tracks: &[Arc<Track>]) -> Vec<&str> {
        tracks.iter().map(|t| t.title.as_str()).collect()
    }

    #[test]
    fn tracks_sort_by_each_column_and_back() {
        let lib = Library::new(vec![
            track("Céu", 1, "Maré", Some(24), 200.0),
            track("Céu", 2, "água", Some(16), 100.0),
            track("Areia", 1, "Sol", None, 300.0),
        ]);
        let all = &lib.tracks;
        assert_eq!(titles(all), ["Sol", "Maré", "água"]);
        let by = |by, down| titles(&sorted(all, Sort { by, down })).join(" ");
        assert_eq!(by(Column::Number, true), "água Maré Sol");
        assert_eq!(by(Column::Title, false), "água Maré Sol");
        assert_eq!(by(Column::Title, true), "Sol Maré água");
        assert_eq!(by(Column::Quality, true), "Maré água Sol");
        assert_eq!(by(Column::Time, false), "água Maré Sol");
        // An album turned around still plays from its first track.
        assert_eq!(by(Column::Album, true), "Maré água Sol");
        let mut sort = Sort::default();
        sort.choose(Column::Time);
        assert_eq!(
            sort,
            Sort {
                by: Column::Time,
                down: false
            }
        );
        sort.choose(Column::Time);
        assert!(sort.down);
        sort.choose(Column::Title);
        assert!(!sort.down);
    }

    #[test]
    fn albums_sort_by_title_year_and_arrival() {
        let mut tracks = vec![
            track("Céu", 1, "a", None, 1.0),
            track("Areia", 1, "b", None, 1.0),
            track("Bruma", 1, "c", None, 1.0),
        ];
        tracks[0].year = Some(1999);
        tracks[1].year = Some(2020);
        (tracks[0].added, tracks[1].added, tracks[2].added) = (5, 1, 9);
        let lib = Library::new(tracks);
        let names = |order| {
            let list = album_order(&lib, order);
            list.iter()
                .map(|&i| lib.albums[i].title.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(AlbumOrder::Title), ["Areia", "Bruma", "Céu"]);
        assert_eq!(names(AlbumOrder::Year), ["Areia", "Céu", "Bruma"]);
        assert_eq!(names(AlbumOrder::Added), ["Bruma", "Céu", "Areia"]);
    }

    #[test]
    fn a_sorted_list_is_made_once_until_something_changes() {
        let lib = Arc::new(Library::new(vec![
            track("Céu", 1, "Maré", None, 1.0),
            track("Céu", 2, "Lua", None, 1.0),
        ]));
        let mut sorted = Sorted::default();
        let first = sorted.tracks(&lib, None).tracks.as_ptr();
        assert_eq!(sorted.tracks(&lib, None).tracks.as_ptr(), first);
        sorted.sort.choose(Column::Title);
        assert_eq!(titles(&sorted.tracks(&lib, None).tracks), ["Lua", "Maré"]);
        // A favourite more is a different list.
        let ids = [lib.tracks[0].id.clone()];
        assert_eq!(titles(&sorted.tracks(&lib, Some(&ids)).tracks), ["Maré"]);
        assert_eq!(sorted.tracks(&lib, Some(&ids)).about, "1 faixa, 1 min");
    }

    #[test]
    fn a_quality_filter_keeps_the_order_and_is_made_once() {
        let lib = Arc::new(Library::new(vec![
            track("Céu", 1, "Maré", Some(24), 1.0),
            track("Céu", 2, "Lua", None, 1.0),
            track("Céu", 3, "Areia", Some(24), 1.0),
            track("Céu", 4, "Vento", Some(16), 1.0),
        ]));
        let mut sorted = Sorted::default();
        sorted.sort.choose(Column::Title);
        sorted.grade = Some(Grade::HiRes);
        let made = sorted.tracks(&lib, None);
        assert_eq!(titles(&made.tracks), ["Areia", "Maré"]);
        assert_eq!(made.counts, [4, 2, 1, 1]);
        let first = made.tracks.as_ptr();
        assert_eq!(sorted.tracks(&lib, None).tracks.as_ptr(), first);
        sorted.grade = Some(Grade::Lossy);
        assert_eq!(titles(&sorted.tracks(&lib, None).tracks), ["Lua"]);
        // A quality with nothing left gives way to all of them.
        let cd = Arc::new(Library::new(vec![track("Céu", 4, "Vento", Some(16), 1.0)]));
        assert_eq!(sorted.tracks(&cd, None).tracks.len(), 1);
        assert_eq!(sorted.grade, None);
    }

    #[test]
    fn albums_count_under_a_quality_only_when_whole() {
        let lib = Arc::new(Library::new(vec![
            track("Céu", 1, "Maré", Some(24), 1.0),
            track("Céu", 2, "Lua", Some(24), 1.0),
            track("Mar", 1, "Onda", Some(16), 1.0),
            track("Mar", 2, "Sal", None, 1.0),
        ]));
        let all = Albums::new(&lib, AlbumOrder::Title, None);
        assert_eq!(all.counts, [2, 1, 0, 0]);
        let hi = Albums::new(&lib, AlbumOrder::Title, Some(Grade::HiRes));
        assert_eq!(hi.shown.len(), 1);
        assert_eq!(lib.albums[hi.shown[0]].title, "Céu");
    }

    #[test]
    fn a_dragged_track_lands_where_the_line_was() {
        // Above the first row, and below the third: rows 0 and 2 move.
        assert_eq!(landing(2, 0), Some(0));
        assert_eq!(landing(0, 3), Some(2));
        // Just above or below itself, nothing moves.
        assert_eq!(landing(1, 1), None);
        assert_eq!(landing(1, 2), None);
    }

    #[test]
    fn licences_are_cut_at_spaces_to_fit() {
        let text = "Permission is hereby granted, free of charge\n\n  x\nabcdefghijkl";
        let lines = wrapped(text, 10);
        assert_eq!(
            lines,
            [
                "Permission",
                "is hereby",
                "granted,",
                "free of",
                "charge",
                "",
                "  x",
                "abcdefghij",
                "kl"
            ]
        );
        assert!(!wrapped(LICENSES, 80).is_empty());
    }

    #[test]
    fn explorer_is_asked_to_point_at_the_file() {
        let argument = select_argument(Path::new("C:/m/a/../Maré 1.flac"));
        assert_eq!(argument, "/select,\"C:\\m\\Maré 1.flac\"");
    }

    #[test]
    fn an_artists_most_heard_tracks_are_theirs_and_played() {
        let mut other = track("Rio", 1, "Rio", None, 100.0);
        other.album_artist = "Bia".into();
        let lib = Library::new(vec![
            track("Céu", 1, "Maré", None, 100.0),
            track("Céu", 2, "Lua", None, 100.0),
            track("Céu", 3, "Sol", None, 100.0),
            other,
        ]);
        let heard = |title: &str, seconds| {
            let t = lib.tracks.iter().find(|t| t.title == title).unwrap();
            let mut listen = Listen::new(t, 1_765_000_000);
            listen.heard = seconds;
            listen
        };
        let listens = [
            heard("Lua", 90.0),
            heard("Maré", 90.0),
            heard("Lua", 90.0),
            heard("Rio", 90.0),
            // Skipped: not one of the most heard.
            heard("Sol", 3.0),
        ];
        // Ana is named on Bia's "Rio" too, as a guest.
        assert_eq!(
            titles(&most_heard(&lib, &listens, "Ana")),
            ["Lua", "Maré", "Rio"]
        );
        assert_eq!(titles(&most_heard(&lib, &listens, "Bia")), ["Rio"]);
        assert!(most_heard(&lib, &[], "Ana").is_empty());
    }
}
